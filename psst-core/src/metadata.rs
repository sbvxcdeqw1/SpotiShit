use std::time::Duration;

use crate::{
    error::Error,
    item_id::{FileId, ItemId, ItemIdType},
    player::file::{AudioFormat, MediaFile, MediaPath},
    session::SessionService,
};

use librespot_protocol::metadata::{AudioFile, Episode, Restriction, Track};
use librespot_protocol::{
    canvaz::{entity_canvaz_response::Canvaz, Type as CanvasType},
    metadata::restriction::Country_restriction,
};
use protobuf::{well_known_types::empty::Empty, CodedOutputStream, Message, UnknownValueRef};

pub fn canvas_request(track_uri: &str) -> Result<Vec<u8>, Error> {
    let mut entity = Vec::new();
    {
        let mut output = CodedOutputStream::vec(&mut entity);
        output.write_string(1, track_uri)?;
        output.flush()?;
    }
    let mut request = Vec::new();
    {
        let mut output = CodedOutputStream::vec(&mut request);
        output.write_bytes(1, &entity)?;
        output.flush()?;
    }
    Ok(request)
}

pub struct CanvasVideo {
    pub url: String,
    pub file_id: String,
}

pub fn canvas_video(response: &[u8], track_uri: &str) -> Result<Option<CanvasVideo>, Error> {
    // The response contains repeated Canvas messages in field one.
    let envelope = Empty::parse_from_bytes(response)?;
    for (field, value) in envelope.special_fields.unknown_fields().iter() {
        let (1, UnknownValueRef::LengthDelimited(bytes)) = (field, value) else {
            continue;
        };
        let canvas = Canvaz::parse_from_bytes(bytes)?;
        if canvas.entity_uri == track_uri
            && matches!(
                canvas.type_.enum_value(),
                Ok(CanvasType::VIDEO
                    | CanvasType::VIDEO_LOOPING
                    | CanvasType::VIDEO_LOOPING_RANDOM)
            )
            && !canvas.url.is_empty()
        {
            return Ok(Some(CanvasVideo {
                url: canvas.url,
                file_id: canvas.file_id,
            }));
        }
    }
    Ok(None)
}

pub trait Fetch: protobuf::Message {
    fn uri(id: ItemId) -> String;
    fn fetch(session: &SessionService, id: ItemId) -> Result<Self, Error> {
        session.connected()?.get_mercury_protobuf(Self::uri(id))
    }
}

impl Fetch for Track {
    fn uri(id: ItemId) -> String {
        format!("hm://metadata/3/track/{}", id.to_base16())
    }
}

impl Fetch for Episode {
    fn uri(id: ItemId) -> String {
        format!("hm://metadata/3/episode/{}", id.to_base16())
    }
}

pub trait ToMediaPath {
    fn is_restricted_in_region(&self, country: &str) -> bool;
    fn find_allowed_alternative(&self, country: &str) -> Option<ItemId>;
    fn to_media_path(&self, preferred_bitrate: usize) -> Option<MediaPath>;
}

impl ToMediaPath for Track {
    fn is_restricted_in_region(&self, country: &str) -> bool {
        self.restriction
            .iter()
            .any(|rest| is_restricted_in_region(rest, country))
    }

    fn find_allowed_alternative(&self, country: &str) -> Option<ItemId> {
        let alt_track = self
            .alternative
            .iter()
            .find(|alt_track| !alt_track.is_restricted_in_region(country))?;
        ItemId::from_raw(alt_track.gid.as_ref()?, ItemIdType::Track)
    }

    fn to_media_path(&self, preferred_bitrate: usize) -> Option<MediaPath> {
        let file = select_preferred_file(&self.file, preferred_bitrate)?;
        Some(MediaPath {
            item_id: ItemId::from_raw(self.gid.as_ref()?, ItemIdType::Track)?,
            file_id: FileId::from_raw(file.file_id.as_ref()?)?,
            file_format: AudioFormat::from_protocol(file.format()),
            duration: Duration::from_millis(self.duration? as u64),
        })
    }
}

impl ToMediaPath for Episode {
    fn is_restricted_in_region(&self, country: &str) -> bool {
        self.restriction
            .iter()
            .any(|rest| is_restricted_in_region(rest, country))
    }

    fn find_allowed_alternative(&self, _country: &str) -> Option<ItemId> {
        None
    }

    fn to_media_path(&self, preferred_bitrate: usize) -> Option<MediaPath> {
        let file = select_preferred_file(&self.audio, preferred_bitrate)?;
        Some(MediaPath {
            item_id: ItemId::from_raw(self.gid.as_ref()?, ItemIdType::Podcast)?,
            file_id: FileId::from_raw(file.file_id.as_ref()?)?,
            file_format: AudioFormat::from_protocol(file.format()),
            duration: Duration::from_millis(self.duration? as u64),
        })
    }
}

fn select_preferred_file(files: &[AudioFile], preferred_bitrate: usize) -> Option<&AudioFile> {
    MediaFile::supported_audio_formats_for_bitrate(preferred_bitrate)
        .iter()
        .find_map(|&preferred_format| {
            files
                .iter()
                .find(|file| file.format == Some(preferred_format.into()))
        })
}

fn is_restricted_in_region(restriction: &Restriction, country: &str) -> bool {
    if let Some(list) = &restriction.country_restriction {
        return match list {
            Country_restriction::CountriesAllowed(allowed) => {
                !is_country_in_list(allowed.as_bytes(), country.as_bytes())
            }
            Country_restriction::CountriesForbidden(forbidden) => {
                is_country_in_list(forbidden.as_bytes(), country.as_bytes())
            }
            _ => false,
        };
    }
    false
}

fn is_country_in_list(countries: &[u8], country: &[u8]) -> bool {
    countries.chunks(2).any(|code| code == country)
}
