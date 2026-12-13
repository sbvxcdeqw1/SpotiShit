use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Display,
    io::{self, Read},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc, Arc,
    },
    thread,
    time::Duration,
};

use druid::{
    im::Vector,
    image::{self, ImageFormat},
    Data, ExtEventSink, ImageBuf, Target,
};

use itertools::Itertools;
use log::info;
use parking_lot::Mutex;
use psst_core::{
    metadata::{canvas_request, canvas_video},
    oauth::{self, WebApiToken},
    session::{
        client_token::{ClientTokenProvider, ClientTokenProviderHandle},
        login5::Login5,
        SessionService,
    },
    system_info::{OS, SPOTIFY_SEMANTIC_VERSION},
};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::json;
use std::sync::OnceLock;
use time::{Date, Month};
use ureq::{
    http::{Response, StatusCode},
    Agent, Body,
};

use crate::{
    cmd,
    data::{
        utils::sanitize_html_string, Album, AlbumLink, AlbumType, Artist, ArtistAlbums, ArtistInfo,
        ArtistLink, ArtistOverview, ArtistStats, ArtistTracks, Cached, CanvasSource, CanvasStream,
        DatePrecision, Episode, Image, MixedView, Nav, Page, Playlist, PublicUser, SearchResults,
        SearchTopic, Show, ShowLink, SongRadio, SpotifyUrl, Track, TrackId, TrackLines,
        UserProfile,
    },
    error::Error,
    ui::credits::TrackCredits,
};

use super::{cache::WebApiCache, local::LocalTrackManager};
use sanitize_html::{rules::predefined::DEFAULT, sanitize_str};

fn collect_pages<T: Clone>(
    mut end: usize,
    mut fetch: impl FnMut(usize, usize) -> Result<Page<T>, Error>,
) -> Result<Vector<T>, Error> {
    let mut result = Vector::new();
    let mut offset = 0;
    while offset < end {
        let limit = (end - offset).min(50);
        let mut page = fetch(offset, limit)?;
        end = end.min(page.total);
        if page.offset != offset || (page.limit == 0 && offset < end) {
            return Err(Error::WebApi("Некорректная страница Spotify".into()));
        }
        // Null tracks are filtered on decode, so advance by the server's page size.
        let remaining = end.saturating_sub(offset);
        if page.items.len() > remaining {
            page.items.truncate(remaining);
        }
        result.append(page.items);
        offset = offset.saturating_add(page.limit);
    }
    Ok(result)
}

type ReleaseCache = lru::LruCache<Arc<str>, Vector<Arc<Track>>>;

fn release_cache() -> Arc<Mutex<ReleaseCache>> {
    Arc::new(Mutex::new(ReleaseCache::new(
        std::num::NonZeroUsize::new(256).unwrap(),
    )))
}

pub struct WebApi {
    releases: Mutex<Arc<Mutex<ReleaseCache>>>,
    agent: Agent,
    cache: WebApiCache,
    local_track_manager: Mutex<LocalTrackManager>,
    paginated_limit: usize,
    webapi_token: Mutex<Option<WebApiToken>>,
    webapi_client_id: Mutex<Option<String>>,
    // First-party session credentials, used for `api-partner.spotify.com`
    // (pathfinder GraphQL) calls, which reject the Web API OAuth token.
    session: Mutex<Option<SessionService>>,
    login5: Login5,
    client_token_provider: ClientTokenProviderHandle,
    // Hands refreshed tokens to the GUI thread, which owns the config.
    event_sink: OnceLock<ExtEventSink>,
}

impl WebApi {
    pub fn new(
        proxy_url: Option<&str>,
        cache_base: Option<PathBuf>,
        paginated_limit: usize,
    ) -> Self {
        // Statuses are checked in `with_retry`, which needs to see 429s.
        let mut agent = Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(5)))
            .http_status_as_error(false);
        if let Some(proxy_url) = proxy_url {
            let proxy = ureq::Proxy::new(proxy_url).ok();
            agent = agent.proxy(proxy);
        }
        let client_token_provider = ClientTokenProvider::new_shared(proxy_url);
        Self {
            releases: Mutex::new(release_cache()),
            agent: agent.build().into(),
            cache: WebApiCache::new(cache_base),
            local_track_manager: Mutex::new(LocalTrackManager::new()),
            paginated_limit,
            webapi_token: Mutex::new(None),
            webapi_client_id: Mutex::new(None),
            session: Mutex::new(None),
            login5: Login5::new(Some(Arc::clone(&client_token_provider)), proxy_url),
            client_token_provider,
            event_sink: OnceLock::new(),
        }
    }

    // Similar to how librespot does this https://github.com/librespot-org/librespot/blob/dev/core/src/version.rs
    fn user_agent() -> String {
        let platform = match OS {
            "macos" => "OSX",
            "windows" => "Win32",
            _ => "Linux",
        };
        format!(
            "Spotify/{} {}/0 (psst/{})",
            SPOTIFY_SEMANTIC_VERSION,
            platform,
            env!("CARGO_PKG_VERSION")
        )
    }

    /// Update the cached Web API token and client ID (called from GUI on config changes).
    pub fn set_webapi_credentials(&self, client_id: Option<String>, token: Option<WebApiToken>) {
        *self.webapi_client_id.lock() = client_id;
        *self.webapi_token.lock() = token;
    }

    pub fn set_event_sink(&self, sink: ExtEventSink) {
        let _ = self.event_sink.set(sink);
    }

    /// Store a refreshed token in the config, or clear it to ask for a new
    /// login.
    fn persist_webapi_token(&self, token: Option<WebApiToken>) {
        if let Some(sink) = self.event_sink.get() {
            let _ = sink.submit_command(cmd::STORE_WEBAPI_TOKEN, token, Target::Global);
        }
    }

    /// Install the authenticated core session, used to mint the first-party
    /// tokens that `api-partner.spotify.com` requires.
    pub fn set_session(&self, session: SessionService) {
        *self.session.lock() = Some(session);
        *self.releases.lock() = release_cache();
    }

    /// Mint the `(bearer, client-token)` pair accepted by `api-partner`.  Uses
    /// the Login5 access token from the core session plus a protobuf client
    /// token — the same credentials the web player and `Cdn` use.
    fn partner_token(&self) -> Result<(String, String), Error> {
        let session = self
            .session
            .lock()
            .clone()
            .ok_or_else(|| Error::WebApi("No active session for api-partner".to_string()))?;
        let access_token = self
            .login5
            .get_access_token(&session)
            .map_err(|err| Error::WebApi(err.to_string()))?;
        let client_token = self
            .client_token_provider
            .get()
            .map_err(|err| Error::WebApi(err.to_string()))?;
        Ok((access_token.access_token, client_token))
    }

    fn access_token(&self) -> Result<String, Error> {
        let mut token_guard = self.webapi_token.lock();
        if let Some(ref token) = *token_guard {
            if !token.is_expired() {
                return Ok(token.access_token.clone());
            }
            // Try to refresh
            let client_id_guard = self.webapi_client_id.lock();
            if let (Some(ref client_id), Some(ref refresh_token)) =
                (&*client_id_guard, &token.refresh_token)
            {
                log::info!("Web API token expired, attempting refresh...");
                match oauth::refresh_webapi_token(client_id, refresh_token) {
                    Ok(new_token) => {
                        let access_token = new_token.access_token.clone();
                        self.persist_webapi_token(Some(new_token.clone()));
                        *token_guard = Some(new_token);
                        return Ok(access_token);
                    }
                    Err(e @ psst_core::error::Error::OAuthInvalidGrant) => {
                        drop(client_id_guard);
                        *token_guard = None;
                        self.persist_webapi_token(None);
                        return Err(Error::WebApi(e.to_string()));
                    }
                    Err(e) => {
                        log::error!("Failed to refresh Web API token: {e}");
                    }
                }
            }
        }
        Err(Error::WebApi(
            "No valid Web API token available. Did you enable Web API for the Spotify Developer Client?".to_string(),
        ))
    }

    fn request(&self, request: &RequestBuilder) -> Result<Response<Body>, Error> {
        // `api-partner.spotify.com` rejects the Web API OAuth token, so those
        // requests carry the first-party Login5 bearer + client-token instead.
        // Credentials are only ever sent to Spotify, not to e.g. image CDNs.
        let (token, client_token) = if !request.base_uri.ends_with(".spotify.com") {
            (None, None)
        } else if request.partner_auth {
            let (bearer, client_token) = self.partner_token()?;
            (Some(bearer), Some(client_token))
        } else {
            (Some(self.access_token()?), None)
        };
        let url = request.build();

        fn configure_request<B>(
            mut req: ureq::RequestBuilder<B>,
            token: Option<&str>,
            client_token: Option<&str>,
            headers: &HashMap<String, String>,
        ) -> ureq::RequestBuilder<B> {
            if let Some(token) = token {
                req = req.header("Authorization", &format!("Bearer {token}"));
            }
            if let Some(client_token) = client_token {
                req = req.header("client-token", client_token);
            }
            headers
                .iter()
                .fold(req, |current_req, (k, v)| current_req.header(k, v))
        }

        let token = token.as_deref();
        let ct = client_token.as_deref();
        let headers = request.get_headers();
        match request.get_method() {
            Method::Get => configure_request(self.agent.get(&url), token, ct, headers)
                .call()
                .map_err(|err| Error::WebApi(err.to_string())),
            Method::Post => configure_request(self.agent.post(&url), token, ct, headers)
                .send_json(request.get_body())
                .map_err(|err| Error::WebApi(err.to_string())),
            Method::Put => {
                let req = configure_request(self.agent.put(&url), token, ct, headers);
                match request.get_body() {
                    Some(body) => req.send_json(body),
                    None => req.send_empty(),
                }
                .map_err(Error::from)
            }
            Method::Delete => {
                let req = configure_request(self.agent.delete(&url), token, ct, headers);
                match request.get_body() {
                    Some(body) => req.force_send_body().send_json(body),
                    None => req.call(),
                }
                .map_err(Error::from)
            }
        }
    }

    fn with_retry(f: impl Fn() -> Result<Response<Body>, Error>) -> Result<Response<Body>, Error> {
        const MAX_RETRIES: u32 = 4;
        // Spotify can ask to wait for hours; don't block a worker that long.
        const MAX_RETRY_AFTER_SECS: u64 = 30;
        let mut remaining = MAX_RETRY_AFTER_SECS;

        let mut attempt = 0;
        loop {
            let response = f()?;
            let status = response.status();
            if status == StatusCode::TOO_MANY_REQUESTS && attempt < MAX_RETRIES {
                let secs = response
                    .headers()
                    .get("Retry-After")
                    .and_then(|secs| secs.to_str().ok()?.trim().parse::<u64>().ok())
                    .unwrap_or(1 << attempt);
                if secs <= remaining {
                    remaining -= secs;
                    drop(response);
                    log::warn!("rate limited by Spotify, retrying in {secs}s");
                    thread::sleep(Duration::from_secs(secs));
                    attempt += 1;
                    continue;
                }
            }
            if !status.is_success() {
                if status == StatusCode::FORBIDDEN {
                    let mut body = Vec::new();
                    if response
                        .into_body()
                        .into_reader()
                        .take(4096)
                        .read_to_end(&mut body)
                        .is_ok()
                        && serde_json::from_slice::<serde_json::Value>(&body)
                            .ok()
                            .is_some_and(|json| {
                                json["error"]["message"].as_str().is_some_and(|message| {
                                    message.trim_end_matches('.').eq_ignore_ascii_case(
                                        "Spotify is unavailable in this country",
                                    )
                                })
                            })
                    {
                        return Err(Error::SpotifyUnavailableInRegion);
                    }
                }
                return Err(Error::WebApiStatus(status.as_u16()));
            }
            return Ok(response);
        }
    }

    /// Send a request with an empty JSON object, throw away the response body.
    /// Use for POST/PUT/DELETE requests.
    fn send_empty_json(&self, request: &RequestBuilder) -> Result<(), Error> {
        Self::with_retry(|| self.request(request)).map(|_| ())
    }

    /// Send a request and return the deserialized JSON body.  Use for GET
    /// requests.
    fn load<T: DeserializeOwned>(&self, request: &RequestBuilder) -> Result<T, Error> {
        let mut response = Self::with_retry(|| self.request(request))?;
        response
            .body_mut()
            .read_json()
            .map_err(|err| Error::WebApi(err.to_string()))
    }

    /// Send a request using `self.load()`, but only if it isn't already present
    /// in cache.
    fn load_cached<T: Data + DeserializeOwned>(
        &self,
        request: &RequestBuilder,
        bucket: &str,
        key: &str,
    ) -> Result<Cached<T>, Error> {
        if let Some(file) = self.cache.get(bucket, key) {
            let cached_at = file.metadata()?.modified()?;
            if let Ok(value) = serde_json::from_reader(io::BufReader::new(file)) {
                return Ok(Cached::new(value, cached_at));
            }
            log::warn!("Discarding invalid cached response in {bucket}");
        }
        let response = Self::with_retry(|| self.request(request))?;
        let body = response
            .into_body()
            .with_config()
            .limit(32 * 1024 * 1024)
            .read_to_vec()?;
        let value = serde_json::from_slice(&body)?;
        self.cache.set(bucket, key, &body);
        Ok(Cached::fresh(value))
    }

    fn load_all_pages<T: DeserializeOwned + Clone>(
        &self,
        request: &RequestBuilder,
    ) -> Result<Vector<T>, Error> {
        self.load_some_pages(request, self.paginated_limit)
    }

    fn load_some_pages<T: DeserializeOwned + Clone>(
        &self,
        request: &RequestBuilder,
        number: usize,
    ) -> Result<Vector<T>, Error> {
        collect_pages(number, |offset, limit| {
            self.load(
                &request
                    .clone()
                    .query("limit", limit)
                    .query("offset", offset),
            )
        })
    }

    /// Load local track files from the official client's database.
    pub fn load_local_tracks(&self, username: &str) {
        if let Err(err) = self
            .local_track_manager
            .lock()
            .load_tracks_for_user(username)
        {
            log::error!("failed to read local tracks: {err}");
        }
    }

    fn load_and_return_home_section(&self, request: &RequestBuilder) -> Result<MixedView, Error> {
        #[derive(Deserialize)]
        pub struct Welcome {
            data: WelcomeData,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct WelcomeData {
            home_sections: HomeSections,
        }

        #[derive(Deserialize)]
        pub struct HomeSections {
            sections: Vec<Section>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct Section {
            data: SectionData,
            section_items: SectionItems,
        }

        #[derive(Deserialize)]
        pub struct SectionData {
            title: Title,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct Title {
            text: String,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct SectionItems {
            items: Vec<Item>,
        }

        #[derive(Deserialize)]
        pub struct Item {
            content: Content,
        }

        #[derive(Deserialize)]
        pub struct Content {
            data: ContentData,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct ContentData {
            #[serde(rename = "__typename")]
            typename: DataTypename,
            name: Option<String>,
            uri: Option<String>,

            // Playlist-specific fields
            attributes: Option<Vec<Attribute>>,
            description: Option<String>,
            images: Option<Images>,
            owner_v2: Option<OwnerV2>,

            // Artist-specific fields
            artists: Option<Artists>,
            profile: Option<Profile>,
            visuals: Option<Visuals>,

            // Show-specific fields
            cover_art: Option<CoverArt>,
            publisher: Option<Publisher>,
            total_episodes: Option<usize>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct Visuals {
            avatar_image: CoverArt,
        }

        #[derive(Deserialize)]
        pub struct Artists {
            items: Vec<ArtistsItem>,
        }

        #[derive(Deserialize)]
        pub struct ArtistsItem {
            profile: Profile,
            uri: String,
        }

        #[derive(Deserialize)]
        pub struct Profile {
            name: String,
        }

        #[derive(Deserialize)]
        pub struct Attribute {
            key: String,
            value: String,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct CoverArt {
            sources: Vec<Source>,
        }

        #[derive(Deserialize)]
        pub struct Source {
            url: String,
            width: Option<usize>,
            height: Option<usize>,
        }

        impl Source {
            fn image(&self) -> Image {
                Image {
                    url: self.url.as_str().into(),
                    width: self.width,
                    height: self.height,
                }
            }
        }

        #[derive(Deserialize)]
        #[allow(dead_code)]
        pub enum MediaType {
            #[serde(rename = "AUDIO")]
            Audio,
            #[serde(rename = "MIXED")]
            Mixed,
        }

        #[derive(Deserialize)]
        pub struct Publisher {
            name: String,
        }

        #[derive(Deserialize)]
        pub enum DataTypename {
            Podcast,
            Playlist,
            Artist,
            Album,
            #[serde(other)]
            NotFound,
        }

        #[derive(Deserialize)]
        pub struct Images {
            items: Vec<ImagesItem>,
        }

        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct ImagesItem {
            sources: Vec<Source>,
        }

        #[derive(Deserialize)]
        pub struct OwnerV2 {
            data: OwnerV2Data,
        }

        #[derive(Deserialize)]
        pub struct OwnerV2Data {
            #[serde(rename = "__typename")]
            name: String,
        }

        // Extract the playlists
        let result: Welcome = match self.load(request) {
            Ok(res) => res,
            Err(e) => {
                info!("Error loading home section: {e}");
                return Err(e);
            }
        };

        let mut title: Arc<str> = Arc::from("");
        let mut playlist: Vector<Playlist> = Vector::new();
        let mut album: Vector<Arc<Album>> = Vector::new();
        let mut artist: Vector<Artist> = Vector::new();
        let mut show: Vector<Arc<Show>> = Vector::new();

        result
            .data
            .home_sections
            .sections
            .iter()
            .for_each(|section| {
                title = section.data.title.text.clone().into();

                section.section_items.items.iter().for_each(|item| {
                    let Some(uri) = &item.content.data.uri else {
                        return;
                    };
                    let Some(id) = uri.rsplit(':').next().filter(|id| !id.is_empty()) else {
                        return;
                    };
                    let data = &item.content.data;
                    let Some(name) = data
                        .name
                        .as_deref()
                        .or_else(|| data.profile.as_ref().map(|p| p.name.as_str()))
                        .filter(|name| !name.trim().is_empty())
                    else {
                        return;
                    };

                    match item.content.data.typename {
                        DataTypename::Playlist => {
                            playlist.push_back(Playlist {
                                id: id.into(),
                                name: Arc::from(name),
                                images: Some(item.content.data.images.as_ref().map_or_else(
                                    Vector::new,
                                    |images| {
                                        images
                                            .items
                                            .iter()
                                            .flat_map(|img| &img.sources)
                                            .filter(|source| !source.url.is_empty())
                                            .map(Source::image)
                                            .collect()
                                    },
                                )),
                                description: {
                                    let desc = sanitize_html_string(
                                        item.content
                                            .data
                                            .description
                                            .as_deref()
                                            .unwrap_or_default(),
                                    );

                                    // This is roughly 3 lines of description, truncated if too long
                                    if desc.chars().count() > 55 {
                                        Arc::from(desc.chars().take(52).collect::<String>() + "...")
                                    } else {
                                        desc
                                    }
                                },
                                track_count: item.content.data.attributes.as_ref().and_then(
                                    |attrs| {
                                        attrs
                                            .iter()
                                            .find(|attr| attr.key == "track_count")
                                            .and_then(|attr| attr.value.parse().ok())
                                    },
                                ),
                                owner: PublicUser {
                                    id: Arc::from(""),
                                    display_name: Arc::from(
                                        item.content
                                            .data
                                            .owner_v2
                                            .as_ref()
                                            .map(|owner| owner.data.name.as_str())
                                            .unwrap_or_default(),
                                    ),
                                },
                                collaborative: false,
                                public: None,
                            });
                        }
                        DataTypename::Artist => artist.push_back(Artist::new(
                            id.into(),
                            Arc::from(name),
                            item.content
                                .data
                                .visuals
                                .as_ref()
                                .map_or_else(Vector::new, |images| {
                                    images
                                        .avatar_image
                                        .sources
                                        .iter()
                                        .map(Source::image)
                                        .collect()
                                }),
                        )),
                        DataTypename::Album => album.push_back(Arc::new(Album {
                            id: id.into(),
                            name: Arc::from(name),
                            album_type: AlbumType::Album,
                            images: item
                                .content
                                .data
                                .cover_art
                                .as_ref()
                                .map_or_else(Vector::new, |images| {
                                    images.sources.iter().map(Source::image).collect()
                                }),
                            artists: item.content.data.artists.as_ref().map_or_else(
                                Vector::new,
                                |artists| {
                                    artists
                                        .items
                                        .iter()
                                        .map(|artist| {
                                            ArtistLink::new(
                                                Arc::from(
                                                    artist
                                                        .uri
                                                        .split(':')
                                                        .next_back()
                                                        .unwrap_or("")
                                                        .to_string(),
                                                ),
                                                Arc::from(artist.profile.name.clone()),
                                            )
                                        })
                                        .collect()
                                },
                            ),
                            copyrights: Vector::new(),
                            label: "".into(),
                            tracks: Vector::new(),
                            release_date: None,
                            release_date_precision: None,
                        })),
                        DataTypename::Podcast => show.push_back(Arc::new(Show {
                            id: id.into(),
                            name: Arc::from(name),
                            images: item
                                .content
                                .data
                                .cover_art
                                .as_ref()
                                .map_or_else(Vector::new, |images| {
                                    images.sources.iter().map(Source::image).collect()
                                }),
                            publisher: Arc::from(
                                item.content
                                    .data
                                    .publisher
                                    .as_ref()
                                    .map(|p| p.name.as_str())
                                    .unwrap_or(""),
                            ),
                            description: Arc::from(
                                item.content.data.description.as_deref().unwrap_or(""),
                            ),
                            total_episodes: item.content.data.total_episodes,
                        })),
                        // For section items we don't cover yet
                        DataTypename::NotFound => {}
                    }
                });
            });

        Ok(MixedView {
            title,
            playlists: playlist,
            artists: artist,
            albums: album,
            shows: show,
        })
    }
}

static GLOBAL_WEBAPI: OnceLock<Arc<WebApi>> = OnceLock::new();

/// Global instance.
impl WebApi {
    pub fn install_as_global(self) {
        GLOBAL_WEBAPI
            .set(Arc::new(self))
            .map_err(|_| "Cannot install more than once")
            .unwrap()
    }

    pub fn global() -> Arc<Self> {
        GLOBAL_WEBAPI.get().unwrap().clone()
    }
}

/// User endpoints.
impl WebApi {
    pub(crate) fn play_soloist_sequence(
        &self,
        uris: &[String],
        position_ms: Option<u64>,
    ) -> Result<bool, Error> {
        #[derive(Deserialize)]
        struct Device {
            id: Option<String>,
            name: String,
            is_active: bool,
            is_restricted: bool,
        }

        #[derive(Deserialize)]
        struct Devices {
            devices: Vec<Device>,
        }

        let response = self.request(&RequestBuilder::new(
            "v1/me/player/devices",
            Method::Get,
            None,
        ))?;
        if !response.status().is_success() {
            return Ok(false);
        }
        let devices: Devices = response.into_body().read_json()?;
        let mut candidates = devices.devices.into_iter().filter(|device| {
            device.name == "SpotiShit" && device.is_active && !device.is_restricted
        });
        let Some(device_id) = candidates.next().and_then(|device| device.id) else {
            return Ok(false);
        };
        if candidates.next().is_some() {
            return Ok(false);
        }

        let body = json!({ "uris": uris, "position_ms": position_ms.unwrap_or(0) });
        let request = RequestBuilder::new("v1/me/player/play", Method::Put, Some(body))
            .query("device_id", urlencoding::encode(&device_id));
        Ok(self.request(&request)?.status().is_success())
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-users-profile
    pub fn get_user_profile(&self) -> Result<UserProfile, Error> {
        let result = self.load(&RequestBuilder::new("v1/me".to_string(), Method::Get, None))?;
        Ok(result)
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-users-top-artists-and-tracks
    pub fn get_user_top_tracks(&self) -> Result<Vector<Arc<Track>>, Error> {
        let request = &RequestBuilder::new("v1/me/top/tracks".to_string(), Method::Get, None)
            .query("market", "from_token");
        let result: Vector<Arc<Track>> = self.load_some_pages(request, 30)?;

        Ok(result)
    }

    pub fn get_user_top_artist(&self) -> Result<Vector<Artist>, Error> {
        #[derive(Clone, Data, Deserialize)]
        #[allow(dead_code)]
        struct Artists {
            artists: Artist,
        }
        let request = &RequestBuilder::new("v1/me/top/artists", Method::Get, None);

        Ok(self
            .load_some_pages(request, 10)?
            .into_iter()
            .map(|item: Artist| item)
            .collect())
    }
}

/// Persisted-query hashes for the pathfinder discography operations, extracted
/// from the web player bundle.  Albums, singles and compilations all share one
/// document (selected by `operationName`); appears-on is a separate one.
const DISCOGRAPHY_HASH: &str = "5e07d323febb57b4a56a42abbf781490e58764aa45feb6e3dc0591564fc56599";
const APPEARS_ON_HASH: &str = "9a4bb7a20d6720fe52d7b47bc001cfa91940ddf5e7113761460b4a288d18a4c1";

// Shape of the `queryArtistDiscography*` / `queryArtistAppearsOn` responses.
// Each operation populates a different field, so all are optional and the
// caller selects the one it wants.
#[derive(Deserialize)]
struct DiscographyResponse {
    data: DiscographyData,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscographyData {
    artist_union: DiscographyUnion,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscographyUnion {
    #[serde(default)]
    discography: Discography,
    #[serde(default)]
    related_content: RelatedContent,
}

#[derive(Default, Deserialize)]
struct Discography {
    #[serde(default)]
    albums: Option<DiscographySection>,
    #[serde(default)]
    singles: Option<DiscographySection>,
    #[serde(default)]
    compilations: Option<DiscographySection>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RelatedContent {
    #[serde(default)]
    appears_on: Option<DiscographySection>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiscographySection {
    #[serde(default)]
    total_count: i64,
    #[serde(default)]
    items: Vec<ReleaseHolder>,
}

#[derive(Deserialize)]
struct ReleaseHolder {
    releases: Releases,
}

#[derive(Deserialize)]
struct Releases {
    #[serde(default)]
    items: Vec<Release>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Release {
    id: Arc<str>,
    name: Arc<str>,
    #[serde(default)]
    cover_art: CoverArt,
    #[serde(default)]
    date: Option<ReleaseDate>,
    #[serde(rename = "type", default)]
    release_type: Option<String>,
    #[serde(default)]
    artists: ReleaseArtists,
}

#[derive(Default, Deserialize)]
struct CoverArt {
    #[serde(default)]
    sources: Vector<Image>,
}

#[derive(Deserialize)]
struct ReleaseDate {
    #[serde(default)]
    year: Option<i32>,
    #[serde(default)]
    month: Option<u8>,
    #[serde(default)]
    day: Option<u8>,
    #[serde(default)]
    precision: Option<String>,
}

#[derive(Default, Deserialize)]
struct ReleaseArtists {
    #[serde(default)]
    items: Vec<ReleaseArtist>,
}

impl ReleaseArtists {
    fn to_links(&self) -> Vector<ArtistLink> {
        self.items
            .iter()
            .map(|artist| ArtistLink::new(uri_id(&artist.uri), artist.profile.name.clone()))
            .collect()
    }
}

/// The bare ID at the end of a `spotify:kind:id` URI.
fn uri_id(uri: &str) -> Arc<str> {
    uri.rsplit(':').next().unwrap_or_default().into()
}

fn spotify_visual_url(value: &str) -> Option<Arc<str>> {
    let url = url::Url::parse(value).ok()?;
    let host = url.host_str()?;
    let spotify_host = ["spotify.com", "spotifycdn.com", "scdn.co"]
        .iter()
        .any(|domain| {
            host == *domain
                || host
                    .strip_suffix(*domain)
                    .is_some_and(|prefix| prefix.ends_with('.'))
        });
    (url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && spotify_host)
        .then(|| Arc::from(url.as_str()))
}

#[derive(Deserialize)]
struct CanvasManifest {
    contents: Vec<CanvasManifestContent>,
    base_urls: Vec<String>,
    initialization_template: String,
    segment_template: String,
}

#[derive(Deserialize)]
struct CanvasManifestContent {
    start_time_millis: u64,
    end_time_millis: u64,
    segment_length: u64,
    profiles: Vec<CanvasProfile>,
    #[serde(default)]
    encryption_infos: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct CanvasProfile {
    id: u32,
    file_type: String,
    mime_type: String,
    video_codec: Option<String>,
    video_width: Option<u32>,
    video_height: Option<u32>,
}

impl CanvasManifest {
    fn hd_stream(&self) -> Result<CanvasStream, String> {
        let [content] = self.contents.as_slice() else {
            return Err("canvas-manifest-multiple-contents".to_string());
        };
        if !content.encryption_infos.is_empty() {
            return Err("canvas-manifest-encrypted".to_string());
        }
        if content.start_time_millis != 0
            || !(1..=12_000).contains(&content.end_time_millis)
            || !(1..=8).contains(&content.segment_length)
        {
            return Err(format!(
                "canvas-manifest-timing-{}-{}-{}",
                content.start_time_millis, content.end_time_millis, content.segment_length
            ));
        }
        let profile = content
            .profiles
            .iter()
            .filter(|profile| {
                let dimensions = profile.video_width.zip(profile.video_height);
                dimensions.is_some_and(|(width, height)| {
                    (721..=1080).contains(&width) && (1281..=1920).contains(&height)
                }) && profile.supported_video()
            })
            .max_by_key(|profile| {
                (
                    profile.video_height,
                    profile.video_width,
                    profile.file_type == "webm",
                )
            })
            .ok_or_else(|| {
                let sizes = content
                    .profiles
                    .iter()
                    .filter_map(|profile| profile.video_width.zip(profile.video_height))
                    .map(|(width, height)| format!("{width}x{height}"))
                    .collect::<std::collections::BTreeSet<_>>();
                format!("no-supported-hd-profile {sizes:?}")
            })?;

        let base = self
            .base_urls
            .iter()
            .filter_map(|url| url::Url::parse(url).ok())
            .find(|url| {
                url.scheme() == "https"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.path() == "/segments/"
                    && matches!(
                        url.host_str(),
                        Some("video-fa.scdn.co" | "video-cf.spotifycdn.com")
                    )
            })
            .ok_or_else(|| "canvas-manifest-cdn-unavailable".to_string())?;
        let segment_url = |template: &str, timestamp: u64| {
            let path = template
                .replace("{{profile_id}}", &profile.id.to_string())
                .replace("{{file_type}}", &profile.file_type)
                .replace("{{segment_timestamp}}", &timestamp.to_string());
            if !path.starts_with("v1/origins/") || path.contains('{') {
                return None;
            }
            let mut url = base.join(&path).ok()?;
            if url.origin() != base.origin() || !url.path().starts_with("/segments/v1/origins/") {
                return None;
            }
            if url.query().is_none() {
                url.set_query(base.query());
            }
            Some(url.to_string())
        };
        let end = content.end_time_millis.div_ceil(1000);
        let mut segments = vec![segment_url(&self.initialization_template, 0)
            .ok_or_else(|| "canvas-manifest-invalid-initialization-url".to_string())?];
        for timestamp in (0..end).step_by(content.segment_length as usize) {
            segments.push(
                segment_url(&self.segment_template, timestamp)
                    .ok_or_else(|| "canvas-manifest-invalid-segment-url".to_string())?,
            );
        }
        Ok(CanvasStream {
            mime: format!(
                "{}; codecs=\"{}\"",
                profile.mime_type,
                profile.video_codec.as_deref().unwrap_or_default()
            ),
            segments,
        })
    }
}

impl CanvasProfile {
    fn supported_video(&self) -> bool {
        match (
            self.file_type.as_str(),
            self.mime_type.as_str(),
            self.video_codec.as_deref(),
        ) {
            ("webm", "video/webm", Some("vp9")) => true,
            ("mp4", "video/mp4", Some(codec)) => codec.strip_prefix("avc1.").is_some_and(|level| {
                level.len() == 6 && level.bytes().all(|byte| byte.is_ascii_hexdigit())
            }),
            _ => false,
        }
    }
}

#[derive(Deserialize)]
struct ReleaseArtist {
    uri: String,
    profile: ReleaseArtistProfile,
}

#[derive(Deserialize)]
struct ReleaseArtistProfile {
    name: Arc<str>,
}

impl Release {
    fn to_album(&self, default_type: AlbumType) -> Album {
        let album_type = match self.release_type.as_deref() {
            Some("ALBUM") => AlbumType::Album,
            Some("SINGLE") => AlbumType::Single,
            Some("COMPILATION") => AlbumType::Compilation,
            _ => default_type,
        };
        let (release_date, release_date_precision) = self
            .date
            .as_ref()
            .map(ReleaseDate::to_date)
            .unwrap_or((None, None));

        Album {
            id: self.id.clone(),
            name: self.name.clone(),
            album_type,
            images: self.cover_art.sources.clone(),
            artists: self.artists.to_links(),
            copyrights: Vector::new(),
            label: "".into(),
            tracks: Vector::new(),
            release_date,
            release_date_precision,
        }
    }
}

impl ReleaseDate {
    fn to_date(&self) -> (Option<Date>, Option<DatePrecision>) {
        let precision = match self.precision.as_deref() {
            Some("DAY") => Some(DatePrecision::Day),
            Some("MONTH") => Some(DatePrecision::Month),
            Some("YEAR") => Some(DatePrecision::Year),
            _ => None,
        };
        // Only the year is required; month/day default to 1 so we can still form
        // a valid `Date` even when precision is coarser than a full day.
        let date = self.year.and_then(|year| {
            let month = self
                .month
                .and_then(|month| Month::try_from(month).ok())
                .unwrap_or(Month::January);
            let day = self.day.filter(|day| *day >= 1).unwrap_or(1);
            Date::from_calendar_date(year, month, day).ok()
        });
        (date, precision)
    }
}

/// Artist endpoints.
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/get-artist/
    pub fn get_artist(&self, id: &str) -> Result<Artist, Error> {
        let request = &RequestBuilder::new(format!("v1/artists/{id}"), Method::Get, None);
        let result = self.load_cached(request, "artist", id)?;
        Ok(result.data)
    }

    // Albums, singles, compilations and appears-on each come from a separate
    // pathfinder discography operation on `api-partner.spotify.com`, paginated
    // independently.
    pub fn get_artist_albums(&self, id: &str) -> Result<ArtistAlbums, Error> {
        thread::scope(|scope| {
            let albums = scope.spawn(|| {
                self.artist_releases(
                    id,
                    "queryArtistDiscographyAlbums",
                    DISCOGRAPHY_HASH,
                    true,
                    AlbumType::Album,
                    |union| union.discography.albums.as_ref(),
                )
            });
            let singles = scope.spawn(|| {
                self.artist_releases(
                    id,
                    "queryArtistDiscographySingles",
                    DISCOGRAPHY_HASH,
                    true,
                    AlbumType::Single,
                    |union| union.discography.singles.as_ref(),
                )
            });
            let compilations = scope.spawn(|| {
                self.artist_releases(
                    id,
                    "queryArtistDiscographyCompilations",
                    DISCOGRAPHY_HASH,
                    true,
                    AlbumType::Compilation,
                    |union| union.discography.compilations.as_ref(),
                )
            });
            let appears_on = scope.spawn(|| {
                self.artist_releases(
                    id,
                    "queryArtistAppearsOn",
                    APPEARS_ON_HASH,
                    false,
                    AlbumType::Album,
                    |union| union.related_content.appears_on.as_ref(),
                )
            });
            Ok(ArtistAlbums {
                albums: albums.join().expect("artist albums loader panicked")?,
                singles: singles.join().expect("artist singles loader panicked")?,
                compilations: compilations
                    .join()
                    .expect("artist compilations loader panicked")?,
                appears_on: appears_on
                    .join()
                    .expect("artist appearances loader panicked")?,
            })
        })
    }

    pub fn get_artist_tracks(
        &self,
        artist: ArtistLink,
        albums: Option<ArtistAlbums>,
        cancelled: &AtomicBool,
        mut publish: impl FnMut(ArtistTracks),
    ) -> Result<ArtistTracks, Error> {
        let albums = match albums {
            Some(albums) => albums,
            None => self.get_artist_albums(&artist.id)?,
        };
        let mut seen_releases = HashSet::new();
        let releases: Vec<_> = albums
            .albums
            .iter()
            .chain(&albums.singles)
            .chain(&albums.compilations)
            .chain(&albums.appears_on)
            .filter(|album| seen_releases.insert(album.id.clone()))
            .collect();

        let mut seen_tracks = HashSet::new();
        let mut first_error = None;
        let next_release = AtomicUsize::new(0);
        let artist_id = artist.id.clone();
        let mut catalogue = ArtistTracks {
            artist,
            tracks: Vector::new(),
            failed_releases: 0,
            loading: true,
        };
        let artist_id = artist_id.as_ref();
        let cache = self.releases.lock().clone();
        let mut tracks = Vector::new();
        thread::scope(|scope| {
            let (send, receive) = mpsc::channel();
            for _ in 0..releases.len().min(4) {
                let send = send.clone();
                let releases = &releases;
                let next_release = &next_release;
                let cache = &cache;
                scope.spawn(move || {
                    while !cancelled.load(Ordering::Relaxed) {
                        let index = next_release.fetch_add(1, Ordering::Relaxed);
                        let Some(album) = releases.get(index) else {
                            break;
                        };
                        let result = self.artist_release_tracks(album, cache, cancelled);
                        if send.send((index, result)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(send);

            let mut pending = BTreeMap::new();
            let mut next = 0;
            let mut last_published = 0;
            for (index, result) in receive {
                if cancelled.load(Ordering::Relaxed) {
                    break;
                }
                pending.insert(index, result);
                while let Some(result) = pending.remove(&next) {
                    match result {
                        Ok(release_tracks) => {
                            tracks.extend(release_tracks.into_iter().filter(|track| {
                                track.artists.iter().any(|a| a.id.as_ref() == artist_id)
                                    && seen_tracks.insert(track.id)
                            }))
                        }
                        Err(error) => {
                            first_error.get_or_insert(error);
                            catalogue.failed_releases += 1;
                        }
                    }
                    next += 1;
                }
                if !tracks.is_empty()
                    && (last_published == 0 || tracks.len() >= last_published + 32)
                    && next < releases.len()
                {
                    last_published = tracks.len();
                    let mut partial = catalogue.clone();
                    partial.tracks = tracks.clone();
                    publish(partial);
                }
            }
        });
        if tracks.is_empty() {
            if let Some(error) = first_error {
                return Err(error);
            }
        }
        catalogue.tracks = tracks;
        catalogue.loading = false;
        Ok(catalogue)
    }

    fn artist_release_tracks(
        &self,
        album: &Album,
        cache: &Mutex<ReleaseCache>,
        cancelled: &AtomicBool,
    ) -> Result<Vector<Arc<Track>>, Error> {
        if let Some(tracks) = cache.lock().get(&album.id).cloned() {
            return Ok(tracks);
        }
        let album_link = album.link();
        let mut tracks = Vector::new();
        let mut offset = 0;
        loop {
            let request =
                RequestBuilder::new(format!("v1/albums/{}/tracks", album.id), Method::Get, None)
                    .query("market", "from_token")
                    .query("limit", 50)
                    .query("offset", offset);
            let page: Page<Arc<Track>> = self.load(&request)?;
            for mut track in page.items {
                Arc::make_mut(&mut track).album = Some(album_link.clone());
                tracks.push_back(track);
            }
            let next_offset = page.offset.saturating_add(page.limit);
            if next_offset >= page.total {
                if tracks.len() <= 100 {
                    cache.lock().put(album.id.clone(), tracks.clone());
                }
                return Ok(tracks);
            }
            if cancelled.load(Ordering::Relaxed) {
                return Err(Error::WebApi("Загрузка отменена".into()));
            }
            if next_offset <= offset {
                return Err(Error::WebApi(
                    "Список треков релиза загрузился не полностью".into(),
                ));
            }
            offset = next_offset;
        }
    }

    /// Fetch one discography section, paging until `totalCount` is exhausted.
    /// `select` picks the section out of the response, `default_type` fills in
    /// releases that omit their `type`, and `order` sends `DATE_DESC` (which the
    /// appears-on operation rejects).
    fn artist_releases(
        &self,
        id: &str,
        operation: &str,
        hash: &str,
        order: bool,
        default_type: AlbumType,
        select: impl Fn(&DiscographyUnion) -> Option<&DiscographySection>,
    ) -> Result<Vector<Arc<Album>>, Error> {
        const PAGE: usize = 50;

        let mut releases = Vector::new();
        let mut offset = 0;
        loop {
            let mut variables = json!({
                "uri": format!("spotify:artist:{id}"),
                "offset": offset,
                "limit": PAGE,
            });
            if order {
                variables["order"] = json!("DATE_DESC");
            }
            let json = json!({
                "operationName": operation,
                "variables": variables,
                "extensions": {
                    "persistedQuery": { "version": 1, "sha256Hash": hash }
                },
            });
            let request =
                &RequestBuilder::new("pathfinder/v2/query".to_string(), Method::Post, Some(json))
                    .set_base_uri("api-partner.spotify.com")
                    .header("User-Agent", Self::user_agent())
                    .partner_auth();

            let response: DiscographyResponse = self.load(request)?;
            let union = response.data.artist_union;
            let Some(section) = select(&union) else {
                break;
            };

            for holder in &section.items {
                if let Some(release) = holder.releases.items.first() {
                    releases.push_back(Arc::new(release.to_album(default_type.clone())));
                }
            }

            offset += PAGE;
            if section.items.is_empty() || offset >= section.total_count.max(0) as usize {
                break;
            }
        }
        Ok(releases)
    }

    // Artist bio, stats, image, external links and related artists, from the
    // pathfinder GraphQL `queryArtistOverview` operation.  One response feeds
    // the whole artist page, so it is fetched, cached and parsed as one.
    pub fn get_artist_overview(&self, id: &str) -> Result<Cached<ArtistOverview>, Error> {
        #[derive(Clone, Data, Deserialize)]
        struct Welcome {
            data: WelcomeData,
        }
        #[derive(Clone, Data, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct WelcomeData {
            artist_union: ArtistUnion,
        }
        // Sparse artists (no monthly listeners yet) omit `profile`, `stats`,
        // `visuals` and `relatedContent` entirely, so every branch must
        // tolerate their absence.
        #[derive(Clone, Data, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct ArtistUnion {
            profile: Option<Profile>,
            stats: Option<Stats>,
            visuals: Option<Visuals>,
            related_content: Option<RelatedContent>,
            #[serde(
                rename = "discography",
                default,
                deserialize_with = "artist_top_tracks"
            )]
            top_tracks: Vector<Arc<Track>>,
        }
        #[derive(Clone, Data, Default, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Profile {
            biography: Option<Biography>,
            #[serde(default)]
            external_links: ExternalLinks,
        }
        #[derive(Clone, Data, Deserialize)]
        struct Biography {
            text: Option<String>,
        }
        #[derive(Clone, Data, Default, Deserialize)]
        struct ExternalLinks {
            #[serde(default)]
            items: Vector<ExternalLinksItem>,
        }
        #[derive(Clone, Data, Deserialize)]
        struct ExternalLinksItem {
            url: String,
        }
        // Individual counters can also be null even when `stats` is present.
        #[derive(Clone, Data, Default, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Stats {
            followers: Option<i64>,
            monthly_listeners: Option<i64>,
            world_rank: Option<i64>,
        }
        #[derive(Clone, Data, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Visuals {
            avatar_image: Option<AvatarImage>,
        }
        #[derive(Clone, Data, Deserialize)]
        struct AvatarImage {
            #[serde(default)]
            sources: Vector<Image>,
        }
        #[derive(Clone, Data, Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct RelatedContent {
            #[serde(default)]
            related_artists: RelatedArtists,
        }
        #[derive(Clone, Data, Default, Deserialize)]
        struct RelatedArtists {
            #[serde(default)]
            items: Vector<RelatedArtist>,
        }
        // Related artists carry the same `visuals` shape as the artist itself.
        #[derive(Clone, Data, Deserialize)]
        struct RelatedArtist {
            id: Arc<str>,
            profile: RelatedProfile,
            visuals: Option<Visuals>,
        }
        #[derive(Clone, Data, Deserialize)]
        struct RelatedProfile {
            name: Arc<str>,
        }

        let json = json!({
            "extensions": {
                "persistedQuery": {
                    "version": 1,
                    "sha256Hash": "1ac33ddab5d39a3a9c27802774e6d78b9405cc188c6f75aed007df2a32737c72"
                }
            },
            "operationName": "queryArtistOverview",
            "variables": {
                "locale": "ru",
                "uri": format!("spotify:artist:{id}"),
            },
        });
        let request =
            &RequestBuilder::new("pathfinder/v2/query".to_string(), Method::Post, Some(json))
                .set_base_uri("api-partner.spotify.com")
                .header("User-Agent", Self::user_agent())
                // `api-partner` rejects the Web API OAuth token with a 403; it
                // needs the first-party Login5 bearer + client-token.
                .partner_auth();
        // The cache has no versioning, so the bucket name is effectively the
        // schema version: changing the shape parsed here needs a new one.
        let result: Cached<Welcome> = self.load_cached(request, "artist-overview", id)?;
        Ok(result.map(|welcome| {
            let union = welcome.data.artist_union;

            let main_image = union
                .visuals
                .and_then(|visuals| visuals.avatar_image)
                .and_then(|image| image.sources.into_iter().next())
                .map(|source| source.url)
                .unwrap_or_else(|| Arc::from(""));

            let profile = union.profile.unwrap_or_default();
            let stats = union.stats.unwrap_or_default();

            let bio = profile
                .biography
                .and_then(|biography| biography.text)
                .map(|text| {
                    let sanitized = sanitize_str(&DEFAULT, &text).unwrap_or_default();
                    sanitized.replace("&amp;", "&")
                })
                .unwrap_or_default();

            let artist_links = profile
                .external_links
                .items
                .into_iter()
                .map(|link| link.url)
                .collect();

            let related = union
                .related_content
                .map(|content| content.related_artists.items)
                .unwrap_or_default()
                .into_iter()
                .map(|artist| {
                    Artist::new(
                        artist.id,
                        artist.profile.name,
                        artist
                            .visuals
                            .and_then(|visuals| visuals.avatar_image)
                            .map(|image| image.sources)
                            .unwrap_or_default(),
                    )
                })
                .collect();

            ArtistOverview {
                info: ArtistInfo {
                    main_image,
                    stats: ArtistStats {
                        followers: stats.followers.unwrap_or(0),
                        monthly_listeners: stats.monthly_listeners.unwrap_or(0),
                        world_rank: stats.world_rank.unwrap_or(0),
                    },
                    bio,
                    artist_links,
                },
                top_tracks: union.top_tracks,
                related,
            }
        }))
    }
}

/// Album endpoints.
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/get-an-album/
    pub fn get_album(&self, id: &str) -> Result<Cached<Arc<Album>>, Error> {
        let request = &RequestBuilder::new(format!("v1/albums/{id}"), Method::Get, None)
            .query("market", "from_token");
        let result = self.load_cached(request, "album", id)?;
        Ok(result)
    }

    pub fn get_album_play_counts(&self, id: &str) -> Result<HashMap<TrackId, u64>, Error> {
        #[derive(Deserialize)]
        struct Response {
            data: AlbumData,
        }
        #[derive(Deserialize)]
        struct AlbumData {
            #[serde(alias = "albumUnion")]
            album: AlbumTracks,
        }
        #[derive(Deserialize)]
        struct AlbumTracks {
            #[serde(alias = "tracksV2")]
            tracks: Tracks,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Tracks {
            items: Vec<TrackItem>,
            total_count: usize,
        }
        #[derive(Deserialize)]
        struct TrackItem {
            track: Option<CountedTrack>,
        }
        #[derive(Deserialize)]
        struct CountedTrack {
            uri: String,
            #[serde(alias = "playCount")]
            playcount: Option<serde_json::Value>,
        }

        let mut counts = HashMap::new();
        let mut offset = 0;
        let extensions = json!({ "persistedQuery": {
            "version": 1,
            "sha256Hash": "3ea563e1d68f486d8df30f69de9dcedae74c77e684b889ba7408c589d30f7f2e",
        } })
        .to_string();
        loop {
            let variables = json!({
                "uri": format!("spotify:album:{id}"), "offset": offset, "limit": 50,
            })
            .to_string();
            let request = RequestBuilder::new("pathfinder/v1/query", Method::Get, None)
                .set_base_uri("api-partner.spotify.com")
                .header("User-Agent", Self::user_agent())
                .partner_auth()
                .query("operationName", "queryAlbumTracks")
                .query("variables", urlencoding::encode(&variables))
                .query("extensions", urlencoding::encode(&extensions));
            let Response { data } = self.load(&request)?;
            let page = data.album.tracks;
            if page.items.is_empty() {
                return Ok(counts);
            }
            offset += page.items.len();
            for track in page.items.into_iter().filter_map(|item| item.track) {
                if let (Ok(id), Some(count)) = (
                    TrackId::try_from(uri_id(&track.uri).to_string()),
                    track.playcount.as_ref().and_then(parse_play_count),
                ) {
                    counts.insert(id, count);
                }
            }
            if offset >= page.total_count {
                return Ok(counts);
            }
        }
    }
}

/// Show endpoints. (Podcasts)
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/get-a-show/Add commentMore actions
    pub fn get_show(&self, id: &str) -> Result<Cached<Arc<Show>>, Error> {
        let request = &RequestBuilder::new(format!("v1/shows/{id}"), Method::Get, None)
            .query("market", "from_token");

        let result = self.load_cached(request, "show", id)?;

        Ok(result)
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-a-shows-episodes
    pub fn get_show_episodes(&self, link: &ShowLink) -> Result<Vector<Arc<Episode>>, Error> {
        let request =
            &RequestBuilder::new(format!("v1/shows/{}/episodes", link.id), Method::Get, None)
                .query("market", "from_token");
        let mut episodes: Vector<Arc<Episode>> = self.load_all_pages(request)?;
        for episode in episodes.iter_mut() {
            Arc::make_mut(episode).show = link.clone();
        }
        Ok(episodes)
    }
}

/// Track endpoints.
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/get-track
    pub fn get_track(&self, id: &str) -> Result<Arc<Track>, Error> {
        let request = &RequestBuilder::new(format!("v1/tracks/{id}"), Method::Get, None)
            .query("market", "from_token");
        self.load(request)
    }

    pub fn get_canvas_preview(&self, track: TrackId) -> Result<Option<CanvasSource>, Error> {
        let track_uri = format!("spotify:track:{}", track.0.to_base62());
        let (token, client_token) = self.partner_token()?;
        let request =
            canvas_request(&track_uri).map_err(|error| Error::WebApi(error.to_string()))?;
        let response = self
            .agent
            .post("https://spclient.wg.spotify.com/canvaz-cache/v0/canvases")
            .header("Authorization", &format!("Bearer {token}"))
            .header("client-token", &client_token)
            .header("Content-Type", "application/protobuf")
            .header("Accept", "application/protobuf")
            .send(request.as_slice())?;
        if !response.status().is_success() {
            return Err(Error::WebApiStatus(response.status().as_u16()));
        }
        let response = response
            .into_body()
            .with_config()
            .limit(64 * 1024)
            .read_to_vec()?;
        let canvas = canvas_video(&response, &track_uri)
            .map_err(|error| Error::WebApi(error.to_string()))?;
        Ok(canvas.and_then(|canvas| {
            let url = spotify_visual_url(&canvas.url)?;
            let stream = if canvas.file_id.is_empty() {
                self.canvas_manifest_id(&track_uri, &token, &client_token)
                    .and_then(|file_id| self.canvas_stream(&file_id, &token, &client_token))
            } else {
                self.canvas_stream(&canvas.file_id, &token, &client_token)
            };
            if std::env::args_os().any(|arg| arg == "--report-canvas-size") {
                if let Some(cache) = crate::data::Config::cache_dir() {
                    let result = match &stream {
                        Ok(_) => "hd-stream-selected".to_string(),
                        Err(reason) => reason.clone(),
                    };
                    let _ = std::fs::write(
                        cache.join("canvas-source.txt"),
                        format!("{track_uri}\n{result}"),
                    );
                }
            }
            let stream = stream.ok().map(Arc::new);
            Some(CanvasSource { url, stream })
        }))
    }

    fn canvas_manifest_id(
        &self,
        track_uri: &str,
        token: &str,
        client_token: &str,
    ) -> Result<String, String> {
        // The legacy Canvas endpoint can return only the direct MP4.
        // The web player's persisted Canvas query also exposes the manifest ID.
        let body = json!({
            "operationName": "canvas",
            "variables": { "trackUri": track_uri },
            "extensions": {
                "persistedQuery": {
                    "version": 1,
                    "sha256Hash": "575138ab27cd5c1b3e54da54d0a7cc8d85485402de26340c2145f0f6bb5e7a9f"
                }
            }
        });
        let response = self
            .agent
            .post("https://api-partner.spotify.com/pathfinder/v2/query")
            .header("Authorization", &format!("Bearer {token}"))
            .header("client-token", client_token)
            .header("User-Agent", Self::user_agent())
            .send_json(body)
            .map_err(|_| "canvas-query-request-failed".to_string())?;
        if !response.status().is_success() {
            return Err(format!("canvas-query-http-{}", response.status().as_u16()));
        }
        let body: serde_json::Value = response
            .into_body()
            .with_config()
            .limit(64 * 1024)
            .read_json()
            .map_err(|_| "canvas-query-invalid-response".to_string())?;
        if body["errors"]
            .as_array()
            .is_some_and(|errors| !errors.is_empty())
        {
            return Err("canvas-query-rejected".to_string());
        }
        body.pointer("/data/trackUnion/canvas/fileId")
            .and_then(serde_json::Value::as_str)
            .filter(|file_id| !file_id.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| "canvas-query-has-no-file-id".to_string())
    }

    fn canvas_stream(
        &self,
        file_id: &str,
        token: &str,
        client_token: &str,
    ) -> Result<CanvasStream, String> {
        if file_id.len() != 32 || !file_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(format!("invalid-file-id-length-{}", file_id.len()));
        }
        let endpoint = format!(
            "https://spclient.wg.spotify.com/manifests/v9/json/sources/{file_id}/options/supports_drm"
        );
        let response = self
            .agent
            .get(&endpoint)
            .header("Authorization", &format!("Bearer {token}"))
            .header("client-token", client_token)
            .call()
            .map_err(|_| "manifest-request-failed".to_string())?;
        if !response.status().is_success() {
            return Err(format!("manifest-http-{}", response.status().as_u16()));
        }
        let mut response = response.into_body();
        let manifest: CanvasManifest = response
            .with_config()
            .limit(256 * 1024)
            .read_json()
            .map_err(|_| "invalid-manifest".to_string())?;
        manifest.hd_stream()
    }

    pub fn get_track_credits(&self, track_id: &str) -> Result<TrackCredits, Error> {
        let request = &RequestBuilder::new(
            format!("track-credits-view/v0/experimental/{track_id}/credits"),
            Method::Get,
            None,
        )
        .set_base_uri("spclient.wg.spotify.com")
        .partner_auth();
        let result: TrackCredits = self.load(request)?;
        Ok(result)
    }

    pub fn get_lyrics(&self, track_id: String) -> Result<Vector<TrackLines>, Error> {
        #[derive(Default, Debug, Clone, PartialEq, Deserialize, Data)]
        #[serde(rename_all = "camelCase")]
        pub struct Root {
            pub lyrics: Lyrics,
        }

        #[derive(Default, Debug, Clone, PartialEq, Deserialize, Data)]
        #[serde(rename_all = "camelCase")]
        pub struct Lyrics {
            pub lines: Vector<TrackLines>,
        }

        let request = &RequestBuilder::new(
            format!("color-lyrics/v2/track/{track_id}"),
            Method::Get,
            None,
        )
        .set_base_uri("spclient.wg.spotify.com")
        .partner_auth()
        .query("format", "json")
        .query("vocalRemoval", "false")
        .query("market", "from_token")
        .header("app-platform", "WebPlayer");

        let lyrics: Cached<Root> = self.load_cached(request, "lyrics", &track_id)?;
        Ok(lyrics.data.lyrics.lines)
    }

    pub fn search_fallback_lyrics(&self, track: &Track) -> Result<Option<(String, bool)>, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Match {
            track_name: String,
            artist_name: String,
            album_name: String,
            duration: f64,
            synced_lyrics: Option<String>,
            plain_lyrics: Option<String>,
        }

        let Some(artist) = track.artists.front().map(|artist| artist.name.as_ref()) else {
            return Ok(None);
        };
        let mut url = url::Url::parse("https://lrclib.net/api/search").expect("valid LRCLIB URL");
        url.query_pairs_mut()
            .append_pair("track_name", &track.name)
            .append_pair("artist_name", artist);
        let mut response = Self::with_retry(|| {
            self.agent
                .get(url.as_str())
                .header(
                    "User-Agent",
                    concat!("Psst-Fast/", env!("CARGO_PKG_VERSION")),
                )
                .call()
                .map_err(Error::from)
        })?;
        let matches: Vec<Match> = response
            .body_mut()
            .with_config()
            .limit(512 * 1024)
            .read_json()?;
        let normalized = |name: &str| name.trim().to_lowercase();
        let (title, artist) = (normalized(&track.name), normalized(artist));
        let album = track.album.as_ref().map(|album| normalized(&album.name));
        let duration = track.duration.as_secs_f64();
        Ok(matches
            .into_iter()
            .filter(|entry| {
                normalized(&entry.track_name) == title && normalized(&entry.artist_name) == artist
            })
            .filter_map(|entry| {
                let same_album = album
                    .as_ref()
                    .is_some_and(|name| normalized(&entry.album_name) == *name);
                let same_duration = (entry.duration - duration).abs() <= 3.0;
                let synced = entry.synced_lyrics.filter(|text| !text.trim().is_empty());
                if same_duration {
                    if let Some(text) = synced {
                        return Some(((true, same_album), (text, true)));
                    }
                }
                if same_album || same_duration {
                    return entry
                        .plain_lyrics
                        .filter(|text| !text.trim().is_empty())
                        .map(|text| ((false, same_album), (text, false)));
                }
                None
            })
            .max_by_key(|(score, _)| *score)
            .map(|(_, lyric)| lyric))
    }
}

/// Library endpoints.
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/get-users-saved-albums/
    pub fn get_saved_albums(&self) -> Result<Vector<Arc<Album>>, Error> {
        #[derive(Clone, Deserialize)]
        struct SavedAlbum {
            album: Arc<Album>,
        }

        let request =
            &RequestBuilder::new("v1/me/albums", Method::Get, None).query("market", "from_token");

        Ok(self
            .load_all_pages(request)?
            .into_iter()
            .map(|item: SavedAlbum| item.album)
            .collect())
    }

    // https://developer.spotify.com/documentation/web-api/reference/save-to-library/
    pub fn save_album(&self, id: &str) -> Result<(), Error> {
        let request = &RequestBuilder::new("v1/me/library", Method::Put, None)
            .set_body(Some(json!({"uris": [format!("spotify:album:{id}")]})));
        self.send_empty_json(request)
    }

    // https://developer.spotify.com/documentation/web-api/reference/remove-from-library/
    pub fn unsave_album(&self, id: &str) -> Result<(), Error> {
        let request = &RequestBuilder::new("v1/me/library", Method::Delete, None)
            .set_body(Some(json!({"uris": [format!("spotify:album:{id}")]})));
        self.send_empty_json(request)
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-users-saved-tracks/
    pub fn get_saved_tracks(&self) -> Result<Vector<Arc<Track>>, Error> {
        #[derive(Clone, Deserialize)]
        struct SavedTrack {
            track: Arc<Track>,
        }
        let request =
            &RequestBuilder::new("v1/me/tracks", Method::Get, None).query("market", "from_token");
        Ok(self
            .load_all_pages(request)?
            .into_iter()
            .map(|item: SavedTrack| item.track)
            .collect())
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-users-saved-shows
    pub fn get_saved_shows(&self) -> Result<Vector<Arc<Show>>, Error> {
        #[derive(Clone, Deserialize)]
        struct SavedShow {
            show: Arc<Show>,
        }

        let request =
            &RequestBuilder::new("v1/me/shows", Method::Get, None).query("market", "from_token");

        Ok(self
            .load_all_pages(request)?
            .into_iter()
            .map(|item: SavedShow| item.show)
            .collect())
    }

    // https://developer.spotify.com/documentation/web-api/reference/save-to-library/
    pub fn save_track(&self, id: &str) -> Result<(), Error> {
        let uri = urlencoding::encode(id);
        let request = &RequestBuilder::new("v1/me/library", Method::Put, None)
            .query("uris", format!("spotify%3Atrack%3A{uri}"));
        self.send_empty_json(request)
    }

    // https://developer.spotify.com/documentation/web-api/reference/remove-from-library/
    pub fn unsave_track(&self, id: &str) -> Result<(), Error> {
        let uri = urlencoding::encode(id);
        let request = &RequestBuilder::new("v1/me/library", Method::Delete, None)
            .query("uris", format!("spotify%3Atrack%3A{uri}"));
        self.send_empty_json(request)
    }

    // https://developer.spotify.com/documentation/web-api/reference/save-to-library/
    pub fn save_show(&self, id: &str) -> Result<(), Error> {
        let request = &RequestBuilder::new("v1/me/library", Method::Put, None)
            .set_body(Some(json!({"uris": [format!("spotify:show:{id}")]})));
        self.send_empty_json(request)
    }

    // https://developer.spotify.com/documentation/web-api/reference/remove-from-library/
    pub fn unsave_show(&self, id: &str) -> Result<(), Error> {
        let request = &RequestBuilder::new("v1/me/library", Method::Delete, None)
            .set_body(Some(json!({"uris": [format!("spotify:show:{id}")]})));
        self.send_empty_json(request)
    }
}

/// View endpoints.
impl WebApi {
    /// Country (from the session) and IANA time zone for the home sections.
    fn get_user_info(&self) -> (String, String) {
        let session = self.session.lock().clone();
        let country = session
            .and_then(|session| session.connected().ok()?.get_country_code())
            .unwrap_or_else(|| "US".to_string());
        let time_zone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".to_string());
        (country, time_zone)
    }

    pub fn get_section(&self, section_uri: &str) -> Result<MixedView, Error> {
        let (country, time_zone) = self.get_user_info();
        let access_token = self.access_token()?;

        let json = json!({
            "extensions": {
                "persistedQuery": {
                    "version": 1,
                    "sha256Hash": "eb3fba2d388cf4fc4d696b1757a58584e9538a3b515ea742e9cc9465807340be"
                }
            },
            "operationName": "homeSection",
            "variables":  {
                "sectionItemsLimit": 20,
                "sectionItemsOffset": 0,
                "sp_t": access_token,
                "timeZone": time_zone,
                "country": country,
                "uri": section_uri
            },
        });

        let request =
            &RequestBuilder::new("pathfinder/v2/query".to_string(), Method::Post, Some(json))
                .set_base_uri("api-partner.spotify.com")
                .header("User-Agent", Self::user_agent())
                .partner_auth();

        // Extract the playlists
        self.load_and_return_home_section(request)
    }

    pub fn get_made_for_you(&self) -> Result<MixedView, Error> {
        // 0JQ5DAUnp4wcj0bCb3wh3S -> Made for you
        self.get_section("spotify:section:0JQ5DAUnp4wcj0bCb3wh3S")
    }

    pub fn get_top_mixes(&self) -> Result<MixedView, Error> {
        // 0JQ5DAnM3wGh0gz1MXnu89 -> Top mixes
        self.get_section("spotify:section:0JQ5DAnM3wGh0gz1MXnu89")
    }

    pub fn recommended_stations(&self) -> Result<MixedView, Error> {
        // 0JQ5DAnM3wGh0gz1MXnu3R -> Recommended stations
        self.get_section("spotify:section:0JQ5DAnM3wGh0gz1MXnu3R")
    }

    pub fn uniquely_yours(&self) -> Result<MixedView, Error> {
        // 0JQ5DAUnp4wcj0bCb3wh3S -> Uniquely yours
        self.get_section("spotify:section:0JQ5DAUnp4wcj0bCb3wh3S")
    }

    pub fn best_of_artists(&self) -> Result<MixedView, Error> {
        // 0JQ5DAnM3wGh0gz1MXnu3n -> Best of artists
        self.get_section("spotify:section:0JQ5DAnM3wGh0gz1MXnu3n")
    }

    // Need to make a mix of it!
    pub fn jump_back_in(&self) -> Result<MixedView, Error> {
        // 0JQ5DAIiKWzVFULQfUm85X -> Jump back in
        self.get_section("spotify:section:0JQ5DAIiKWzVFULQfUm85X")
    }

    // Shows
    pub fn your_shows(&self) -> Result<MixedView, Error> {
        // 0JQ5DAnM3wGh0gz1MXnu3N -> Your shows
        self.get_section("spotify:section:0JQ5DAnM3wGh0gz1MXnu3N")
    }

    pub fn shows_that_you_might_like(&self) -> Result<MixedView, Error> {
        // 0JQ5DAnM3wGh0gz1MXnu3P -> Shows that you might like
        self.get_section("spotify:section:0JQ5DAnM3wGh0gz1MXnu3P")
    }
}

// `fetchPlaylist` response.  Spotify-generated playlists leave many fields
// unset, so everything the UI can do without is optional.
#[derive(Deserialize)]
struct FetchPlaylistResponse {
    data: FetchPlaylistData,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FetchPlaylistData {
    playlist_v2: PartnerPlaylist,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerPlaylist {
    uri: String,
    #[serde(default)]
    name: Arc<str>,
    description: Option<String>,
    #[serde(default)]
    images: PartnerImages,
    owner_v2: Option<PartnerOwner>,
    #[serde(default)]
    collaborative: bool,
    #[serde(default)]
    content: PartnerContent,
}

#[derive(Default, Deserialize)]
struct PartnerImages {
    #[serde(default)]
    items: Vec<CoverArt>,
}

#[derive(Deserialize)]
struct PartnerOwner {
    data: PartnerOwnerData,
}

#[derive(Deserialize)]
struct PartnerOwnerData {
    #[serde(default)]
    username: Arc<str>,
    #[serde(default)]
    name: Arc<str>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerContent {
    #[serde(default)]
    total_count: usize,
    #[serde(default)]
    items: Vec<PartnerContentItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerContentItem {
    item_v2: Option<PartnerItem>,
}

// Episodes and local files fall into `Unsupported` instead of failing the page.
#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum PartnerItem {
    #[serde(rename = "TrackResponseWrapper")]
    Track { data: Box<PartnerTrack> },
    #[serde(other)]
    Unsupported,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerTrack {
    uri: String,
    #[serde(default)]
    name: Arc<str>,
    #[serde(alias = "duration")]
    track_duration: Option<PartnerDuration>,
    album_of_track: Option<PartnerAlbum>,
    #[serde(default)]
    artists: ReleaseArtists,
    #[serde(default)]
    disc_number: usize,
    #[serde(default)]
    track_number: usize,
    playability: Option<PartnerPlayability>,
    content_rating: Option<PartnerContentRating>,
    #[serde(alias = "playcount")]
    play_count: Option<serde_json::Value>,
}

fn artist_top_tracks<'de, D>(deserializer: D) -> Result<Vector<Arc<Track>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Discography {
        top_tracks: Option<TopTracks>,
    }

    #[derive(Deserialize)]
    struct TopTracks {
        #[serde(default)]
        items: Vec<TopTrack>,
    }

    #[derive(Deserialize)]
    struct TopTrack {
        track: Option<serde_json::Value>,
    }

    let tracks = Option::<Discography>::deserialize(deserializer)?
        .and_then(|discography| discography.top_tracks)
        .map_or_else(Vec::new, |tracks| tracks.items);
    Ok(tracks
        .into_iter()
        .filter_map(|item| serde_json::from_value::<PartnerTrack>(item.track?).ok())
        .filter(|track| {
            track
                .playability
                .as_ref()
                .is_none_or(|status| status.playable)
        })
        .enumerate()
        .filter_map(|(position, track)| track.to_track(position))
        .map(Arc::new)
        .collect())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerDuration {
    total_milliseconds: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PartnerAlbum {
    uri: String,
    #[serde(default)]
    name: Arc<str>,
    #[serde(default)]
    cover_art: CoverArt,
}

#[derive(Deserialize)]
struct PartnerPlayability {
    #[serde(default)]
    playable: bool,
}

#[derive(Deserialize)]
struct PartnerContentRating {
    #[serde(default)]
    label: String,
}

impl PartnerPlaylist {
    fn to_playlist(&self) -> Playlist {
        Playlist {
            id: uri_id(&self.uri),
            name: self.name.clone(),
            images: Some(
                self.images
                    .items
                    .iter()
                    .flat_map(|image| image.sources.iter().cloned())
                    .collect(),
            ),
            description: sanitize_html_string(self.description.as_deref().unwrap_or_default()),
            track_count: Some(self.content.total_count),
            owner: self.owner_v2.as_ref().map_or_else(
                || PublicUser {
                    id: "".into(),
                    display_name: "".into(),
                },
                |owner| PublicUser {
                    id: owner.data.username.clone(),
                    display_name: owner.data.name.clone(),
                },
            ),
            collaborative: self.collaborative,
            public: None,
        }
    }
}

fn parse_play_count(value: &serde_json::Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

impl PartnerTrack {
    fn to_track(&self, track_pos: usize) -> Option<Track> {
        Some(Track {
            id: TrackId::try_from(uri_id(&self.uri).to_string()).ok()?,
            name: self.name.clone(),
            album: self.album_of_track.as_ref().map(|album| AlbumLink {
                id: uri_id(&album.uri),
                name: album.name.clone(),
                images: album.cover_art.sources.clone(),
            }),
            artists: self.artists.to_links(),
            duration: Duration::from_millis(
                self.track_duration
                    .as_ref()
                    .map_or(0, |d| d.total_milliseconds),
            ),
            disc_number: self.disc_number,
            track_number: self.track_number,
            explicit: self
                .content_rating
                .as_ref()
                .is_some_and(|rating| rating.label != "NONE"),
            is_local: false,
            local_path: None,
            is_playable: self.playability.as_ref().map(|p| p.playable),
            popularity: None,
            play_count: self.play_count.as_ref().and_then(parse_play_count),
            track_pos,
            lyrics: None,
        })
    }
}

/// Playlist endpoints.
impl WebApi {
    /// Read one page of a playlist through pathfinder.  Development-mode apps
    /// get a 404 for Spotify-generated playlists and a 403 for other users'
    /// playlists on the Web API, but pathfinder serves both.
    fn fetch_playlist(
        &self,
        id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<PartnerPlaylist, Error> {
        let json = json!({
            "operationName": "fetchPlaylist",
            "variables": {
                "uri": format!("spotify:playlist:{id}"),
                "offset": offset,
                "limit": limit,
            },
            "extensions": {
                "persistedQuery": {
                    "version": 1,
                    "sha256Hash": "73a3b3470804983e4d55d83cd6cc99715019228fd999d51429cc69473a18789d"
                }
            },
        });
        let request =
            &RequestBuilder::new("pathfinder/v2/query".to_string(), Method::Post, Some(json))
                .set_base_uri("api-partner.spotify.com")
                .header("User-Agent", Self::user_agent())
                .partner_auth();
        let response: FetchPlaylistResponse = self.load(request)?;
        Ok(response.data.playlist_v2)
    }

    fn fetch_playlist_tracks(&self, id: &str) -> Result<Vector<Arc<Track>>, Error> {
        const PAGE: usize = 100;

        let mut tracks = Vector::new();
        let mut offset = 0;
        loop {
            let playlist = self.fetch_playlist(id, offset, PAGE)?;
            for item in &playlist.content.items {
                if let Some(PartnerItem::Track { data }) = &item.item_v2 {
                    tracks.extend(data.to_track(tracks.len()).map(Arc::new));
                }
            }
            offset += PAGE;
            if playlist.content.items.is_empty()
                || offset >= playlist.content.total_count.min(self.paginated_limit)
            {
                break Ok(tracks);
            }
        }
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-a-list-of-current-users-playlists
    pub fn get_playlists(&self) -> Result<Vector<Playlist>, Error> {
        let request = &RequestBuilder::new("v1/me/playlists", Method::Get, None);
        let result: Vector<Playlist> = self.load_all_pages(request)?;
        Ok(result)
    }

    pub fn follow_playlist(&self, id: &str) -> Result<(), Error> {
        let request = &RequestBuilder::new("v1/me/library", Method::Put, None)
            .set_body(Some(json!({"uris": [format!("spotify:playlist:{id}")]})));
        self.send_empty_json(request)?;
        Ok(())
    }

    pub fn unfollow_playlist(&self, id: &str) -> Result<(), Error> {
        let request = &RequestBuilder::new("v1/me/library", Method::Delete, None)
            .set_body(Some(json!({"uris": [format!("spotify:playlist:{id}")]})));
        self.send_empty_json(request)?;
        Ok(())
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-playlist
    pub fn get_playlist(&self, id: &str) -> Result<Playlist, Error> {
        let request = &RequestBuilder::new(format!("v1/playlists/{id}"), Method::Get, None);
        match self.load(request) {
            Err(Error::WebApiStatus(403 | 404) | Error::SpotifyUnavailableInRegion) => {
                Ok(self.fetch_playlist(id, 0, 1)?.to_playlist())
            }
            result => result,
        }
    }

    // https://developer.spotify.com/documentation/web-api/reference/get-playlist-items
    pub fn get_playlist_tracks(&self, id: &str) -> Result<Vector<Arc<Track>>, Error> {
        #[derive(Clone, Deserialize)]
        struct PlaylistItem {
            #[serde(default)]
            item: Option<OptionalTrack>,
            #[serde(default)]
            track: Option<OptionalTrack>,
        }

        // Spotify API likes to return _really_ bogus data for local tracks. Much better
        // would be to ignore parsing this completely if `is_local` is true, but this
        // will do as well.
        #[derive(Clone, Deserialize)]
        #[serde(untagged)]
        enum OptionalTrack {
            Track(Arc<Track>),
            Json(serde_json::Value),
        }

        let request = &RequestBuilder::new(format!("v1/playlists/{id}/items"), Method::Get, None)
            .query("market", "from_token")
            .query("additional_types", "track");

        let result: Vector<PlaylistItem> = match self.load_all_pages(request) {
            Err(Error::WebApiStatus(403 | 404) | Error::SpotifyUnavailableInRegion) => {
                return self.fetch_playlist_tracks(id);
            }
            result => result?,
        };

        let local_track_manager = self.local_track_manager.lock();

        Ok(result
            .into_iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let track_source = item.item.or(item.track);
                let mut track = match track_source {
                    Some(OptionalTrack::Track(track)) => track,
                    Some(OptionalTrack::Json(json)) => {
                        local_track_manager.find_local_track(json)?
                    }
                    None => return None,
                };
                Arc::make_mut(&mut track).track_pos = index;
                Some(track)
            })
            .collect())
    }

    // https://developer.spotify.com/documentation/web-api/reference/change-playlist-details
    pub fn change_playlist_details(&self, id: &str, name: &str) -> Result<(), Error> {
        let request = &RequestBuilder::new(format!("v1/playlists/{id}"), Method::Put, None)
            .set_body(Some(json!({ "name": name })));
        self.send_empty_json(request)?;
        Ok(())
    }

    // https://developer.spotify.com/documentation/web-api/reference/add-items-to-playlist
    pub fn add_track_to_playlist(&self, playlist_id: &str, track_uri: &str) -> Result<(), Error> {
        let request = &RequestBuilder::new(
            format!("v1/playlists/{playlist_id}/items"),
            Method::Post,
            Some(json!({"uris": [track_uri]})),
        );
        self.send_empty_json(request)
    }

    // https://developer.spotify.com/documentation/web-api/reference/remove-playlist-items
    pub fn remove_track_from_playlist(
        &self,
        playlist_id: &str,
        track_uri: &str,
    ) -> Result<(), Error> {
        let request = &RequestBuilder::new(
            format!("v1/playlists/{playlist_id}/items"),
            Method::Delete,
            Some(json!({ "items": [{ "uri": track_uri }] })),
        );
        self.send_empty_json(request)
    }
}

/// Search endpoints.
impl WebApi {
    // https://developer.spotify.com/documentation/web-api/reference/search/
    pub fn search(
        &self,
        query: &str,
        topics: &[SearchTopic],
        limit: usize,
    ) -> Result<SearchResults, Error> {
        #[derive(Deserialize)]
        struct ApiSearchResults {
            artists: Option<Page<Artist>>,
            albums: Option<Page<Arc<Album>>>,
            tracks: Option<Page<Arc<Track>>>,
            playlists: Option<Page<Playlist>>,
            shows: Option<Page<Arc<Show>>>,
        }

        let encoded_query = urlencoding::encode(query);
        let type_query_param = topics.iter().map(SearchTopic::as_str).join(",");
        let request = &RequestBuilder::new("v1/search", Method::Get, None)
            .query("q", encoded_query)
            .query("type", &type_query_param)
            .query("limit", limit.to_string())
            .query("locale", "ru_RU")
            .query("market", "from_token");

        let result: ApiSearchResults = self.load(request)?;

        let artists = result.artists.map_or_else(Vector::new, |page| page.items);
        let albums = result.albums.map_or_else(Vector::new, |page| page.items);
        let tracks = result.tracks.map_or_else(Vector::new, |page| page.items);
        let playlists = result.playlists.map_or_else(Vector::new, |page| page.items);
        let shows = result.shows.map_or_else(Vector::new, |page| page.items);
        let topic = (topics.len() == 1).then(|| topics[0]);

        Ok(SearchResults {
            query: query.into(),
            topic,
            artists,
            albums,
            tracks,
            playlists,
            shows,
        })
    }

    pub fn load_spotify_link(&self, link: &SpotifyUrl) -> Result<Nav, Error> {
        let nav = match link {
            SpotifyUrl::Playlist(id) => Nav::PlaylistDetail(self.get_playlist(id)?.link()),
            SpotifyUrl::Artist(id) => Nav::ArtistDetail(self.get_artist(id)?.link()),
            SpotifyUrl::Album(id) => Nav::AlbumDetail(self.get_album(id)?.data.link(), None),
            SpotifyUrl::Show(id) => Nav::ShowDetail(self.get_show(id)?.data.link()),
            SpotifyUrl::Track(id) => {
                let track = self.get_track(id)?;
                let album = track
                    .album
                    .clone()
                    .ok_or_else(|| Error::WebApi("Track was found but has no album".to_string()))?;
                Nav::AlbumDetail(album, Some(track.id))
            }
        };
        Ok(nav)
    }
}

/// Song Radio.
impl WebApi {
    /// Build a "Song Radio" station from a single seed track.
    ///
    /// Spotify's web player powers "Go to song radio" with the internal
    /// `inspiredby-mix` service on `spclient`, which turns a seed URI into a
    /// generated playlist.
    pub fn song_radio(&self, seed: TrackId) -> Result<SongRadio, Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct SeedToPlaylist {
            #[serde(default)]
            media_items: Vec<MediaItem>,
        }

        #[derive(Deserialize)]
        struct MediaItem {
            uri: String,
        }

        let seed_id = seed.0.to_base62();
        let request = RequestBuilder::new(
            format!("inspiredby-mix/v2/seed_to_playlist/spotify:track:{seed_id}"),
            Method::Get,
            None,
        )
        .set_base_uri("spclient.wg.spotify.com")
        .query("response-format", "json")
        .header("app-platform", "WebPlayer")
        // `inspiredby-mix` rejects the Web API OAuth token (403); it needs the
        // first-party Login5 bearer + client-token, same as api-partner.
        .partner_auth();

        let response: SeedToPlaylist = self.load(&request)?;

        let playlist_id = response
            .media_items
            .iter()
            .find_map(|item| item.uri.strip_prefix("spotify:playlist:"))
            .ok_or_else(|| Error::WebApi("song_radio: no playlist URI in response".to_string()))?;

        let tracks = self.get_playlist_tracks(playlist_id)?;
        let seed_track = self
            .get_track(&seed.0.to_base62())
            .inspect_err(|err| log::warn!("song_radio: failed to load the seed track: {err}"))
            .ok();
        Ok(SongRadio {
            seed,
            seed_track,
            tracks,
        })
    }
}

/// Image endpoints.
impl WebApi {
    pub fn get_cached_image(&self, uri: &Arc<str>) -> Option<ImageBuf> {
        self.cache.get_image(uri)
    }

    pub fn get_image(&self, uri: Arc<str>) -> Result<ImageBuf, Error> {
        if let Some(cached_image) = self.cache.get_image(&uri) {
            return Ok(cached_image);
        }

        if let Some(disk_cached_image) = self.cache.get_image_from_disk(&uri) {
            self.cache.set_image(uri.clone(), disk_cached_image.clone());
            return Ok(disk_cached_image);
        }

        let parsed = url::Url::parse(&uri)
            .map_err(|err| Error::WebApi(format!("Invalid cover URL: {err}")))?;

        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err(Error::WebApi("Invalid cover URL".into()));
        }
        let response = self.agent.get(parsed.as_str()).call()?;
        if !response.status().is_success() {
            return Err(Error::WebApiStatus(response.status().as_u16()));
        }
        let body = response
            .into_body()
            .with_config()
            .limit(8 * 1024 * 1024)
            .read_to_vec()?;

        let format = match infer::get(body.as_slice()) {
            Some(kind) if kind.mime_type() == "image/jpeg" => Some(ImageFormat::Jpeg),
            Some(kind) if kind.mime_type() == "image/png" => Some(ImageFormat::Png),
            Some(kind) if kind.mime_type() == "image/webp" => Some(ImageFormat::WebP),
            _ => None,
        };

        let image = if let Some(format) = format {
            image::load_from_memory_with_format(&body, format)?
        } else {
            image::load_from_memory(&body)?
        };
        self.cache.save_image_to_disk(&uri, &body);
        let image_buf = ImageBuf::from_dynamic_image(image);
        self.cache.set_image(uri, image_buf.clone());
        Ok(image_buf)
    }
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Error::WebApi(err.to_string())
    }
}

impl From<ureq::Error> for Error {
    fn from(err: ureq::Error) -> Self {
        Error::WebApi(err.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(err: serde_json::Error) -> Self {
        Error::WebApi(err.to_string())
    }
}

impl From<image::ImageError> for Error {
    fn from(err: image::ImageError) -> Self {
        Error::WebApi(err.to_string())
    }
}

#[derive(Debug, Clone)]
enum Method {
    Post,
    Put,
    Delete,
    Get,
}

// Creating a new URI builder so aid in the creation of uris with extendable queries.
#[derive(Debug, Clone)]
struct RequestBuilder {
    protocol: String,
    base_uri: String,
    path: String,
    queries: HashMap<String, String>,
    headers: HashMap<String, String>,
    method: Method,
    body: Option<serde_json::Value>,
    // When set, authenticate with the first-party Login5 bearer + client-token
    // (for `api-partner.spotify.com`) instead of the Web API OAuth token.
    partner_auth: bool,
}

impl RequestBuilder {
    // By default, we use https and the api.spotify.com
    fn new(path: impl Display, method: Method, body: Option<serde_json::Value>) -> Self {
        Self {
            protocol: "https".to_string(),
            base_uri: "api.spotify.com".to_string(),
            path: path.to_string(),
            queries: HashMap::new(),
            headers: HashMap::from([("Accept-Language".into(), "ru-RU,ru;q=0.9,en;q=0.7".into())]),
            method,
            body,
            partner_auth: false,
        }
    }

    /// Authenticate this request with the first-party Login5 bearer +
    /// client-token, as required by `api-partner.spotify.com`.
    fn partner_auth(mut self) -> Self {
        self.partner_auth = true;
        self
    }

    fn query(mut self, key: impl Display, value: impl Display) -> Self {
        self.queries.insert(key.to_string(), value.to_string());
        self
    }

    fn header(mut self, key: impl Display, value: impl Display) -> Self {
        self.headers.insert(key.to_string(), value.to_string());
        self
    }

    fn get_headers(&self) -> &HashMap<String, String> {
        &self.headers
    }
    fn get_body(&self) -> Option<&serde_json::Value> {
        self.body.as_ref()
    }
    fn set_body(mut self, body: Option<serde_json::Value>) -> Self {
        self.body = body;
        self
    }
    fn get_method(&self) -> &Method {
        &self.method
    }
    fn set_base_uri(mut self, url: impl Display) -> Self {
        self.base_uri = url.to_string();
        self
    }
    fn build(&self) -> String {
        let mut url = format!("{}://{}/{}", self.protocol, self.base_uri, self.path);
        if !self.queries.is_empty() {
            url.push('?');
            url.push_str(
                &self
                    .queries
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join("&"),
            );
        }
        url
    }
}

#[cfg(test)]
mod pagination_tests {
    use super::*;
    #[test]
    fn exact_end_and_partial_pages() {
        for (limit, total, expected) in [
            (0, 40, 0),
            (50, 90, 1),
            (500, 100, 2),
            (76, 100, 2),
            (500, 1, 1),
        ] {
            let mut calls = 0;
            let items = collect_pages(limit, |offset, size| {
                calls += 1;
                Ok(Page {
                    offset,
                    limit: size,
                    total,
                    items: (offset..(offset + size).min(total)).collect(),
                })
            })
            .unwrap();
            assert_eq!(calls, expected);
            assert_eq!(items.len(), limit.min(total));
        }
    }

    #[test]
    fn unavailable_tracks_do_not_repeat_pages() {
        let items = collect_pages(80, |offset, limit| {
            Ok(Page {
                offset,
                limit,
                total: 80,
                items: (offset..offset + limit).filter(|i| i % 2 == 0).collect(),
            })
        })
        .unwrap();
        assert_eq!(items.len(), 40);
        assert_eq!(items.back(), Some(&78));
    }

    #[test]
    fn stalled_page_is_an_error() {
        assert!(collect_pages::<usize>(50, |_, _| Ok(Page {
            offset: 0,
            limit: 0,
            total: 1,
            items: Vector::new()
        }))
        .is_err());
    }
}
