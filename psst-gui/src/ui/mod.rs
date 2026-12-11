use crate::data::config::SortCriteria;
use crate::data::Track;
use crate::error::Error;
use crate::{
    cmd,
    controller::{
        AfterDelay, AlertCleanupController, NavController, SessionController, SortController,
    },
    data::{
        config::SortOrder, Alert, AlertStyle, AppState, Config, Nav, Playable, Playback, Route,
        ALERT_DURATION,
    },
    webapi::WebApi,
    widget::{
        icons, icons::SvgIcon, Border, Empty, MyWidgetExt, Overlay, RemoteImage, ThemeScope,
        ViewDispatcher,
    },
};
use credits::TrackCredits;
use druid::widget::Controller;
use druid::KbKey;
use druid::{
    im::Vector,
    widget::{
        Button, CrossAxisAlignment, Either, Flex, Label, LineBreaking, List, Scroll, Slider, Split,
        ViewSwitcher,
    },
    Color, Env, Insets, Key, LensExt, Menu, MenuItem, Selector, Widget, WidgetExt, WindowDesc,
};
use druid_shell::Cursor;
use std::sync::Arc;
use std::time::Duration;

pub mod album;
pub mod artist;
pub mod credits;
pub mod episode;
pub mod find;
pub mod home;
pub mod library;
pub mod lyrics;
pub mod menu;
pub mod playable;
pub mod playback;
pub mod playlist;
pub mod preferences;
#[cfg(windows)]
mod resources;
pub mod radio;
pub mod search;
pub mod show;
#[cfg(windows)]
mod taskbar;
pub mod theme;
#[cfg(windows)]
mod titlebar;
pub mod track;
mod track_remove;
pub mod user;
pub mod utils;
#[cfg(windows)]
mod video;

pub const DOWNLOAD_ARTWORK: Selector<(String, String)> = Selector::new("app.artwork.download");

pub fn main_window(config: &Config) -> WindowDesc<AppState> {
    let root = root_widget();
    #[cfg(windows)]
    let root = crate::updates::attach(root);
    let win = WindowDesc::new(root)
        .title(compute_main_window_title)
        .with_min_size((theme::grid(88.0), theme::grid(50.0)))
        .window_size(config.window_size)
        .show_title(false)
        .transparent_titlebar(true);
    #[cfg(windows)]
    let win = win.show_titlebar(false);
    if cfg!(target_os = "macos") {
        win.menu(menu::main_menu)
    } else {
        win
    }
}

/// On Windows, the window size includes the titlebar.
fn with_titlebar(width: f64, height: f64) -> (f64, f64) {
    const WINDOWS_TITLEBAR_OFFSET: f64 = 56.0;
    if cfg!(target_os = "windows") {
        (width, height + WINDOWS_TITLEBAR_OFFSET)
    } else {
        (width, height)
    }
}

pub fn account_setup_window() -> WindowDesc<AppState> {
    let win = WindowDesc::new(account_setup_widget())
        .title("Вход")
        .window_size(with_titlebar(theme::grid(50.0), theme::grid(45.0)))
        .resizable(false)
        .show_title(false)
        .transparent_titlebar(true);
    if cfg!(target_os = "macos") {
        win.menu(menu::main_menu)
    } else {
        win
    }
}

pub fn artwork_window() -> WindowDesc<AppState> {
    let win_size = (theme::grid(50.0), theme::grid(50.0));

    // On Windows, the window size includes the titlebar, so we need to account for it
    let win_size = if cfg!(target_os = "windows") {
        const WINDOWS_TITLEBAR_OFFSET: f64 = 24.0; // Standard Windows titlebar height
        (win_size.0, win_size.1 + WINDOWS_TITLEBAR_OFFSET)
    } else {
        win_size
    };

    let win = WindowDesc::new(artwork_widget())
        .window_size(win_size)
        .resizable(false)
        .show_title(false)
        .transparent_titlebar(true)
        .title(|data: &AppState, _env: &_| {
            data.playback
                .now_playing
                .as_ref()
                .map(|np| match &np.item {
                    Playable::Track(track) => {
                        format!("{} - {}", track.album_name(), track.artist_name())
                    }
                    Playable::Episode(episode) => episode.name.to_string(),
                })
                .unwrap_or_else(|| "Сейчас играет".to_string())
        });

    if cfg!(target_os = "macos") {
        win.menu(menu::main_menu)
    } else {
        win
    }
}

fn account_setup_widget() -> impl Widget<AppState> {
    ThemeScope::new(
        preferences::account_setup_widget()
            .background(theme::BACKGROUND_DARK)
            .expand(),
    )
}

struct ArtworkController;

impl<W: Widget<AppState>> Controller<AppState, W> for ArtworkController {
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut druid::EventCtx,
        event: &druid::Event,
        data: &mut AppState,
        env: &druid::Env,
    ) {
        if let druid::Event::WindowConnected = event {
            ctx.request_focus();
            ctx.set_handled();
        }

        if let druid::Event::KeyDown(key_event) = event {
            // Handle D key for download
            if key_event.key == KbKey::Character('d'.into()) {
                if let Some(np) = &data.playback.now_playing {
                    if let Some((url, _)) = np.cover_image_metadata() {
                        let title = match &np.item {
                            Playable::Track(track) => track
                                .album
                                .as_ref()
                                .map(|a| a.name.as_ref())
                                .unwrap_or("Неизвестный альбом"),
                            Playable::Episode(episode) => episode.show.name.as_ref(),
                        };
                        ctx.submit_command(
                            DOWNLOAD_ARTWORK.with((url.to_string(), title.to_string())),
                        );
                        ctx.set_handled();
                    }
                }
            }
        }
        child.event(ctx, event, data, env);
    }
}

pub fn artwork_widget() -> impl Widget<AppState> {
    RemoteImage::new(utils::placeholder_widget(), move |data: &AppState, _| {
        data.playback
            .now_playing
            .as_ref()
            .and_then(|np| np.cover_image_url(512.0, 512.0))
            .map(|url| url.into())
    })
    .expand()
    .background(theme::BACKGROUND_DARK)
    .controller(ArtworkController)
}

fn root_widget() -> impl Widget<AppState> {
    #[cfg(windows)]
    let update_button = crate::updates::button();
    #[cfg(not(windows))]
    let update_button = Empty;
    #[cfg(windows)]
    let toolbar_search = search::toolbar_widget();
    #[cfg(not(windows))]
    let toolbar_search = Empty;

    let playlists = Scroll::new(playlist::list_widget())
        .vertical()
        .expand_height();

    let playlists = Flex::column()
        .must_fill_main_axis(true)
        .with_child(sidebar_menu_widget())
        .with_default_spacer()
        .with_flex_child(playlists, 1.0)
        .padding(if cfg!(target_os = "macos") {
            // Accommodate the window controls on Mac.
            Insets::new(0.0, 24.0, 0.0, 0.0)
        } else {
            Insets::ZERO
        });

    let controls = Flex::column()
        .with_default_spacer()
        .with_child(user::user_widget())
        .center()
        .fix_height(56.0)
        .background(Border::Top.with_color(theme::GREY_500));

    let sidebar = Flex::column()
        .with_flex_child(playlists, 1.0)
        .with_child(controls)
        .background(theme::BACKGROUND_DARK);

    let topbar = Flex::row()
        .must_fill_main_axis(true)
        .with_child(topbar_back_button_widget())
        .with_flex_child(topbar_title_widget(), 1.0)
        .with_child(toolbar_search)
        .with_child(update_button)
        .with_child(
            Button::new("Текст песни")
                .on_click(|ctx, _, _| ctx.submit_command(cmd::TOGGLE_LYRICS))
                .padding_horizontal(theme::grid(0.5)),
        )
        .with_child(topbar_sort_widget())
        .padding((8.0, 4.0))
        .background(Border::Bottom.with_color(theme::GREY_500));

    let main = Flex::column()
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .with_child(topbar)
        .with_flex_child(audio_content_widget(), 1.0)
        .background(theme::BACKGROUND_LIGHT);

    let split = Split::columns(sidebar, main)
        .split_point(0.17)
        .bar_size(1.0)
        .min_size(174.0, 300.0)
        .min_bar_area(1.0)
        .solid_bar(true);

    let shell = Flex::column();
    #[cfg(windows)]
    let shell = shell.with_child(titlebar::widget());
    let shell = shell
        .with_flex_child(split, 1.0)
        .with_child(playback::panel_widget());
    #[cfg(windows)]
    let shell = shell
        .controller(titlebar::RememberWindow::default())
        .controller(taskbar::TaskbarControls::default());

    let shell = album::attach_play_counts_loader(ThemeScope::new(shell));
    artist::attach_tracks_loader(search::attach(shell))
        .controller(SessionController)
        .controller(NavController)
        .controller(SortController)
        .on_command(track_remove::ASK, |ctx, removal, _| {
            ctx.new_window(track_remove::window(
                removal,
                ctx.window_id(),
                ctx.window().clone(),
            ));
        })
        .on_update(|ctx, old: &AppState, new: &AppState, _| {
            let track = lyrics::visible_track(new);
            if track != lyrics::visible_track(old) {
                if let Some(track) = track {
                    if !new.lyrics.contains(&track) && !new.lyrics.is_deferred(&track) {
                        if let Some(track) = lyrics::playing_track(new) {
                            ctx.submit_command(lyrics::SHOW_LYRICS.with(track.clone()));
                        }
                    }
                    if cfg!(windows) {
                        if !new.canvas.contains(&track) && !new.canvas.is_deferred(&track) {
                            ctx.submit_command(lyrics::LOAD_CANVAS.with(track));
                        }
                    }
                }
            }
        })
        .on_command_async(
            lyrics::SHOW_LYRICS,
            lyrics::load_lyrics,
            |_, data, track| data.lyrics.defer(track.id),
            |_, data, (track, result)| data.lyrics.update((track.id, result)),
        )
        .on_command_async(
            lyrics::LOAD_CANVAS,
            |track| WebApi::global().get_canvas_preview(track),
            |_, data, track| data.canvas.defer(track),
            |_, data, response| {
                if let Err(error) = &response.1 {
                    log::warn!("Canvas request failed: {error}");
                }
                data.canvas.update(response);
            },
        )
        .on_command_async(
            preferences::CHANGE_VLESS,
            preferences::change_vless,
            |_, data, _| {
                data.preferences.vless_pending = true;
                data.preferences.vless_status = Some("Проверяем настройки VLESS…".into());
            },
            |_, data, (_, result)| {
                data.preferences.vless_pending = false;
                data.preferences.vless_status = Some(result.unwrap_or_else(|error| error));
            },
        )
        .on_command_async(
            cmd::LOAD_TRACK_CREDITS,
            |track: Arc<Track>| {
                log::debug!("fetching credits for track: {}", track.name);
                WebApi::global().get_track_credits(&track.id.0.to_base62())
            },
            |_, data: &mut AppState, _| {
                data.credits = None;
            },
            |_ctx, data, (_track, result): (Arc<Track>, Result<TrackCredits, Error>)| match result {
                Ok(credits) => {
                    data.credits = Some(credits);
                }
                Err(err) => {
                    log::error!("Failed to fetch credits for {}: {:?}", _track.name, err);
                    data.error_alert(format!("Failed to fetch track credits: {err}"));
                }
            },
        )
    // .debug_invalidation()
    // .debug_widget_id()
    // .debug_paint_layout()
}

fn alert_widget() -> impl Widget<AppState> {
    const BG: Key<Color> = Key::new("app.alert.BG");
    const DISMISS_ALERT: Selector<usize> = Selector::new("app.alert.dismiss");

    List::new(|| {
        Flex::row()
            .with_child(
                Label::dynamic(|alert: &Alert, _| match alert.style {
                    AlertStyle::Error => "Ошибка".to_string(),
                    AlertStyle::Info => String::new(),
                })
                .with_font(theme::UI_FONT_MEDIUM),
            )
            .with_default_spacer()
            .with_flex_child(Label::raw().lens(Alert::message), 1.0)
            .padding(theme::grid(2.0))
            .background(BG)
            .env_scope(|env, alert: &Alert| {
                env.set(
                    BG,
                    match alert.style {
                        AlertStyle::Error => env.get(theme::RED),
                        AlertStyle::Info => env.get(theme::GREY_600),
                    },
                )
            })
            .controller(AfterDelay::new(
                ALERT_DURATION,
                |ctx, alert: &mut Alert, _| {
                    ctx.submit_command(DISMISS_ALERT.with(alert.id));
                },
            ))
    })
    .lens(AppState::alerts)
    .on_command(DISMISS_ALERT, |_, &id, state| {
        state.dismiss_alert(id);
    })
    .controller(AlertCleanupController)
}

/// The find bar of the current page.  It lives above the pages, since a bar
/// inside each page would also answer the find shortcut while hidden.
fn finder_widget() -> impl Widget<AppState> {
    ViewSwitcher::new(
        |state: &AppState, _| state.nav.route(),
        |route: &Route, _, _| match route {
            Route::SavedTracks => {
                find::finder_widget(cmd::FIND_IN_SAVED_TRACKS, "Поиск в любимых треках…")
                    .lens(AppState::finder)
                    .boxed()
            }
            Route::PlaylistDetail => {
                find::finder_widget(cmd::FIND_IN_PLAYLIST, "Поиск в плейлисте…")
                    .lens(AppState::finder)
                    .boxed()
            }
            _ => Empty.boxed(),
        },
    )
}

fn route_widget() -> impl Widget<AppState> {
    let routes = ViewDispatcher::new(
        |state: &AppState, _| state.nav.route(),
        |route: &Route, _, _| match route {
            Route::Home => Scroll::new(home::home_widget().padding(theme::grid(1.0)))
                .vertical()
                .boxed(),
            Route::Lyrics => lyrics::lyrics_widget(false).boxed(),
            Route::Preferences => preferences::preferences_widget().boxed(),
            Route::SavedTracks => {
                Scroll::new(library::saved_tracks_widget().padding(theme::grid(1.0)))
                    .vertical()
                    .boxed()
            }
            Route::SavedAlbums => {
                Scroll::new(library::saved_albums_widget().padding(theme::grid(1.0)))
                    .vertical()
                    .boxed()
            }
            Route::Shows => Scroll::new(library::saved_shows_widget().padding(theme::grid(1.0)))
                .vertical()
                .boxed(),
            Route::SearchResults => search::results_widget().padding(theme::grid(1.0)).boxed(),
            Route::AlbumDetail => Scroll::new(album::detail_widget().padding(theme::grid(1.0)))
                .vertical()
                .boxed(),
            Route::ArtistDetail => Scroll::new(artist::detail_widget().padding(theme::grid(1.0)))
                .vertical()
                .boxed(),
            Route::ArtistTracks => Scroll::new(artist::all_tracks_widget().padding(theme::grid(1.0)))
                .vertical()
                .boxed(),
            Route::PlaylistDetail => {
                Scroll::new(playlist::detail_widget().padding(theme::grid(1.0)))
                    .vertical()
                    .boxed()
            }
            Route::ShowDetail => Scroll::new(show::detail_widget().padding(theme::grid(1.0)))
                .vertical()
                .boxed(),
            Route::SongRadio => Scroll::new(radio::results_widget().padding(theme::grid(1.0)))
                .vertical()
                .boxed(),
        },
    )
    .expand();

    Flex::column()
        .with_child(finder_widget())
        .with_flex_child(routes, 1.0)
}

fn audio_content_widget() -> impl Widget<AppState> {
    Flex::row()
        .with_flex_child(Overlay::bottom(route_widget(), alert_widget()), 1.0)
        .with_child(lyrics::SidebarWidth::new(ViewSwitcher::new(
            |state: &AppState, _| lyrics::sidebar_open(state),
            |open, _, _| {
                if *open {
                    lyrics::lyrics_widget(true).expand_height().boxed()
                } else {
                    Empty.boxed()
                }
            },
        )))
}

fn sidebar_menu_widget() -> impl Widget<AppState> {
    let menu = Flex::column().with_spacer(12.0);
    #[cfg(not(windows))]
    let menu = menu.with_child(search::input_widget().padding(8.0));
    menu.with_child(sidebar_link_widget(
        "Главная",
        Some(&icons::HOME),
        Nav::Home,
    ))
    .with_child(sidebar_link_widget(
        "Треки",
        Some(&icons::MUSIC_NOTE),
        Nav::SavedTracks,
    ))
    .with_child(sidebar_link_widget(
        "Альбомы",
        Some(&icons::ALBUM),
        Nav::SavedAlbums,
    ))
    .with_child(sidebar_link_widget(
        "Подкасты",
        Some(&icons::PODCAST),
        Nav::Shows,
    ))
    .with_child(
        Flex::column()
            .with_child(
                Button::new("Spotify DJ")
                    .on_click(|ctx, _, _| {
                        ctx.submit_command(cmd::PLAY_SPOTIFY_DJ.to(cmd::WIDGET_PLAYBACK));
                    })
                    .disabled_if(|state: &AppState, _| state.starting_dj)
                    .expand_width(),
            )
            .with_child(Either::new(
                |state: &AppState, _| state.starting_dj || state.spotify_dj_active,
                Button::dynamic(|state: &AppState, _| {
                    if state.changing_dj_mix {
                        "Меняем подборку…".to_owned()
                    } else {
                        "Сменить подборку".to_owned()
                    }
                })
                .on_click(|ctx, _, _| {
                    ctx.submit_command(cmd::CHANGE_SPOTIFY_DJ_MIX.to(cmd::WIDGET_PLAYBACK));
                })
                .disabled_if(|state, _| state.starting_dj || state.changing_dj_mix)
                .expand_width()
                .padding((0.0, 4.0, 0.0, 0.0)),
                Empty,
            ))
            .padding((theme::grid(1.0), theme::grid(0.5))),
    )
    .padding((8.0, 0.0))
}

fn sidebar_link_widget(
    title: &str,
    icon: Option<&icons::SvgIcon>,
    link_nav: Nav,
) -> impl Widget<AppState> {
    Flex::row()
        .with_child(
            icon.map(|i| {
                i.scale((18.0, 18.0))
                    .padding_right(theme::grid(1.0))
                    .boxed()
            })
            .unwrap_or_else(|| Empty.boxed()),
        )
        .with_child(Label::new(title))
        .with_flex_spacer(1.0)
        .padding((theme::grid(2.0), theme::grid(1.0)))
        .expand_width()
        .link()
        .rounded(8.0)
        .env_scope({
            let link_nav = link_nav.clone();
            move |env, nav: &Nav| {
                env.set(
                    theme::LINK_COLD_COLOR,
                    if &link_nav == nav {
                        env.get(theme::MENU_BUTTON_BG_ACTIVE)
                    } else {
                        env.get(theme::MENU_BUTTON_BG_INACTIVE)
                    },
                );
                env.set(
                    theme::TEXT_COLOR,
                    if &link_nav == nav {
                        env.get(theme::MENU_BUTTON_FG_ACTIVE)
                    } else {
                        env.get(theme::MENU_BUTTON_FG_INACTIVE)
                    },
                );
            }
        })
        .on_left_click(move |ctx, _, _, _| {
            ctx.submit_command(cmd::NAVIGATE.with(link_nav.clone()));
        })
        .lens(AppState::nav)
}

fn volume_slider() -> impl Widget<AppState> {
    const SAVE_VOLUME: Selector = Selector::new("app.volume.save");

    Flex::row()
        .with_flex_child(
            Slider::new()
                .with_range(0.0, 1.0)
                .track_color(Some(theme::PLAYER_ACCENT.into()))
                .expand_width()
                .env_scope(|env, _| {
                    env.set(theme::BASIC_WIDGET_HEIGHT, 24.0);
                    let accent = env.get(theme::PLAYER_ACCENT);
                    env.set(theme::FOREGROUND_LIGHT, accent.clone());
                    env.set(theme::FOREGROUND_DARK, accent);
                    let track = env.get(theme::PLAYER_TRACK);
                    env.set(theme::BACKGROUND_LIGHT, track.clone());
                    env.set(theme::BACKGROUND_DARK, track.clone());
                    env.set(theme::BORDER_DARK, track);
                })
                .with_cursor(Cursor::Pointer),
            1.0,
        )
        .with_default_spacer()
        .with_child(
            Label::dynamic(|&volume: &f64, _| format!("{}%", (volume * 100.0).floor()))
                .with_font(theme::UI_FONT_MEDIUM)
                .align_right()
                .fix_width(theme::grid(5.0)),
        )
        .padding((theme::grid(0.75), 0.0))
        .on_debounce(Duration::from_millis(200), |ctx, _, _| {
            ctx.submit_command(SAVE_VOLUME.to(ctx.widget_id()));
        })
        .lens(AppState::playback.then(Playback::volume))
        .on_command(SAVE_VOLUME, |_, _, data| {
            if data.config.volume != data.playback.volume {
                data.save_playback();
            }
        })
        .on_scroll(
            |data| &data.config.slider_scroll_scale,
            |_, data, _, scaled_delta| {
                data.playback.volume = (data.playback.volume + scaled_delta).clamp(0.0, 1.0);
            },
        )
}

fn topbar_sort_widget() -> impl Widget<AppState> {
    let up_icon = icons::UP.scale((10.0, theme::grid(2.0)));
    let down_icon = icons::DOWN.scale((10.0, theme::grid(2.0)));

    let ascending_icon = up_icon
        .padding(theme::grid(1.0))
        .link()
        .rounded(theme::BUTTON_BORDER_RADIUS)
        .on_left_click(|ctx, _, _, _| {
            ctx.submit_command(cmd::TOGGLE_SORT_ORDER);
        })
        .context_menu(sorting_menu);

    let descending_icon = down_icon
        .padding(theme::grid(1.0))
        .link()
        .rounded(theme::BUTTON_BORDER_RADIUS)
        .on_left_click(|ctx, _, _, _| {
            ctx.submit_command(cmd::TOGGLE_SORT_ORDER);
        })
        .context_menu(sorting_menu);
    let enabled = Either::new(
        |data: &AppState, _| {
            // check if the current nav is PlaylistDetail
            data.config.sort_order == SortOrder::Ascending
        },
        ascending_icon,
        descending_icon,
    );

    //a "dynamic" widget that is always disabled.
    let disabled = Either::new(|_, _| true, Empty.boxed(), Empty.boxed());

    Either::new(
        |nav: &AppState, _| {
            // check if the current nav is PlaylistDetail
            matches!(nav.nav, Nav::PlaylistDetail(_))
        },
        enabled,
        disabled,
    )
    .padding(theme::grid(1.0)) //.lens(AppState::nav)
}

fn topbar_back_button_widget() -> impl Widget<AppState> {
    let icon = icons::BACK.scale((10.0, theme::grid(2.0)));
    let disabled = icon
        .clone()
        .with_color(theme::GREY_600)
        .padding(theme::grid(1.0));
    let enabled = icon
        .padding(theme::grid(1.0))
        .link()
        .rounded(theme::BUTTON_BORDER_RADIUS)
        .on_left_click(|ctx, _, _, _| {
            ctx.submit_command(cmd::NAVIGATE_BACK.with(1));
        })
        .context_menu(history_menu);
    Either::new(
        |history: &Vector<Nav>, _| history.is_empty(),
        disabled,
        enabled,
    )
    .padding(theme::grid(1.0))
    .lens(AppState::history)
}

fn history_menu(history: &Vector<Nav>) -> Menu<AppState> {
    let mut menu = Menu::empty();

    for (index, history) in history.iter().rev().take(10).enumerate() {
        let skip_back_in_history_n_times = index + 1;
        menu = menu.entry(
            MenuItem::new(history.full_title())
                .command(cmd::NAVIGATE_BACK.with(skip_back_in_history_n_times)),
        );
    }

    menu
}

fn sorting_menu(app_state: &AppState) -> Menu<AppState> {
    let mut menu = Menu::new("Сортировка");

    // Create menu items for sorting options
    let mut sort_by_title = MenuItem::new("Название").command(cmd::SORT_BY_TITLE);
    let mut sort_by_album = MenuItem::new("Альбом").command(cmd::SORT_BY_ALBUM);
    let mut sort_by_date_added = MenuItem::new("Дата добавления").command(cmd::SORT_BY_DATE_ADDED);
    let mut sort_by_duration = MenuItem::new("Длительность").command(cmd::SORT_BY_DURATION);
    let mut sort_by_artist = MenuItem::new("Исполнитель").command(cmd::SORT_BY_ARTIST);

    match app_state.config.sort_criteria {
        SortCriteria::Title => sort_by_title = sort_by_title.selected(true),
        SortCriteria::Album => sort_by_album = sort_by_album.selected(true),
        SortCriteria::DateAdded => sort_by_date_added = sort_by_date_added.selected(true),
        SortCriteria::Duration => sort_by_duration = sort_by_duration.selected(true),
        SortCriteria::Artist => sort_by_artist = sort_by_artist.selected(true),
    };

    // Add the items and checkboxes to the menu
    menu = menu.entry(sort_by_album);
    menu = menu.entry(sort_by_artist);
    menu = menu.entry(sort_by_date_added);
    menu = menu.entry(sort_by_duration);
    menu = menu.entry(sort_by_title);

    menu
}

fn topbar_title_widget() -> impl Widget<AppState> {
    Flex::row()
        .cross_axis_alignment(CrossAxisAlignment::Center)
        .with_flex_child(route_title_widget(), 1.0)
        .with_spacer(theme::grid(0.5))
        .with_child(route_icon_widget())
        .lens(AppState::nav)
}

fn route_icon_widget() -> impl Widget<Nav> {
    ViewSwitcher::new(
        |nav: &Nav, _| nav.clone(),
        |nav: &Nav, _, _| {
            let icon = |icon: &SvgIcon| icon.scale(theme::ICON_SIZE_MEDIUM);
            match &nav {
                Nav::Home | Nav::Lyrics | Nav::SavedTracks | Nav::SavedAlbums | Nav::Shows => {
                    Empty.boxed()
                }
                Nav::Preferences => icon(&icons::PREFERENCES).boxed(),
                Nav::SearchResults(_) | Nav::SongRadio(_) => icon(&icons::SEARCH).boxed(),
                Nav::AlbumDetail(_, _) => icon(&icons::ALBUM).boxed(),
                Nav::ArtistDetail(_) | Nav::ArtistTracks(_) => icon(&icons::ARTIST).boxed(),
                Nav::PlaylistDetail(_) => icon(&icons::PLAYLIST).boxed(),
                Nav::ShowDetail(_) => icon(&icons::PODCAST).boxed(),
            }
        },
    )
}

fn route_title_widget() -> impl Widget<Nav> {
    Label::dynamic(|nav: &Nav, _| nav.title())
        .with_line_break_mode(LineBreaking::Clip)
        .with_font(theme::UI_FONT_MEDIUM)
        .with_text_size(theme::TEXT_SIZE_LARGE)
}

fn compute_main_window_title(data: &AppState, _env: &Env) -> String {
    if let Some(now_playing) = &data.playback.now_playing {
        match &now_playing.item {
            Playable::Track(track) => {
                format!("SpotiShit · {} — {}", track.artist_name(), track.name)
            }
            Playable::Episode(episode) => format!("SpotiShit · {}", episode.name),
        }
    } else {
        "SpotiShit".to_owned()
    }
}
