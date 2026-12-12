use std::{fmt, sync::Arc, time::Duration};

use druid::{im::Vector, Data, Lens};
use druid_enums::Matcher;
use psst_core::item_id::ItemId;
use serde::{Deserialize, Serialize};

use super::{AlbumLink, ArtistLink, Episode, Library, Nav, PlaylistLink, ShowLink, Track, TrackId};

#[derive(Clone, Data, Lens)]
pub struct Playback {
    pub state: PlaybackState,
    pub dj_speaking: bool,
    pub now_playing: Option<NowPlaying>,
    pub engine_duration: Option<Duration>,
    pub seek_preview: Option<Duration>,
    pub queue_behavior: QueueBehavior,
    pub queue: Vector<QueueEntry>,
    pub volume: f64,
}

impl Playback {
    pub fn duration(&self) -> Duration {
        self.engine_duration
            .or_else(|| {
                self.now_playing
                    .as_ref()
                    .map(|playing| playing.item.duration())
            })
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug, Data, Lens)]
pub struct QueueEntry {
    pub item: Playable,
    pub origin: PlaybackOrigin,
}

#[derive(Clone, Debug, Matcher)]
pub enum Playable {
    Track(Arc<Track>),
    Episode(Arc<Episode>),
}

impl Playable {
    pub fn track(&self) -> Option<&Arc<Track>> {
        if let Self::Track(track) = self {
            Some(track)
        } else {
            None
        }
    }

    pub fn id(&self) -> ItemId {
        match self {
            Playable::Track(track) => track.id.0,
            Playable::Episode(episode) => episode.id.0,
        }
    }

    pub fn name(&self) -> &Arc<str> {
        match self {
            Playable::Track(track) => &track.name,
            Playable::Episode(episode) => &episode.name,
        }
    }

    pub fn duration(&self) -> Duration {
        match self {
            Playable::Track(track) => track.duration,
            Playable::Episode(episode) => episode.duration,
        }
    }

    pub fn same(&self, other: &Self) -> bool {
        self.id() == other.id()
    }
}

impl Data for Playable {
    fn same(&self, other: &Self) -> bool {
        self.same(other)
    }
}

#[derive(Default, Copy, Clone, Debug, Data, Eq, PartialEq, Serialize, Deserialize)]
pub enum QueueBehavior {
    #[default]
    Sequential,
    Random,
    LoopTrack,
    LoopAll,
}

#[derive(Copy, Clone, Debug, Data, Eq, PartialEq)]
pub enum PlaybackState {
    Loading,
    Playing,
    Paused,
    Stopped,
}

#[derive(Clone, Data, Lens)]
pub struct NowPlaying {
    pub item: Playable,
    pub origin: PlaybackOrigin,
    pub progress: Duration,

    // Although keeping a ref to the `Library` here is a bit of a hack, it dramatically
    // simplifies displaying the track context menu in the playback bar.
    pub library: Arc<Library>,
}

impl NowPlaying {
    fn track_album(&self) -> Option<&AlbumLink> {
        self.item.track()?.album.as_ref().or(match &self.origin {
            PlaybackOrigin::Album(album) => Some(album),
            _ => None,
        })
    }

    pub fn cover_destination(&self) -> Option<Nav> {
        match &self.item {
            Playable::Track(_) => self
                .track_album()
                .map(|album| Nav::AlbumDetail(album.clone(), None)),
            Playable::Episode(episode) => Some(Nav::ShowDetail(episode.show.clone())),
        }
    }

    pub fn cover_image_url(&self, width: f64, height: f64) -> Option<&str> {
        match &self.item {
            Playable::Track(_) => Some(&self.track_album()?.image(width, height)?.url),
            Playable::Episode(episode) => Some(&episode.image(width, height)?.url),
        }
    }

    pub fn cover_image_urls(&self, size: f64) -> Vec<Arc<str>> {
        match &self.item {
            Playable::Track(_) => {
                let Some(album) = self.track_album() else {
                    return Vec::new();
                };
                let mut urls = super::Image::cover_urls(&album.images, size);
                if let PlaybackOrigin::Album(origin) = &self.origin {
                    if origin.id == album.id {
                        for url in super::Image::cover_urls(&origin.images, size) {
                            if !urls.contains(&url) {
                                urls.push(url);
                            }
                        }
                    }
                }
                urls
            }
            Playable::Episode(episode) => super::Image::cover_urls(&episode.images, size),
        }
    }

    pub fn cover_image_metadata(&self) -> Option<(&str, (u32, u32))> {
        match &self.item {
            Playable::Track(track) => track.album.as_ref().and_then(|album| {
                album.images.get(0).map(|img| {
                    (
                        &*img.url,
                        (
                            img.width.unwrap_or(0) as u32,
                            img.height.unwrap_or(0) as u32,
                        ),
                    )
                })
            }),
            Playable::Episode(episode) => episode.images.get(0).map(|img| {
                (
                    &*img.url,
                    (
                        img.width.unwrap_or(0) as u32,
                        img.height.unwrap_or(0) as u32,
                    ),
                )
            }),
        }
    }
}

#[derive(Clone, Debug, Data)]
pub enum PlaybackOrigin {
    Home,
    Library,
    ArtistTracks(ArtistLink),
    ArtistTop(ArtistLink),
    Album(AlbumLink),
    Playlist(PlaylistLink),
    Show(ShowLink),
    Search(Arc<str>),
    SongRadio(TrackId),
}

impl PlaybackOrigin {
    pub fn for_list(&self, nav: &Nav) -> Self {
        // Plain track vectors are used by both Home and the artist overview.
        match (self, nav) {
            (Self::Home, Nav::ArtistDetail(artist) | Nav::ArtistTracks(artist)) => {
                Self::ArtistTop(artist.clone())
            }
            _ => self.clone(),
        }
    }

    pub fn is_ordered_list(&self) -> bool {
        matches!(
            self,
            Self::Library
                | Self::Home
                | Self::ArtistTop(_)
                | Self::ArtistTracks(_)
                | Self::Album(_)
        )
    }

    pub fn to_nav(&self) -> Nav {
        match &self {
            PlaybackOrigin::Home => Nav::Home,
            PlaybackOrigin::Library => Nav::SavedTracks,
            PlaybackOrigin::ArtistTracks(link) => Nav::ArtistTracks(link.clone()),
            PlaybackOrigin::ArtistTop(link) => Nav::ArtistDetail(link.clone()),
            PlaybackOrigin::Album(link) => Nav::AlbumDetail(link.clone(), None),
            PlaybackOrigin::Playlist(link) => Nav::PlaylistDetail(link.clone()),
            PlaybackOrigin::Show(link) => Nav::ShowDetail(link.clone()),
            PlaybackOrigin::Search(query) => Nav::SearchResults(query.clone()),
            PlaybackOrigin::SongRadio(seed) => Nav::SongRadio(*seed),
        }
    }
}

impl fmt::Display for PlaybackOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self {
            PlaybackOrigin::Home => f.write_str("Главная"),
            PlaybackOrigin::Library => f.write_str("Любимые треки"),
            PlaybackOrigin::ArtistTracks(link) | PlaybackOrigin::ArtistTop(link) => {
                link.name.fmt(f)
            }
            PlaybackOrigin::Album(link) => link.name.fmt(f),
            PlaybackOrigin::Playlist(link) => link.name.fmt(f),
            PlaybackOrigin::Show(link) => link.name.fmt(f),
            PlaybackOrigin::Search(query) => query.fmt(f),
            PlaybackOrigin::SongRadio(_) => f.write_str("Радио по треку"),
        }
    }
}

#[derive(Clone, Debug, Data)]
pub struct PlaybackPayload {
    pub origin: PlaybackOrigin,
    pub items: Vector<Playable>,
    pub position: usize,
}

#[test]
fn ordered_lists_keep_their_source() {
    let artist = ArtistLink::new("artist".into(), "Rae Sremmurd".into());
    let nav = Nav::ArtistDetail(artist.clone());
    let popular = PlaybackOrigin::Home.for_list(&nav);
    assert!(popular.is_ordered_list());
    assert_eq!(popular.to_nav(), nav);
    let all = PlaybackOrigin::ArtistTracks(artist.clone()).for_list(&Nav::ArtistTracks(artist));
    assert!(all.is_ordered_list());
    assert_ne!(popular.to_nav(), all.to_nav());
    assert!(PlaybackOrigin::Home.for_list(&Nav::Home).is_ordered_list());
    assert!(PlaybackOrigin::Library.is_ordered_list());
    assert!(!PlaybackOrigin::Search("test".into()).is_ordered_list());
}
