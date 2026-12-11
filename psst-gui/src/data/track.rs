use std::{convert::TryFrom, path::PathBuf, sync::Arc, time::Duration};

use druid::{im::Vector, Data, Lens};
use psst_core::item_id::{ItemId, ItemIdType};
use serde::{Deserialize, Serialize, Serializer};

use crate::data::{AlbumLink, ArtistLink};

#[derive(Clone, Debug, Data, Lens, Deserialize, Serialize)]
pub struct Track {
    #[serde(default)]
    pub id: TrackId,
    pub name: Arc<str>,
    pub album: Option<AlbumLink>,
    pub artists: Vector<ArtistLink>,
    #[serde(rename = "duration_ms")]
    #[serde(deserialize_with = "super::utils::deserialize_millis")]
    #[serde(serialize_with = "serialize_millis")]
    pub duration: Duration,
    pub disc_number: usize,
    pub track_number: usize,
    pub explicit: bool,
    pub is_local: bool,
    #[serde(skip)]
    pub local_path: Option<Arc<str>>,
    pub is_playable: Option<bool>,
    #[serde(default)]
    pub popularity: Option<u32>,
    pub play_count: Option<u64>,
    #[serde(skip)]
    pub track_pos: usize,
    #[serde(skip_serializing)]
    pub lyrics: Option<Arc<[TrackLines]>>,
}

fn serialize_millis<S: Serializer>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u64(duration.as_millis().try_into().unwrap_or(u64::MAX))
}

#[derive(Clone, Debug, Data, Deserialize, Serialize)]
pub struct LastTrack {
    track: Arc<Track>,
    local_file: Option<Arc<PathBuf>>,
}

impl LastTrack {
    pub fn from_track(track: &Arc<Track>) -> Self {
        let local_file =
            (track.id.0.id_type == ItemIdType::LocalFile).then(|| Arc::new(track.id.0.to_local()));
        Self {
            track: track.clone(),
            local_file,
        }
    }

    pub fn restore(&self, id: TrackId) -> Option<Arc<Track>> {
        if self.track.id.0.id != id.0.id {
            return None;
        }
        if let Some(path) = &self.local_file {
            if !path.is_file() {
                return None;
            }
            let mut track = self.track.as_ref().clone();
            track.id = TrackId(ItemId::from_local(path.as_ref().clone()));
            track.local_path = Some(path.to_string_lossy().as_ref().into());
            Some(Arc::new(track))
        } else {
            Some(self.track.clone())
        }
    }
}

impl Track {
    pub fn is_unavailable(&self) -> bool {
        self.id.0.id_type == ItemIdType::Unknown
            || (self.is_playable == Some(false) && self.local_path.is_none())
    }

    pub fn artist_name(&self) -> Arc<str> {
        self.artists
            .front()
            .map(|artist| artist.name.clone())
            .unwrap_or_else(|| "Unknown".into())
    }

    pub fn album_name(&self) -> Arc<str> {
        self.album
            .as_ref()
            .map(|album| album.name.clone())
            .unwrap_or_else(|| "Unknown".into())
    }

    pub fn url(&self) -> String {
        format!("https://open.spotify.com/track/{}", self.id.0.to_base62())
    }
}

#[derive(Clone, Debug, Data, Lens, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrackLines {
    pub start_time_ms: String,
    pub words: String,
    #[serde(default)]
    pub end_time_ms: String,
}

#[derive(Clone, Debug, Data, Lens)]
pub struct LyricLine {
    pub index: usize,
    pub offset_ms: Option<u64>,
    pub words: Arc<str>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Hash, Deserialize, Serialize)]
#[serde(try_from = "String")]
#[serde(into = "String")]
pub struct TrackId(pub ItemId);

impl Data for TrackId {
    fn same(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl TryFrom<String> for TrackId {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        ItemId::from_base62(&value, ItemIdType::Track)
            .ok_or("Invalid ID")
            .map(Self)
    }
}

impl From<TrackId> for String {
    fn from(id: TrackId) -> Self {
        id.0.to_base62()
    }
}

#[derive(Clone, Data, Debug, Deserialize)]
#[allow(dead_code)]
pub struct AudioAnalysis {
    pub segments: Vector<AudioSegment>,
}

#[derive(Clone, Data, Debug, Deserialize)]
#[allow(dead_code)]
pub struct AudioSegment {
    #[serde(flatten)]
    pub interval: TimeInterval,
    pub loudness_start: f64,
    pub loudness_max: f64,
    pub loudness_max_time: f64,
}

#[derive(Clone, Data, Debug, Deserialize)]
#[allow(dead_code)]
pub struct TimeInterval {
    #[serde(deserialize_with = "super::utils::deserialize_secs")]
    pub start: Duration,
    #[serde(deserialize_with = "super::utils::deserialize_secs")]
    pub duration: Duration,
    pub confidence: f64,
}
