use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
};

use druid::{
    im::Vector,
    kurbo::Circle,
    widget::{
        Button, Controller, CrossAxisAlignment, Either, Flex, Label, LineBreaking, List, Scroll,
    },
    Env, Event, EventCtx, Lens, LensExt, LocalizedString, Menu, MenuItem, Selector, Size, Target,
    UnitPoint, Widget, WidgetExt,
};

use crate::{
    cmd,
    data::{
        Album, AppState, Artist, ArtistAlbums, ArtistDetail, ArtistInfo, ArtistLink,
        ArtistOverview, ArtistTracks, Cached, Ctx, Nav, Track, WithCtx,
    },
    error::Error,
    webapi::WebApi,
    widget::{Async, Empty, MyWidgetExt, RemoteImage},
};

use super::{
    album, playable, theme, track,
    utils::{self},
};

pub const LOAD_DETAIL: Selector<ArtistLink> = Selector::new("app.artist.load-detail");
pub const LOAD_ALL_TRACKS: Selector<(ArtistLink, Option<ArtistAlbums>)> =
    Selector::new("app.artist.load-all-tracks");

pub fn detail_widget() -> impl Widget<AppState> {
    Flex::column()
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .with_child(async_artist_info())
        .with_child(
            Flex::row()
                .with_flex_child(theme::section_title("Популярные треки").align_left(), 1.0)
                .with_child(
                    Button::new("Все треки").on_click(|ctx, data: &mut AppState, _| {
                        if let Nav::ArtistDetail(artist) = &data.nav {
                            ctx.submit_command(
                                cmd::NAVIGATE.with(Nav::ArtistTracks(artist.clone())),
                            );
                        }
                    }),
                )
                .expand_width()
                .padding((0.0, 18.0, 0.0, 8.0)),
        )
        .with_child(overview_section(popular_tracks_widget))
        .with_child(async_albums_widget())
        .with_child(overview_section(|| {
            biography_widget().lens(Ctx::map(Cached::data.then(ArtistOverview::info)))
        }))
        .with_child(overview_section(|| {
            related_widget().lens(Ctx::data().then(Cached::data.then(ArtistOverview::related)))
        }))
        .padding((8.0, 10.0, 8.0, 24.0))
}

pub fn all_tracks_widget() -> impl Widget<AppState> {
    Either::new(
        |data: &AppState, _| {
            matches!(&data.nav, Nav::ArtistTracks(artist)
                if data.artist_detail.tracks.is_deferred(artist)
                    && data.artist_detail.overview.contains(artist))
                && data
                    .artist_detail
                    .overview
                    .resolved()
                    .is_some_and(|overview| !overview.data.top_tracks.is_empty())
        },
        Flex::column()
            .with_child(theme::section_title("Популярные треки").align_left())
            .with_child(overview_section(popular_tracks_widget))
            .with_child(loading_tracks_label()),
        Async::new(loading_tracks_label, loaded_all_tracks, utils::error_widget).lens(
            Ctx::make(
                AppState::common_ctx,
                AppState::artist_detail.then(ArtistDetail::tracks),
            )
            .then(Ctx::in_promise()),
        ),
    )
}

pub fn attach_tracks_loader(widget: impl Widget<AppState> + 'static) -> impl Widget<AppState> {
    widget.controller(ArtistTracksLoader::default())
}

type ArtistTracksResponse = (Arc<AtomicBool>, ArtistLink, Result<ArtistTracks, Error>);
const ARTIST_TRACKS_RESPONSE: Selector<ArtistTracksResponse> =
    Selector::new("app.artist.tracks-response");

#[derive(Default)]
struct ArtistTracksLoader {
    request: Option<Arc<AtomicBool>>,
}

impl<W: Widget<AppState>> Controller<AppState, W> for ArtistTracksLoader {
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut AppState,
        env: &Env,
    ) {
        if let Event::Command(command) = event {
            if let Some((artist, albums)) = command.get(LOAD_ALL_TRACKS) {
                let request = Arc::new(AtomicBool::new(false));
                if let Some(previous) = self.request.replace(request.clone()) {
                    previous.store(true, Ordering::Relaxed);
                }
                data.artist_detail.tracks.defer(artist.clone());
                let sink = ctx.get_external_handle();
                let target = Target::Widget(ctx.widget_id());
                let (artist, albums) = (artist.clone(), albums.clone());
                thread::spawn(move || {
                    let send = |result| {
                        let _ = sink.submit_command(
                            ARTIST_TRACKS_RESPONSE,
                            (request.clone(), artist.clone(), result),
                            target,
                        );
                    };
                    let result = WebApi::global().get_artist_tracks(
                        artist.clone(),
                        albums,
                        &request,
                        |partial| send(Ok(partial)),
                    );
                    if !request.load(Ordering::Relaxed) {
                        send(result);
                    }
                });
                ctx.set_handled();
                return;
            }
            if let Some((request, artist, result)) = command.get(ARTIST_TRACKS_RESPONSE) {
                if self
                    .request
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, request))
                {
                    if !matches!(result, Ok(tracks) if tracks.loading) {
                        self.request = None;
                    }
                    data.artist_detail
                        .tracks
                        .resolve_or_reject(artist.clone(), result.clone());
                }
                ctx.set_handled();
                return;
            }
        }
        child.event(ctx, event, data, env);
    }
}

fn loading_tracks_label<T: druid::Data>() -> impl Widget<T> {
    Label::new("Загружаем треки…")
        .with_text_color(theme::PLACEHOLDER_COLOR)
        .padding(12.0)
}

fn loaded_all_tracks() -> impl Widget<WithCtx<ArtistTracks>> {
    Flex::column()
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .with_child(Either::new(
            |tracks: &WithCtx<ArtistTracks>, _| {
                !tracks.data.loading && tracks.data.failed_releases > 0
            },
            Flex::row()
                .with_flex_child(
                    Label::dynamic(|tracks: &WithCtx<ArtistTracks>, _| {
                        format!(
                            "Не удалось загрузить релизы ({})",
                            tracks.data.failed_releases
                        )
                    })
                    .with_line_break_mode(LineBreaking::WordWrap),
                    1.0,
                )
                .with_child(Button::new("Повторить").on_click(
                    |ctx, tracks: &mut WithCtx<ArtistTracks>, _| {
                        ctx.submit_command(
                            LOAD_ALL_TRACKS.with((tracks.data.artist.clone(), None)),
                        );
                    },
                ))
                .padding(8.0),
            Empty,
        ))
        .with_child(Either::new(
            |tracks: &WithCtx<ArtistTracks>, _| tracks.data.tracks.is_empty(),
            Label::new("Треки не найдены").padding(12.0),
            playable::list_widget(playable::Display {
                track: track::Display {
                    title: true,
                    artist: true,
                    album: true,
                    cover: true,
                    ..track::Display::empty()
                },
            }),
        ))
        .with_child(Either::new(
            |tracks: &WithCtx<ArtistTracks>, _| tracks.data.loading,
            loading_tracks_label(),
            Empty,
        ))
}

fn async_albums_widget() -> impl Widget<AppState> {
    Async::new(utils::spinner_widget, albums_widget, utils::error_widget)
        .lens(
            Ctx::make(
                AppState::common_ctx,
                AppState::artist_detail.then(ArtistDetail::albums),
            )
            .then(Ctx::in_promise()),
        )
        .on_command_async(
            LOAD_DETAIL,
            |d| WebApi::global().get_artist_albums(&d.id),
            |_, data, d| data.artist_detail.albums.defer(d),
            |_, data, r| data.artist_detail.albums.update(r),
        )
}

/// Owns the single artist overview request for the whole page.
fn async_artist_info() -> impl Widget<AppState> {
    Async::new(
        utils::spinner_widget,
        || artist_info_widget().lens(Ctx::map(Cached::data.then(ArtistOverview::info))),
        || Empty,
    )
    .lens(
        Ctx::make(
            AppState::common_ctx,
            AppState::artist_detail.then(ArtistDetail::overview),
        )
        .then(Ctx::in_promise()),
    )
    .on_command_async(
        LOAD_DETAIL,
        |d| WebApi::global().get_artist_overview(&d.id),
        |_, data, d| data.artist_detail.overview.defer(d),
        |_, data, r| data.artist_detail.overview.update(r),
    )
}

fn overview_section<W: Widget<WithCtx<Cached<ArtistOverview>>> + 'static>(
    section: impl Fn() -> W + 'static,
) -> impl Widget<AppState> {
    Async::new(|| Empty, section, || Empty).lens(
        Ctx::make(
            AppState::common_ctx,
            AppState::artist_detail.then(ArtistDetail::overview),
        )
        .then(Ctx::in_promise()),
    )
}

pub fn artist_widget(horizontal: bool) -> impl Widget<Artist> {
    let (mut artist, artist_image) = if horizontal {
        (Flex::column(), cover_widget(theme::grid(16.0)))
    } else {
        (Flex::row(), cover_widget(theme::grid(6.0)))
    };

    artist = if horizontal {
        artist
            .with_child(artist_image)
            .with_default_spacer()
            .with_child(
                Label::raw()
                    .with_font(theme::UI_FONT_MEDIUM)
                    .align_horizontal(UnitPoint::LEFT)
                    .align_vertical(UnitPoint::TOP)
                    .fix_size(theme::grid(16.0), theme::grid(10.0))
                    .lens(Artist::name),
            )
    } else {
        artist
            .with_child(artist_image)
            .with_default_spacer()
            .with_flex_child(
                Label::raw()
                    .with_font(theme::UI_FONT_MEDIUM)
                    .lens(Artist::name),
                1.0,
            )
    };

    artist
        .padding(theme::grid(1.0))
        .link()
        .rounded(theme::BUTTON_BORDER_RADIUS)
        .on_left_click(|ctx, _, artist, _| {
            ctx.submit_command(cmd::NAVIGATE.with(Nav::ArtistDetail(artist.link())));
        })
        .context_menu(|artist| artist_menu(&artist.link()))
}

pub fn link_widget() -> impl Widget<ArtistLink> {
    Label::raw()
        .with_line_break_mode(LineBreaking::WordWrap)
        .with_font(theme::UI_FONT_MEDIUM)
        .link()
        .lens(ArtistLink::name)
        .on_left_click(|ctx, _, link, _| {
            ctx.submit_command(cmd::NAVIGATE.with(Nav::ArtistDetail(link.to_owned())));
        })
        .context_menu(artist_menu)
}

pub fn cover_widget(size: f64) -> impl Widget<Artist> {
    let radius = size / 2.0;
    RemoteImage::new(utils::placeholder_widget(), move |artist: &Artist, _| {
        artist.image(size, size).map(|image| image.url.clone())
    })
    .fix_size(size, size)
    .clip(Circle::new((radius, radius), radius))
}

fn artist_info_widget() -> impl Widget<WithCtx<ArtistInfo>> {
    let size = 152.0;

    let artist_image = RemoteImage::new(utils::placeholder_widget(), |artist: &ArtistInfo, _| {
        (!artist.main_image.is_empty()).then(|| artist.main_image.clone())
    })
    .fix_size(size, size)
    .clip(Size::new(size, size).to_rounded_rect(12.0))
    .lens(Ctx::data());

    let title = theme::page_title(|artist: &WithCtx<ArtistInfo>, _env: &_| artist.ctx.nav.title());
    let listener_count = Label::dynamic(|artist: &WithCtx<ArtistInfo>, _| {
        format!(
            "{} monthly listeners",
            utils::format_number_with_commas(artist.data.stats.monthly_listeners)
        )
    })
    .with_text_size(15.0)
    .with_line_break_mode(LineBreaking::WordWrap);
    let metrics = Label::dynamic(|artist: &WithCtx<ArtistInfo>, _| {
        let stats = &artist.data.stats;
        let mut parts = Vec::new();
        if stats.followers > 0 {
            parts.push(format!(
                "{} followers",
                utils::format_number_with_commas(stats.followers)
            ));
        }
        if stats.world_rank > 0 {
            parts.push(format!("#{} worldwide", stats.world_rank));
        }
        parts.join("  ·  ")
    })
    .with_text_color(theme::PLACEHOLDER_COLOR)
    .with_line_break_mode(LineBreaking::WordWrap);

    theme::panel(
        Flex::row()
            .with_child(artist_image)
            .with_spacer(22.0)
            .with_flex_child(
                Flex::column()
                    .cross_axis_alignment(CrossAxisAlignment::Start)
                    .with_child(title)
                    .with_spacer(7.0)
                    .with_child(Either::new(
                        |artist: &WithCtx<ArtistInfo>, _| artist.data.stats.monthly_listeners > 0,
                        listener_count,
                        Empty,
                    ))
                    .with_spacer(5.0)
                    .with_child(metrics),
                1.0,
            ),
        theme::HERO_SURFACE,
    )
    .context_menu(|artist| artist_info_menu(&artist.data))
}

fn albums_widget() -> impl Widget<WithCtx<ArtistAlbums>> {
    Flex::column()
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .with_child(album_shelf("Дискография", ArtistAlbums::albums))
        .with_child(album_shelf("Синглы", ArtistAlbums::singles))
        .with_child(album_shelf("Сборники", ArtistAlbums::compilations))
        .with_child(album_shelf("Участие в релизах", ArtistAlbums::appears_on))
}

fn album_shelf(
    title: &'static str,
    lens: impl Lens<ArtistAlbums, Vector<Arc<Album>>> + 'static,
) -> impl Widget<WithCtx<ArtistAlbums>> {
    Either::new(
        |albums: &WithCtx<Vector<Arc<Album>>>, _| albums.data.is_empty(),
        Empty,
        Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Start)
            .with_child(theme::section_title(title).padding((0.0, 22.0, 0.0, 10.0)))
            .with_child(
                Scroll::new(
                    List::new(|| album::album_widget(true))
                        .horizontal()
                        .with_spacing(8.0),
                )
                .horizontal(),
            ),
    )
    .lens(Ctx::map(lens))
}

fn popular_tracks_widget() -> impl Widget<WithCtx<Cached<ArtistOverview>>> {
    Either::new(
        |tracks: &WithCtx<Vector<Arc<Track>>>, _| tracks.data.is_empty(),
        Empty,
        playable::list_widget(playable::Display {
            track: track::Display {
                title: true,
                artist: true,
                cover: true,
                play_count: true,
                ..track::Display::empty()
            },
        }),
    )
    .lens(Ctx::map(Cached::data.then(ArtistOverview::top_tracks)))
}

fn biography_widget() -> impl Widget<WithCtx<ArtistInfo>> {
    Either::new(
        |artist: &WithCtx<ArtistInfo>, _| artist.data.bio.trim().is_empty(),
        Empty,
        Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Start)
            .with_child(theme::section_title("Об исполнителе").padding((0.0, 22.0, 0.0, 10.0)))
            .with_child(theme::panel(
                Label::new(|artist: &WithCtx<ArtistInfo>, _env: &_| artist.data.bio.clone())
                    .with_line_break_mode(LineBreaking::WordWrap)
                    .align_left(),
                theme::GREY_600,
            )),
    )
}

fn related_widget() -> impl Widget<Vector<Artist>> {
    Either::new(
        |artists: &Vector<Artist>, _| artists.is_empty(),
        Empty,
        Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Start)
            .with_child(theme::section_title("Похожие исполнители").padding((0.0, 22.0, 0.0, 10.0)))
            .with_child(
                Scroll::new(
                    List::new(|| artist_widget(true))
                        .horizontal()
                        .with_spacing(8.0),
                )
                .horizontal(),
            ),
    )
}

fn artist_info_menu(artist: &ArtistInfo) -> Menu<AppState> {
    let mut menu = Menu::empty();

    for artist_link in &artist.artist_links {
        let platform = if artist_link.contains("wikipedia.org") {
            "Wikipedia"
        } else {
            artist_link
                .strip_prefix("https://")
                .unwrap_or(artist_link)
                .split('.')
                .next()
                .unwrap_or("Unknown")
        };

        let title = LocalizedString::new("menu-item-go-to-social").with_placeholder(format!(
            "Go to their {}",
            platform
                .chars()
                .next()
                .unwrap()
                .to_uppercase()
                .collect::<String>()
                + &platform[1..]
        ));

        menu =
            menu.entry(MenuItem::new(title).command(cmd::GO_TO_URL.with(artist_link.to_owned())));
    }

    menu
}

fn artist_menu(artist: &ArtistLink) -> Menu<AppState> {
    let mut menu = Menu::empty();

    menu = menu.entry(
        MenuItem::new(
            LocalizedString::new("menu-item-copy-link")
                .with_placeholder("Скопировать ссылку на исполнителя"),
        )
        .command(cmd::COPY.with(artist.url())),
    );

    menu
}
