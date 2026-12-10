use std::sync::Arc;

use druid::Data;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::data::track::TrackId;
use crate::data::{AlbumLink, ArtistLink, PlaylistLink, ShowLink};

#[derive(Copy, Clone, Debug, Data, PartialEq, Eq, Hash)]
pub enum Route {
    Home,
    Preferences,
    Lyrics,
    SavedTracks,
    SavedAlbums,
    Shows,
    SearchResults,
    ArtistDetail,
    ArtistTracks,
    AlbumDetail,
    ShowDetail,
    PlaylistDetail,
    SongRadio,
}

#[derive(Clone, Debug, Data, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Nav {
    #[default]
    Home,
    Preferences,
    Lyrics,
    SavedTracks,
    SavedAlbums,
    Shows,
    SearchResults(Arc<str>),
    AlbumDetail(AlbumLink, Option<TrackId>),
    ArtistDetail(ArtistLink),
    ArtistTracks(ArtistLink),
    PlaylistDetail(PlaylistLink),
    ShowDetail(ShowLink),
    SongRadio(TrackId),
}

impl Nav {
    pub fn route(&self) -> Route {
        match self {
            Nav::Home => Route::Home,
            Nav::Preferences => Route::Preferences,
            Nav::Lyrics => Route::Lyrics,
            Nav::SavedTracks => Route::SavedTracks,
            Nav::SavedAlbums => Route::SavedAlbums,
            Nav::Shows => Route::Shows,
            Nav::SearchResults(_) => Route::SearchResults,
            Nav::AlbumDetail(_, _) => Route::AlbumDetail,
            Nav::ArtistDetail(_) => Route::ArtistDetail,
            Nav::ArtistTracks(_) => Route::ArtistTracks,
            Nav::PlaylistDetail(_) => Route::PlaylistDetail,
            Nav::ShowDetail(_) => Route::ShowDetail,
            Nav::SongRadio(_) => Route::SongRadio,
        }
    }

    pub fn title(&self) -> String {
        match self {
            Nav::Home => "Главная".to_string(),
            Nav::Preferences => "Настройки".to_string(),
            Nav::Lyrics => "Текст песни".to_string(),
            Nav::SavedTracks => "Любимые треки".to_string(),
            Nav::SavedAlbums => "Сохранённые альбомы".to_string(),
            Nav::Shows => "Подкасты".to_string(),
            Nav::SearchResults(query) => query.to_string(),
            Nav::AlbumDetail(link, _) => link.name.to_string(),
            Nav::ArtistDetail(link) => link.name.to_string(),
            Nav::ArtistTracks(link) => format!("Все треки · {}", link.name),
            Nav::PlaylistDetail(link) => link.name.to_string(),
            Nav::ShowDetail(link) => link.name.to_string(),
            Nav::SongRadio(_) => "Радио по треку".to_string(),
        }
    }

    pub fn full_title(&self) -> String {
        match self {
            Nav::Home => "Главная".to_string(),
            Nav::Preferences => "Настройки".to_string(),
            Nav::Lyrics => "Текст песни".to_string(),
            Nav::SavedTracks => "Любимые треки".to_string(),
            Nav::SavedAlbums => "Сохранённые альбомы".to_string(),
            Nav::Shows => "Сохранённые подкасты".to_string(),
            Nav::SearchResults(query) => format!("Поиск «{query}»"),
            Nav::AlbumDetail(link, _) => format!("Альбом «{}»", link.name),
            Nav::ArtistDetail(link) => format!("Исполнитель «{}»", link.name),
            Nav::ArtistTracks(link) => format!("Все треки · {}", link.name),
            Nav::PlaylistDetail(link) => format!("Плейлист «{}»", link.name),
            Nav::ShowDetail(link) => format!("Подкаст «{}»", link.name),
            Nav::SongRadio(_) => "Радио по треку".to_string(),
        }
    }
}

#[derive(Clone, Debug, Data, Eq, PartialEq, Hash)]
pub enum SpotifyUrl {
    Playlist(Arc<str>),
    Artist(Arc<str>),
    Album(Arc<str>),
    Track(Arc<str>),
    Show(Arc<str>),
}

impl SpotifyUrl {
    pub fn parse(url: &str) -> Option<Self> {
        let url = Url::parse(url).ok()?;
        let mut segments = url.path_segments()?;
        let entity = segments.next()?;
        let id = segments.next()?;
        match entity {
            "playlist" => Some(Self::Playlist(id.into())),
            "artist" => Some(Self::Artist(id.into())),
            "album" => Some(Self::Album(id.into())),
            "track" => Some(Self::Track(id.into())),
            "show" => Some(Self::Show(id.into())),
            _ => None,
        }
    }

    pub fn id(&self) -> Arc<str> {
        match self {
            SpotifyUrl::Playlist(id) => id.clone(),
            SpotifyUrl::Artist(id) => id.clone(),
            SpotifyUrl::Album(id) => id.clone(),
            SpotifyUrl::Track(id) => id.clone(),
            SpotifyUrl::Show(id) => id.clone(),
        }
    }
}
