use std::{error, fmt};

use druid::Data;

#[derive(Clone, Debug, Data)]
pub enum Error {
    WebApiError(String),
    WebApiStatus(u16),
    SpotifyUnavailableInRegion,
}

impl error::Error for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::WebApiError(err) => f.write_str(err),
            Self::WebApiStatus(code) => write!(f, "Spotify responded with HTTP status {code}"),
            Self::SpotifyUnavailableInRegion => {
                f.write_str("Spotify denied access for this country (403).")
            }
        }
    }
}
