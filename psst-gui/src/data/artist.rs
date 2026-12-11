use std::sync::Arc;

use druid::{im::Vector, Data, Lens};
use serde::{Deserialize, Serialize};

use crate::data::{Album, Cached, Image, Promise, Track};

#[derive(Clone, Data, Lens)]
pub struct ArtistDetail {
    pub artist: Promise<Artist, ArtistLink>,
    pub albums: Promise<ArtistAlbums, ArtistLink>,
    pub overview: Promise<Cached<ArtistOverview>, ArtistLink>,
    pub tracks: Promise<ArtistTracks, ArtistLink>,
}

#[derive(Clone, Data, Lens)]
pub struct ArtistTracks {
    pub artist: ArtistLink,
    pub tracks: Vector<Arc<Track>>,
    pub failed_releases: usize,
    pub loading: bool,
}

#[derive(Clone, Data, Lens, Deserialize)]
#[serde(from = "ArtistFields")]
pub struct Artist {
    pub id: Arc<str>,
    pub name: Arc<str>,
    pub images: Vector<Image>,
}

impl Artist {
    pub fn new(id: Arc<str>, name: Arc<str>, images: Vector<Image>) -> Self {
        Self {
            name: localized_artist_name(&id, name),
            id,
            images,
        }
    }

    pub fn image(&self, width: f64, height: f64) -> Option<&Image> {
        Image::at_least_of_size(&self.images, width, height)
    }

    pub fn link(&self) -> ArtistLink {
        ArtistLink::new(self.id.clone(), self.name.clone())
    }
}

#[derive(Deserialize)]
struct ArtistFields {
    id: Arc<str>,
    name: Arc<str>,
    images: Vector<Image>,
}

impl From<ArtistFields> for Artist {
    fn from(artist: ArtistFields) -> Self {
        Self::new(artist.id, artist.name, artist.images)
    }
}

#[derive(Clone, Data, Lens)]
pub struct ArtistAlbums {
    pub albums: Vector<Arc<Album>>,
    pub singles: Vector<Arc<Album>>,
    pub compilations: Vector<Arc<Album>>,
    pub appears_on: Vector<Arc<Album>>,
}

/// Everything the artist page reads out of a single `queryArtistOverview`
/// response: the artist profile, popular tracks and related artists.
#[derive(Clone, Data, Lens)]
pub struct ArtistOverview {
    pub info: ArtistInfo,
    pub top_tracks: Vector<Arc<Track>>,
    pub related: Vector<Artist>,
}

#[derive(Clone, Data, Lens)]
pub struct ArtistInfo {
    pub main_image: Arc<str>,
    pub stats: ArtistStats,
    pub bio: String,
    pub artist_links: Vector<String>,
}

#[derive(Clone, Data, Lens)]
pub struct ArtistStats {
    pub followers: i64,
    pub monthly_listeners: i64,
    pub world_rank: i64,
}

#[derive(Clone, Debug, Data, Lens, Eq, PartialEq, Hash, Deserialize, Serialize)]
#[serde(from = "ArtistLinkFields")]
pub struct ArtistLink {
    pub id: Arc<str>,
    pub name: Arc<str>,
}

impl ArtistLink {
    pub fn new(id: Arc<str>, name: Arc<str>) -> Self {
        Self {
            name: localized_artist_name(&id, name),
            id,
        }
    }

    pub fn url(&self) -> String {
        format!("https://open.spotify.com/artist/{id}", id = self.id)
    }
}

#[derive(Deserialize)]
struct ArtistLinkFields {
    id: Arc<str>,
    name: Arc<str>,
}

impl From<ArtistLinkFields> for ArtistLink {
    fn from(artist: ArtistLinkFields) -> Self {
        Self::new(artist.id, artist.name)
    }
}

fn localized_artist_name(id: &str, name: Arc<str>) -> Arc<str> {
    match (id, name.as_ref()) {
        ("7wb9PPpmdyZ1MTPRXLtIxE", "9 Gramm") => "9 Грамм".into(),
        ("7as5DY4Rz9jac9tgoTrj9H", "Basta") => "Баста".into(),
        ("3gmRhbUWDRrYqk6EHnckrA", "Gorod 312") => "Город 312".into(),
        _ => name,
    }
}
