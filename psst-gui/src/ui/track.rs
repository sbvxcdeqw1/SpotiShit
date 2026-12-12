use std::sync::Arc;

use druid::{
    text::{RichText, RichTextBuilder, TextLayout},
    widget::{Controller, CrossAxisAlignment, Either, Flex, Label, LineBreaking, ViewSwitcher},
    BoxConstraints, Cursor, Env, Event, EventCtx, Key, LayoutCtx, LensExt, LifeCycle, LifeCycleCtx,
    LocalizedString, Menu, MenuItem, MouseButton, PaintCtx, Point, RenderContext, Size,
    TextAlignment, UpdateCtx, Widget, WidgetExt,
};
use psst_core::{
    audio::normalize::NormalizationLevel, item_id::ItemIdType, player::item::PlaybackItem,
};

use crate::{
    cmd,
    data::{
        AppState, Library, Nav, Playable, PlaybackOrigin, PlaylistAddTrack, PlaylistRemoveTrack,
        QueueEntry, Track,
    },
    ui::playlist,
    widget::{icons, Empty, MyWidgetExt, RemoteImage},
};

use super::{
    library,
    playable::PlayRow,
    theme, track_remove,
    utils::{self, placeholder_widget},
};

#[derive(Copy, Clone)]
pub struct Display {
    pub number: bool,
    pub title: bool,
    pub artist: bool,
    pub album: bool,
    pub cover: bool,
    pub popularity: bool,
    pub play_count: bool,
}

impl Display {
    pub fn empty() -> Self {
        Display {
            number: false,
            title: false,
            artist: false,
            album: false,
            cover: false,
            popularity: false,
            play_count: false,
        }
    }
}

pub fn playable_widget(track: &Track, display: Display) -> impl Widget<PlayRow<Arc<Track>>> {
    let mut play_area = Flex::row()
        .must_fill_main_axis(true)
        .cross_axis_alignment(CrossAxisAlignment::Center);
    let mut major = Flex::row().cross_axis_alignment(CrossAxisAlignment::Center);
    let mut minor = Flex::row();

    if display.number {
        let track_number = Label::<Arc<Track>>::dynamic(|track, _| track.track_number.to_string())
            .with_text_size(theme::TEXT_SIZE_SMALL)
            .with_text_color(theme::PLACEHOLDER_COLOR)
            .with_text_alignment(TextAlignment::Center)
            .center()
            .fix_width(theme::grid(2.0))
            .lens(PlayRow::item);
        major.add_child(track_number);
        major.add_default_spacer();

        // Align the bottom line content.
        minor.add_spacer(theme::grid(2.0));
        minor.add_default_spacer();
    }

    if display.cover {
        let album_cover = rounded_cover_widget(theme::grid(4.0))
            .padding_right(theme::grid(1.0))
            .lens(PlayRow::item);
        play_area.add_child(Either::new(
            |row, _| row.ctx.show_track_cover,
            album_cover,
            Empty,
        ));
    }

    if display.title {
        let track_name = Label::raw()
            .with_font(theme::UI_FONT_MEDIUM)
            .with_line_break_mode(LineBreaking::Clip)
            .lens(PlayRow::item.then(Track::name.in_arc()))
            .padding_right(theme::grid(1.0));
        major.add_flex_child(track_name, 1.0);
    }

    let mut minor_row = Flex::row();
    if track.explicit && (display.artist || display.album) {
        let icon = icons::EXPLICIT.scale(theme::ICON_SIZE_TINY);
        minor_row.add_child(icon);
        minor_row.add_spacer(theme::grid(0.5));
    }
    let minor_label = credits_links(
        display.artist,
        display.album,
        Some(theme::TEXT_SIZE_SMALL),
        false,
    )
    .lens(PlayRow::item);

    minor_row.add_flex_child(minor_label, 1.0);
    minor.add_flex_child(minor_row, 1.0);

    if display.popularity {
        let track_popularity = Label::<Arc<Track>>::dynamic(|track, _| {
            track.popularity.map(popularity_stars).unwrap_or_default()
        })
        .with_text_size(theme::TEXT_SIZE_SMALL)
        .with_text_color(theme::PLACEHOLDER_COLOR)
        .lens(PlayRow::item);
        major.add_default_spacer();
        major.add_child(track_popularity);
    }

    let track_duration =
        Label::<Arc<Track>>::dynamic(|track, _| utils::as_minutes_and_seconds(track.duration))
            .with_font(theme::UI_FONT_MONO)
            .with_text_size(theme::TEXT_SIZE_SMALL)
            .with_text_color(theme::PLACEHOLDER_COLOR)
            .lens(PlayRow::item)
            .align_horizontal(druid::UnitPoint::RIGHT)
            .fix_width(52.0);

    let saved = ViewSwitcher::new(
        |row: &PlayRow<Arc<Track>>, _| row.ctx.library.saved_tracks.is_resolved(),
        |selector: &bool, _, _| match selector {
            true => ViewSwitcher::new(
                |row: &PlayRow<Arc<Track>>, _| row.ctx.library.contains_track(&row.item),
                |selector: &bool, _, _| {
                    match selector {
                        true => &icons::CIRCLE_CHECK,
                        false => &icons::CIRCLE_PLUS,
                    }
                    .scale(theme::ICON_SIZE_SMALL)
                    .boxed()
                },
            )
            .on_left_click(|ctx, _, row, _| {
                let track = &row.item;
                if row.ctx.library.contains_track(track) {
                    ctx.submit_command(
                        track_remove::ASK.with(track_remove::TrackRemoval::Library(track.clone())),
                    )
                } else {
                    ctx.submit_command(library::SAVE_TRACK.with(track.clone()))
                }
            })
            .boxed(),
            false => Box::new(Flex::column()),
        },
    );

    play_area.add_flex_child(
        Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Start)
            .with_child(major)
            .with_spacer(2.0)
            .with_child(minor),
        1.0,
    );
    if display.play_count {
        play_area.add_child(
            Label::<Arc<Track>>::dynamic(|track, _| {
                track
                    .play_count
                    .and_then(|count| i64::try_from(count).ok())
                    .map(|count| utils::format_number_with_commas(count).replace(',', " "))
                    .unwrap_or_default()
            })
            .with_text_size(theme::TEXT_SIZE_SMALL)
            .with_text_color(theme::PLACEHOLDER_COLOR)
            .lens(PlayRow::item)
            .align_horizontal(druid::UnitPoint::RIGHT)
            .fix_width(105.0),
        );
    }
    play_area.add_child(track_duration);

    Flex::row()
        .with_flex_child(
            play_area
                .expand_width()
                .controller(PlayTrackClick::default()),
            1.0,
        )
        .with_default_spacer()
        .with_child(saved.center().fix_width(20.0))
        .padding(theme::grid(1.0))
        .link()
        .active(|row: &PlayRow<Arc<Track>>, _env: &Env| {
            // Check if this track is the target of album detail navigation
            if let Nav::AlbumDetail(_, Some(target_id)) = &row.ctx.nav {
                return *target_id == row.item.id;
            }
            // Otherwise check if it's playing or is the current track
            row.is_playing || row.ctx.now_playing.as_ref().is_some_and(|playable| {
                matches!(playable, Playable::Track(track) if track.id == row.item.id)
            })
        })
        .rounded(8.0)
        .env_scope(|env, row: &PlayRow<Arc<Track>>| {
            // Grey out tracks that cannot be played.
            if row.ctx.is_unplayable_track(&row.item) {
                let disabled = env.get(theme::GREY_400);
                env.set(theme::TEXT_COLOR, disabled);
                env.set(theme::PLACEHOLDER_COLOR, disabled);
                env.set(theme::ICON_COLOR, disabled);
                env.set(theme::LINK_HOT_COLOR, env.get(theme::LINK_COLD_COLOR));
            }
        })
        .context_menu(track_row_menu)
}

#[derive(Default)]
struct PlayTrackClick {
    pressed: bool,
}

impl<W: Widget<PlayRow<Arc<Track>>>> Controller<PlayRow<Arc<Track>>, W> for PlayTrackClick {
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        row: &mut PlayRow<Arc<Track>>,
        env: &Env,
    ) {
        child.event(ctx, event, row, env);
        match event {
            Event::MouseMove(_) if ctx.is_hot() && !ctx.is_handled() => {
                ctx.set_cursor(&Cursor::Pointer);
            }
            Event::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                self.pressed = ctx.is_hot() && !ctx.is_handled();
                if self.pressed {
                    ctx.set_active(true);
                }
            }
            Event::MouseUp(mouse) if mouse.button == MouseButton::Left && self.pressed => {
                self.pressed = false;
                ctx.set_active(false);
                if ctx.is_hot() && !ctx.is_handled() {
                    ctx.submit_notification(cmd::PLAY.with(row.position));
                    ctx.set_handled();
                }
            }
            _ => {}
        }
    }
}

pub(super) fn credits_links(
    show_artists: bool,
    show_album: bool,
    size: Option<Key<f64>>,
    wrap: bool,
) -> impl Widget<Arc<Track>> {
    ViewSwitcher::new(
        |track: &Arc<Track>, _| track.clone(),
        move |track, _, _| {
            let mut text = RichTextBuilder::new();
            if show_artists {
                for (index, artist) in track.artists.iter().enumerate() {
                    if index > 0 {
                        text.push(", ");
                    }
                    let mut name = text.push(&artist.name);
                    if !artist.id.is_empty() {
                        name.link(cmd::NAVIGATE.with(Nav::ArtistDetail(artist.clone())));
                    }
                }
            }
            if show_album {
                if show_artists && !track.artists.is_empty() {
                    text.push(" • ");
                }
                let mut name = text.push(&track.album_name());
                if let Some(album) = track.album.as_ref().filter(|album| !album.id.is_empty()) {
                    name.link(cmd::NAVIGATE.with(Nav::AlbumDetail(album.clone(), None)));
                }
            }
            let mut layout = TextLayout::from_text(text.build());
            layout.set_text_color(theme::PLACEHOLDER_COLOR);
            if let Some(size) = size.clone() {
                layout.set_text_size(size);
            }
            CreditsLinks {
                layout,
                pressed: None,
                hovered: None,
                wrap,
            }
            .boxed()
        },
    )
}

struct CreditsLinks {
    layout: TextLayout<RichText>,
    pressed: Option<std::ops::Range<usize>>,
    hovered: Option<std::ops::Range<usize>>,
    wrap: bool,
}

impl Widget<Arc<Track>> for CreditsLinks {
    fn event(&mut self, ctx: &mut EventCtx, event: &Event, _: &mut Arc<Track>, _: &Env) {
        let link_at = |point: Point| self.layout.link_for_pos(point - druid::Vec2::new(2.0, 0.0));
        match event {
            Event::MouseMove(mouse) => {
                let hovered = link_at(mouse.pos).map(|link| link.range.clone());
                if hovered.is_some() {
                    ctx.set_cursor(&Cursor::Pointer);
                } else {
                    ctx.clear_cursor();
                }
                if self.hovered != hovered {
                    self.hovered = hovered;
                    ctx.request_paint();
                }
            }
            Event::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                if let Some(link) = link_at(mouse.pos) {
                    self.pressed = Some(link.range.clone());
                    ctx.set_active(true);
                    ctx.set_handled();
                }
            }
            Event::MouseUp(mouse) if mouse.button == MouseButton::Left && ctx.is_active() => {
                ctx.set_active(false);
                if let Some(link) = link_at(mouse.pos) {
                    if ctx.is_hot() && self.pressed.as_ref() == Some(&link.range) {
                        ctx.submit_command(link.command.clone());
                    }
                }
                self.pressed = None;
                ctx.set_handled();
            }
            _ => {}
        }
    }

    fn lifecycle(&mut self, ctx: &mut LifeCycleCtx, event: &LifeCycle, _: &Arc<Track>, _: &Env) {
        if matches!(event, LifeCycle::HotChanged(false)) && self.hovered.take().is_some() {
            ctx.request_paint();
        }
    }

    fn update(&mut self, ctx: &mut UpdateCtx, _: &Arc<Track>, _: &Arc<Track>, _: &Env) {
        if self.layout.needs_rebuild_after_update(ctx) {
            ctx.request_layout();
        }
    }

    fn layout(
        &mut self,
        ctx: &mut LayoutCtx,
        bc: &BoxConstraints,
        _: &Arc<Track>,
        env: &Env,
    ) -> Size {
        if self.wrap {
            self.layout.set_wrap_width((bc.max().width - 4.0).max(0.0));
        }
        self.layout.rebuild_if_needed(ctx.text(), env);
        let size = self.layout.size();
        bc.constrain(Size::new(size.width + 4.0, size.height))
    }

    fn paint(&mut self, ctx: &mut PaintCtx, _: &Arc<Track>, env: &Env) {
        let bounds = ctx.size().to_rect();
        ctx.with_save(|ctx| {
            ctx.clip(bounds);
            self.layout.draw(ctx, Point::new(2.0, 0.0));
            if let Some(range) = &self.hovered {
                for rect in self.layout.rects_for_range(range.clone()) {
                    let y = rect.y1 - 1.0;
                    let underline = druid::kurbo::Line::new((rect.x0 + 2.0, y), (rect.x1 + 2.0, y));
                    ctx.stroke(underline, &env.get(theme::PLACEHOLDER_COLOR), 1.0);
                }
            }
        });
    }
}

fn cover_widget(size: f64) -> impl Widget<Arc<Track>> {
    RemoteImage::new(placeholder_widget(), move |track: &Arc<Track>, _| {
        track
            .album
            .as_ref()
            .and_then(|al| al.image(size, size).map(|image| image.url.clone()))
    })
    .warm_nearby_rows()
    .fix_size(size, size)
}

fn rounded_cover_widget(size: f64) -> impl Widget<Arc<Track>> {
    cover_widget(size).clip(Size::new(size, size).to_rounded_rect(4.0))
}

fn popularity_stars(popularity: u32) -> String {
    const COUNT: usize = 5;

    let popularity_coef = popularity as f32 / 100.0;
    let popular = (COUNT as f32 * popularity_coef).round() as usize;
    let unpopular = COUNT - popular;

    let mut stars = String::with_capacity(COUNT);
    for _ in 0..popular {
        stars.push('★');
    }
    for _ in 0..unpopular {
        stars.push('☆');
    }
    stars
}

fn track_row_menu(row: &PlayRow<Arc<Track>>) -> Menu<AppState> {
    track_menu(&row.item, &row.ctx.library, &row.origin)
}

fn remove_from_playlist_item(
    track: &Track,
    library: &Library,
    origin: &PlaybackOrigin,
) -> Option<MenuItem<AppState>> {
    let PlaybackOrigin::Playlist(link) = origin else {
        return None;
    };
    if !library
        .writable_playlists()
        .iter()
        .any(|playlist| playlist.id == link.id)
    {
        return None;
    }

    Some(
        MenuItem::new(
            LocalizedString::new("menu-item-remove-from-playlist")
                .with_placeholder("Удалить из этого плейлиста"),
        )
        .command(
            track_remove::ASK.with(track_remove::TrackRemoval::Playlist {
                name: track.name.clone(),
                request: PlaylistRemoveTrack {
                    link: link.clone(),
                    track_uri: track.id.0.to_uri()?.into(),
                },
            }),
        ),
    )
}

fn playlist_track_menu(
    track: &Track,
    library: &Library,
    origin: &PlaybackOrigin,
) -> Menu<AppState> {
    let mut menu = Menu::new(
        LocalizedString::new("menu-item-add-to-playlist").with_placeholder("Добавить в плейлист"),
    );
    if let Some(remove) = remove_from_playlist_item(track, library, origin) {
        menu = menu.entry(remove).separator();
    }

    let writable = library.writable_playlists();
    if writable.is_empty() {
        return menu
            .entry(MenuItem::new("Нет доступных для редактирования плейлистов").enabled(false));
    }
    for playlist in writable {
        menu = menu.entry(
            MenuItem::new(format!("Добавить в «{}»", playlist.name)).command(
                playlist::ADD_TRACK.with(PlaylistAddTrack {
                    link: playlist.link(),
                    track_id: track.id,
                }),
            ),
        );
    }
    menu
}

pub fn track_menu(
    track: &Arc<Track>,
    library: &Library,
    origin: &PlaybackOrigin,
) -> Menu<AppState> {
    let mut menu = Menu::empty();

    for artist_link in &track.artists {
        let more_than_one_artist = track.artists.len() > 1;
        let title = if more_than_one_artist {
            LocalizedString::new("menu-item-show-artist-name")
                .with_placeholder(format!("Go to Artist \"{}\"", artist_link.name))
        } else {
            LocalizedString::new("menu-item-show-artist").with_placeholder("Перейти к исполнителю")
        };
        menu = menu.entry(
            MenuItem::new(title)
                .command(cmd::NAVIGATE.with(Nav::ArtistDetail(artist_link.to_owned()))),
        );
    }

    if let Some(album_link) = track.album.as_ref() {
        menu = menu.entry(
            MenuItem::new(
                LocalizedString::new("menu-item-show-album").with_placeholder("Перейти к альбому"),
            )
            .command(cmd::NAVIGATE.with(Nav::AlbumDetail(album_link.to_owned(), None))),
        );
    }

    menu = menu.entry(
        MenuItem::new(
            LocalizedString::new("menu-item-song-radio").with_placeholder("Открыть радио по треку"),
        )
        .command(cmd::NAVIGATE.with(Nav::SongRadio(track.id))),
    );

    menu = menu.entry(
        MenuItem::new(
            LocalizedString::new("menu-item-show-credits").with_placeholder("Участники записи"),
        )
        .command(cmd::SHOW_CREDITS_WINDOW.with(track.clone())),
    );

    menu = menu.separator();

    menu = menu.entry(
        MenuItem::new(
            LocalizedString::new("menu-item-copy-link")
                .with_placeholder("Скопировать ссылку на трек"),
        )
        .command(cmd::COPY.with(track.url())),
    );
    if track.id.0.id_type == ItemIdType::Track {
        menu = menu.entry(
            MenuItem::new("Открыть трек в Spotify").command(cmd::GO_TO_URL.with(track.url())),
        );
    }

    if library.contains_track(track) {
        menu = menu.entry(
            MenuItem::new(
                LocalizedString::new("menu-item-remove-from-library")
                    .with_placeholder("Удалить трек из медиатеки"),
            )
            .command(track_remove::ASK.with(track_remove::TrackRemoval::Library(track.clone()))),
        );
    } else {
        menu = menu.entry(
            MenuItem::new(
                LocalizedString::new("menu-item-save-to-library")
                    .with_placeholder("Сохранить трек в медиатеку"),
            )
            .command(library::SAVE_TRACK.with(track.clone())),
        );
    }

    menu = menu.entry(
        MenuItem::new(
            LocalizedString::new("menu-item-add-to-queue")
                .with_placeholder("Добавить трек в очередь"),
        )
        // PlayerCommand
        .command(cmd::ADD_TO_QUEUE.with((
            QueueEntry {
                item: crate::ui::Playable::Track(track.clone()),
                origin: origin.clone(),
            },
            PlaybackItem {
                item_id: track.id.0,
                norm_level: NormalizationLevel::Track,
            },
        ))),
    );

    if track.id.0.id_type == ItemIdType::Track {
        menu = menu.entry(playlist_track_menu(track, library, origin));
    }

    menu
}
