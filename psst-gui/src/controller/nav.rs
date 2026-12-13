use crate::{
    cmd,
    data::{AppState, Nav},
    ui::{album, artist, library, playlist, radio, search, show},
};
use druid::widget::{prelude::*, Controller};
use druid::{
    commands, Code, Command, HotKey, InternalLifeCycle, KeyEvent, Selector, SysMods, WindowId,
};

pub struct NavController;

const LOAD_MOUNTED_ROUTE: Selector = Selector::new("app.load-mounted-route");

/// The shortcuts of the macOS-only main menu, matched here for the other
/// platforms.  Keep the two in sync.
fn menu_shortcut(key: &KeyEvent, window: WindowId) -> Option<Command> {
    if cfg!(target_os = "macos") {
        return None;
    }
    let pressed = |character: &str| HotKey::new(SysMods::Cmd, character).matches(key);

    Some(if pressed("1") {
        cmd::NAVIGATE.with(Nav::Home)
    } else if pressed("2") {
        cmd::NAVIGATE.with(Nav::SavedTracks)
    } else if pressed("3") {
        cmd::NAVIGATE.with(Nav::SavedAlbums)
    } else if pressed("4") {
        cmd::NAVIGATE.with(Nav::Shows)
    } else if pressed("l") {
        cmd::SET_FOCUS.to(cmd::WIDGET_SEARCH_INPUT)
    } else if pressed("f") {
        cmd::TOGGLE_FINDER.with(())
    } else if pressed("q") {
        // Closing the main window saves the config and then quits.
        commands::CLOSE_WINDOW.to(window)
    } else {
        return None;
    })
}

impl NavController {
    fn load_route_data(&self, ctx: &mut EventCtx, data: &mut AppState) {
        match &data.nav {
            Nav::Home | Nav::Lyrics | Nav::Preferences => {}
            Nav::SavedTracks => {
                if !data.library.saved_tracks.is_resolved()
                    && !data.library.saved_tracks.is_deferred(&())
                {
                    ctx.submit_command(library::LOAD_TRACKS);
                }
            }
            Nav::SavedAlbums => {
                if !data.library.saved_albums.is_resolved() {
                    ctx.submit_command(library::LOAD_ALBUMS);
                }
            }
            Nav::Shows => {
                if !data.library.saved_shows.is_resolved() {
                    ctx.submit_command(library::LOAD_SHOWS);
                }
            }
            Nav::SearchResults(query) => {
                search::load_query(ctx, data, query);
            }
            Nav::AlbumDetail(link, _) => {
                if !data.album_detail.album.contains(link) {
                    ctx.submit_command(album::LOAD_DETAIL.with(link.to_owned()));
                }
            }
            Nav::ArtistDetail(link) => {
                let detail = &data.artist_detail;
                if !detail.overview.contains(link) || !detail.albums.contains(link) {
                    ctx.submit_command(artist::LOAD_DETAIL.with(link.to_owned()));
                }
            }
            Nav::ArtistTracks(link) => {
                let detail = &data.artist_detail;
                if !detail.tracks.contains(link) && !detail.tracks.is_deferred(link) {
                    let albums = detail
                        .albums
                        .resolved()
                        .filter(|_| detail.albums.contains(link));
                    ctx.submit_command(
                        artist::LOAD_ALL_TRACKS.with((link.clone(), albums.cloned())),
                    );
                }
            }
            Nav::PlaylistDetail(link) => {
                if !data.playlist_detail.playlist.contains(link)
                    || !(data.playlist_detail.tracks.contains(link)
                        || data.playlist_detail.tracks.is_deferred(link))
                {
                    ctx.submit_command(playlist::load_detail(link.clone(), data));
                }
            }
            Nav::ShowDetail(link) => {
                if !data.show_detail.show.contains(link) {
                    ctx.submit_command(show::LOAD_DETAIL.with(link.to_owned()));
                }
            }
            Nav::SongRadio(seed) => {
                if !data.song_radio.contains(seed) {
                    ctx.submit_command(radio::LOAD_RESULTS.with(*seed));
                }
            }
        }
    }
}

impl<W> Controller<AppState, W> for NavController
where
    W: Widget<AppState>,
{
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut AppState,
        env: &Env,
    ) {
        match event {
            Event::Command(cmd) if cmd.is(cmd::NAVIGATE) => {
                let nav = cmd.get_unchecked(cmd::NAVIGATE);
                let previous = data.nav.route();
                data.navigate(nav);
                ctx.set_handled();
                if data.nav.route() == previous || matches!(data.nav, Nav::SearchResults(_)) {
                    self.load_route_data(ctx, data);
                }
            }
            Event::Command(cmd) if cmd.is(LOAD_MOUNTED_ROUTE) => {
                self.load_route_data(ctx, data);
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::NAVIGATE_BACK) => {
                let previous = data.nav.route();
                let count = cmd.get_unchecked(cmd::NAVIGATE_BACK);
                for _ in 0..*count {
                    data.navigate_back();
                }
                ctx.set_handled();
                if data.nav.route() == previous {
                    self.load_route_data(ctx, data);
                }
            }
            Event::Command(cmd) if cmd.is(cmd::NAVIGATE_REFRESH) => {
                data.refresh_playlist();
                ctx.set_handled();
                self.load_route_data(ctx, data);
            }
            Event::Command(cmd) if cmd.is(cmd::TOGGLE_LYRICS) => {
                data.canvas_expanded = false;
                if matches!(data.nav, Nav::Lyrics) {
                    data.navigate_back();
                } else {
                    data.show_now_playing = Some(!data.show_now_playing.unwrap_or(false));
                }
                ctx.set_handled();
            }
            Event::MouseDown(cmd) if cmd.button.is_x1() => {
                let previous = data.nav.route();
                data.navigate_back();
                if data.nav.route() == previous {
                    self.load_route_data(ctx, data);
                }
                ctx.set_handled();
            }
            Event::KeyDown(key) if key.mods.ctrl() && key.code == Code::KeyR => {
                data.refresh_all();
                ctx.set_handled();
                self.load_route_data(ctx, data);
            }
            Event::KeyDown(key) => {
                if key.key == druid::KbKey::Escape && matches!(data.nav, Nav::Preferences) {
                    ctx.submit_command(cmd::NAVIGATE_BACK.with(1));
                    ctx.set_handled();
                } else if let Some(command) = menu_shortcut(key, ctx.window_id()) {
                    ctx.submit_command(command);
                    ctx.set_handled();
                } else {
                    child.event(ctx, event, data, env);
                }
            }
            _ => {
                child.event(ctx, event, data, env);
            }
        }
    }

    fn update(
        &mut self,
        child: &mut W,
        ctx: &mut UpdateCtx,
        old: &AppState,
        data: &AppState,
        env: &Env,
    ) {
        child.update(ctx, old, data, env);
        if old.nav.route() != data.nav.route() {
            // A route's first command must reach its newly mounted widgets.
            ctx.submit_command(LOAD_MOUNTED_ROUTE);
        }
    }

    fn lifecycle(
        &mut self,
        child: &mut W,
        ctx: &mut LifeCycleCtx,
        event: &LifeCycle,
        data: &AppState,
        env: &Env,
    ) {
        if let LifeCycle::WidgetAdded = event {
            // Loads the library's saved tracks without the user needing to click on the tab.
            ctx.submit_command(library::LOAD_TRACKS);
            // Load the last route, or the default.
            ctx.submit_command(
                cmd::NAVIGATE.with(data.config.last_route.to_owned().unwrap_or_default()),
            );
        }
        if let LifeCycle::Internal(InternalLifeCycle::RouteFocusChanged { new: None, .. }) = event {
            // Without a focused widget, druid drops key events, shortcuts
            // included.  So when a text box gives the focus up, hand it to the
            // playback bar, which cannot see focus changes elsewhere itself.
            ctx.submit_command(cmd::SET_FOCUS.to(cmd::WIDGET_PLAYBACK));
        }
        child.lifecycle(ctx, event, data, env)
    }
}
