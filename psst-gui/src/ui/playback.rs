use druid::{
    piet::{Text, TextLayout, TextLayoutBuilder},
    widget::{CrossAxisAlignment, Either, Flex, Label, LineBreaking, Spinner, ViewSwitcher},
    BoxConstraints, Cursor, Data, Env, Event, EventCtx, LayoutCtx, LensExt, LifeCycle,
    LifeCycleCtx, Menu, MenuItem, MouseButton, PaintCtx, Point, Rect, RenderContext, Size,
    UpdateCtx, Widget, WidgetExt, WidgetPod,
};

use crate::{
    cmd::{self, ADD_TO_QUEUE, SHOW_ARTWORK},
    controller::PlaybackController,
    data::{
        AppState, Episode, NowPlaying, Playable, PlayableMatcher, Playback, PlaybackOrigin,
        PlaybackState, PromiseState, QueueBehavior, ShowLink, Track, TrackId,
    },
    webapi::WebApi,
    widget::{
        icons::{self, SvgIcon},
        Border, Empty, Maybe, MyWidgetExt, RemoteImage,
    },
};

use super::{episode, library, theme, track, track_remove, utils};

pub fn panel_widget() -> impl Widget<AppState> {
    let item_info = Either::new(
        |playback: &Playback, _| playback.dj_speaking,
        Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Start)
            .with_child(Label::new("Spotify DJ").with_font(theme::UI_FONT_MEDIUM))
            .with_child(
                Label::new("Голос DJ")
                    .with_text_color(theme::PLACEHOLDER_COLOR)
                    .with_text_size(theme::TEXT_SIZE_SMALL),
            )
            .padding(theme::grid(2.0)),
        Either::new(
            |playback: &Playback, _| playback.now_playing.is_some(),
            Maybe::or_empty(playing_item_widget).lens(Playback::now_playing),
            Label::new("Выберите трек")
                .with_text_color(theme::PLACEHOLDER_COLOR)
                .padding(theme::grid(2.0)),
        ),
    );
    Flex::column()
        .with_child(SeekBar::new().lens(AppState::playback))
        .with_child(
            Flex::row()
                .must_fill_main_axis(true)
                .with_child(PlaybackTime { total: false })
                .with_flex_spacer(1.0)
                .with_child(PlaybackTime { total: true })
                .padding((SEEK_INSET, 0.0))
                .fix_height(16.0)
                .lens(AppState::playback),
        )
        .with_child(
            BarLayout::new(
                item_info.lens(AppState::playback),
                player_widget().lens(AppState::playback),
                Flex::column()
                    .with_child(Label::new("Громкость").with_text_size(theme::TEXT_SIZE_SMALL))
                    .with_spacer(4.0)
                    .with_child(super::volume_slider())
                    .fix_width(184.0)
                    .padding_right(theme::grid(1.0)),
            )
            .expand_width()
            .fix_height(80.0),
        )
        .background(Border::Top.with_color(theme::GREY_500))
        .background(theme::PLAYER_SURFACE)
        .controller(PlaybackController::new())
        .on_command(ADD_TO_QUEUE, |_, _, data| {
            data.info_alert("Трек добавлен в очередь.")
        })
        .on_command_async(
            cmd::RESTORE_LAST_TRACK,
            |track_id: TrackId| WebApi::global().get_track(&track_id.0.to_base62()),
            |_, _, _| {},
            |ctx, _, (_, result)| match result {
                Ok(track) => {
                    ctx.submit_command(cmd::PLAYBACK_RESTORED.with(Playable::Track(track)))
                }
                // Not worth an alert: the track may simply be gone.
                Err(err) => log::warn!("failed to restore the last track: {err}"),
            },
        )
        .with_id(cmd::WIDGET_PLAYBACK)
}

fn like_button() -> impl Widget<NowPlaying> {
    ViewSwitcher::new(
        |item: &NowPlaying, _| item.item.track().map(|_| item.library.saved_tracks.state()),
        |state, _, _| match state {
            None => Empty.boxed(),
            Some(PromiseState::Resolved) => saved_track_button().boxed(),
            Some(PromiseState::Deferred) => Spinner::new()
                .fix_size(16.0, 16.0)
                .center()
                .fix_size(34.0, 34.0)
                .boxed(),
            Some(PromiseState::Empty | PromiseState::Rejected) => icons::HEART
                .scale(theme::ICON_SIZE_SMALL)
                .center()
                .fix_size(34.0, 34.0)
                .on_left_click(|ctx, _, _, _| ctx.submit_command(library::LOAD_TRACKS))
                .boxed(),
        },
    )
}

fn saved_track_button() -> impl Widget<NowPlaying> {
    druid::widget::Painter::new(|ctx, item: &NowPlaying, env| {
        let Some(track) = item.item.track() else {
            return;
        };
        let saved = item.library.contains_track(track);
        let accent = env.get(theme::PLAYER_ACCENT);
        let center = ctx.size().to_rect().center();
        let hot = ctx.is_hot();
        if hot || saved {
            ctx.fill(
                druid::kurbo::Circle::new(center, 16.0),
                &accent.with_alpha(if hot { 0.23 } else { 0.12 }),
            );
        }
        let mut path = druid::kurbo::BezPath::new();
        path.move_to((17.0, 25.5));
        path.curve_to((14.0, 23.0), (7.5, 18.5), (7.5, 13.5));
        path.curve_to((7.5, 8.0), (14.0, 6.5), (17.0, 11.5));
        path.curve_to((20.0, 6.5), (26.5, 8.0), (26.5, 13.5));
        path.curve_to((26.5, 18.5), (20.0, 23.0), (17.0, 25.5));
        path.close_path();
        if saved {
            ctx.fill(&path, &accent);
        } else {
            let color = if ctx.is_hot() {
                accent
            } else {
                env.get(theme::FOREGROUND_LIGHT)
            };
            ctx.stroke(&path, &color, 1.8);
        }
    })
    .fix_size(34.0, 34.0)
    .on_left_click(|ctx, _, item: &mut NowPlaying, _| {
        let Some(track) = item.item.track() else {
            return;
        };
        if item.library.contains_track(track) {
            ctx.submit_command(
                track_remove::ASK.with(track_remove::TrackRemoval::Library(track.clone())),
            );
        } else {
            ctx.submit_command(library::SAVE_TRACK.with(track.clone()));
        }
    })
}

fn playing_item_widget() -> impl Widget<NowPlaying> {
    let cover_art = now_playing_cover(theme::grid(7.0), 4.0);

    let name = PlayableMatcher::new()
        .track(
            Label::raw()
                .with_line_break_mode(LineBreaking::Clip)
                .with_font(theme::UI_FONT_MEDIUM)
                .lens(Track::name.in_arc()),
        )
        .episode(
            Label::raw()
                .with_line_break_mode(LineBreaking::Clip)
                .with_font(theme::UI_FONT_MEDIUM)
                .lens(Episode::name.in_arc()),
        )
        .lens(NowPlaying::item)
        .link()
        .rounded(4.0)
        .on_left_click(|ctx, _, item: &mut NowPlaying, _| {
            ctx.submit_command(cmd::NAVIGATE.with(item.origin.to_nav()));
        });

    let detail = PlayableMatcher::new()
        .track(track::credits_links(
            true,
            false,
            Some(theme::TEXT_SIZE_SMALL),
            false,
        ))
        .episode(
            Label::raw()
                .with_line_break_mode(LineBreaking::Clip)
                .with_text_size(theme::TEXT_SIZE_SMALL)
                .lens(Episode::show.in_arc().then(ShowLink::name)),
        )
        .lens(NowPlaying::item);

    let open_origin =
        |ctx: &mut EventCtx, _: &druid::MouseEvent, origin: &mut PlaybackOrigin, _: &Env| {
            ctx.submit_command(cmd::NAVIGATE.with(origin.to_nav()));
        };
    let origin = ViewSwitcher::new(
        |origin: &PlaybackOrigin, _| origin.clone(),
        move |origin, _, _| {
            Flex::row()
                .cross_axis_alignment(CrossAxisAlignment::Center)
                .with_flex_child(
                    Label::dynamic(|origin: &PlaybackOrigin, _| origin.to_string())
                        .with_line_break_mode(LineBreaking::Clip)
                        .with_text_size(theme::TEXT_SIZE_SMALL)
                        .link()
                        .rounded(4.0)
                        .on_left_click(open_origin),
                    1.0,
                )
                .with_spacer(theme::grid(0.25))
                .with_child(
                    playback_origin_icon(origin)
                        .scale(theme::ICON_SIZE_SMALL)
                        .link()
                        .rounded(4.0)
                        .on_left_click(open_origin),
                )
                .boxed()
        },
    )
    .lens(NowPlaying::origin);

    Flex::row()
        .with_child(cover_art)
        .with_spacer(7.0)
        .with_child(like_button())
        .with_flex_child(
            Flex::row().with_spacer(7.0).with_flex_child(
                Flex::column()
                    .cross_axis_alignment(CrossAxisAlignment::Start)
                    .with_child(name)
                    .with_spacer(2.0)
                    .with_child(detail)
                    .with_spacer(2.0)
                    .with_child(origin)
                    .context_menu(|now_playing| match &now_playing.item {
                        Playable::Track(track) => {
                            track::track_menu(track, &now_playing.library, &now_playing.origin)
                        }
                        Playable::Episode(episode) => {
                            episode::episode_menu(episode, &now_playing.library)
                        }
                    }),
                1.0,
            ),
            1.0,
        )
        .padding(theme::grid(1.0))
}

pub(super) fn now_playing_cover(size: f64, radius: f64) -> impl Widget<NowPlaying> {
    RemoteImage::with_fallbacks(utils::placeholder_widget(), move |np: &NowPlaying, _| {
        np.cover_image_urls(size)
    })
    .load_early()
    .fix_size(size, size)
    .clip(Size::new(size, size).to_rounded_rect(radius))
    .on_left_click_when(
        |item| item.cover_destination().is_some(),
        |ctx, _, item, _| {
            if let Some(nav) = item.cover_destination() {
                ctx.submit_command(cmd::NAVIGATE.with(nav));
            }
        },
    )
    .context_menu(|_| Menu::empty().entry(MenuItem::new("Открыть обложку").command(SHOW_ARTWORK)))
}

fn playback_origin_icon(origin: &PlaybackOrigin) -> &'static SvgIcon {
    match origin {
        PlaybackOrigin::Home => &icons::HOME,
        PlaybackOrigin::Library => &icons::HEART,
        PlaybackOrigin::ArtistTracks(_) | PlaybackOrigin::ArtistTop(_) => &icons::ARTIST,
        PlaybackOrigin::Album { .. } => &icons::ALBUM,
        PlaybackOrigin::Playlist { .. } => &icons::PLAYLIST,
        PlaybackOrigin::Show { .. } => &icons::PODCAST,
        PlaybackOrigin::Search { .. } => &icons::SEARCH,
        PlaybackOrigin::SongRadio { .. } => &icons::SEARCH,
    }
}

fn player_widget() -> impl Widget<Playback> {
    Flex::row()
        .with_child(
            small_button_widget(&icons::SKIP_BACK).on_left_click(|ctx, _, _, _| {
                ctx.submit_command(cmd::PLAY_PREVIOUS);
            }),
        )
        .with_default_spacer()
        .with_child(player_play_pause_widget())
        .with_default_spacer()
        .with_child(
            small_button_widget(&icons::SKIP_FORWARD).on_left_click(|ctx, _, _, _| {
                ctx.submit_command(cmd::PLAY_NEXT);
            }),
        )
        .with_default_spacer()
        .with_child(queue_behavior_widget())
        .padding(theme::grid(2.0))
}

fn player_play_pause_widget() -> impl Widget<Playback> {
    ViewSwitcher::new(
        |playback: &Playback, _| playback.state,
        |state, _, _| match state {
            PlaybackState::Loading => Spinner::new()
                .with_color(theme::GREY_400)
                .fix_size(theme::grid(3.0), theme::grid(3.0))
                .padding(theme::grid(1.0))
                .link()
                .circle()
                .border(theme::GREY_600, 1.0)
                .on_left_click(|ctx, _, _, _| ctx.submit_command(cmd::PLAY_STOP))
                .boxed(),
            PlaybackState::Playing => icons::PAUSE
                .scale((theme::grid(3.0), theme::grid(3.0)))
                .with_color(theme::PLAYER_ON_ACCENT)
                .padding(theme::grid(1.0))
                .background(theme::PLAYER_ACCENT)
                .clip(druid::kurbo::Circle::new((20.0, 20.0), 20.0))
                .link()
                .circle()
                .border(theme::GREY_500, 1.0)
                .on_left_click(|ctx, _, _, _| ctx.submit_command(cmd::PLAY_PAUSE))
                .boxed(),
            PlaybackState::Paused => icons::PLAY
                .scale((theme::grid(3.0), theme::grid(3.0)))
                .with_color(theme::PLAYER_ON_ACCENT)
                .padding(theme::grid(1.0))
                .background(theme::PLAYER_ACCENT)
                .clip(druid::kurbo::Circle::new((20.0, 20.0), 20.0))
                .link()
                .circle()
                .border(theme::GREY_500, 1.0)
                .on_left_click(|ctx, _, _, _| ctx.submit_command(cmd::PLAY_RESUME))
                .boxed(),
            PlaybackState::Stopped => Empty.boxed(),
        },
    )
}

fn queue_behavior_widget() -> impl Widget<Playback> {
    ViewSwitcher::new(
        |playback: &Playback, _| playback.queue_behavior,
        |behavior, _, _| {
            faded_button_widget(queue_behavior_icon(behavior))
                .on_left_click(|ctx, _, playback: &mut Playback, _| {
                    ctx.submit_command(
                        cmd::PLAY_QUEUE_BEHAVIOR
                            .with(cycle_queue_behavior(&playback.queue_behavior)),
                    );
                })
                .boxed()
        },
    )
}

fn cycle_queue_behavior(qb: &QueueBehavior) -> QueueBehavior {
    match qb {
        QueueBehavior::Sequential => QueueBehavior::Random,
        QueueBehavior::Random => QueueBehavior::LoopTrack,
        QueueBehavior::LoopTrack => QueueBehavior::LoopAll,
        QueueBehavior::LoopAll => QueueBehavior::Sequential,
    }
}

fn queue_behavior_icon(qb: &QueueBehavior) -> &'static SvgIcon {
    match qb {
        QueueBehavior::Sequential => &icons::PLAY_SEQUENTIAL,
        QueueBehavior::Random => &icons::PLAY_SHUFFLE,
        QueueBehavior::LoopTrack => &icons::PLAY_LOOP_TRACK,
        QueueBehavior::LoopAll => &icons::PLAY_LOOP_ALL,
    }
}

fn small_button_widget<T: Data>(svg: &SvgIcon) -> impl Widget<T> {
    svg.scale((theme::grid(2.0), theme::grid(2.0)))
        .padding(theme::grid(1.0))
        .link()
        .rounded(theme::BUTTON_BORDER_RADIUS)
}

fn faded_button_widget<T: Data>(svg: &SvgIcon) -> impl Widget<T> {
    svg.scale((theme::grid(2.0), theme::grid(2.0)))
        .with_color(theme::PLACEHOLDER_COLOR)
        .padding(theme::grid(1.0))
        .link()
        .rounded(theme::BUTTON_BORDER_RADIUS)
}

struct PlaybackTime {
    total: bool,
}

impl PlaybackTime {
    fn seconds(&self, playback: &Playback) -> Option<u64> {
        let playing = playback
            .now_playing
            .as_ref()
            .filter(|_| !playback.dj_speaking)?;
        let time = if self.total {
            playback.duration()
        } else {
            playback.seek_preview.unwrap_or(playing.progress)
        };
        Some(time.as_secs())
    }
}

impl Widget<Playback> for PlaybackTime {
    fn event(&mut self, _: &mut EventCtx, _: &Event, _: &mut Playback, _: &Env) {}

    fn lifecycle(&mut self, _: &mut LifeCycleCtx, _: &LifeCycle, _: &Playback, _: &Env) {}

    fn update(&mut self, ctx: &mut UpdateCtx, old: &Playback, data: &Playback, _: &Env) {
        if self.seconds(old) != self.seconds(data) || ctx.env_changed() {
            ctx.request_paint();
        }
    }

    fn layout(&mut self, _: &mut LayoutCtx, bc: &BoxConstraints, _: &Playback, _: &Env) -> Size {
        bc.constrain(Size::new(72.0, 16.0))
    }

    fn paint(&mut self, ctx: &mut PaintCtx, data: &Playback, env: &Env) {
        let Some(seconds) = self.seconds(data) else {
            return;
        };
        let font = env.get(theme::UI_FONT_MONO);
        let Ok(text) = ctx
            .text()
            .new_text_layout(utils::as_minutes_and_seconds(
                std::time::Duration::from_secs(seconds),
            ))
            .font(font.family, env.get(theme::TEXT_SIZE_SMALL))
            .text_color(env.get(theme::PLACEHOLDER_COLOR))
            .build()
        else {
            return;
        };
        let size = ctx.size();
        let x = if self.total {
            size.width - text.size().width - 2.0
        } else {
            2.0
        };
        ctx.draw_text(
            &text,
            Point::new(x, (size.height - text.size().height) / 2.0),
        );
    }
}

struct BarLayout<T, I, P, V> {
    item: WidgetPod<T, I>,
    player: WidgetPod<T, P>,
    volume: WidgetPod<T, V>,
}

impl<T, I, P, V> BarLayout<T, I, P, V>
where
    T: Data,
    I: Widget<T>,
    P: Widget<T>,
    V: Widget<T>,
{
    fn new(item: I, player: P, volume: V) -> Self {
        Self {
            item: WidgetPod::new(item),
            player: WidgetPod::new(player),
            volume: WidgetPod::new(volume),
        }
    }
}

impl<T, I, P, V> Widget<T> for BarLayout<T, I, P, V>
where
    T: Data,
    I: Widget<T>,
    P: Widget<T>,
    V: Widget<T>,
{
    fn event(&mut self, ctx: &mut EventCtx, event: &Event, data: &mut T, env: &Env) {
        self.item.event(ctx, event, data, env);
        self.player.event(ctx, event, data, env);
        self.volume.event(ctx, event, data, env);
    }

    fn lifecycle(&mut self, ctx: &mut LifeCycleCtx, event: &LifeCycle, data: &T, env: &Env) {
        self.item.lifecycle(ctx, event, data, env);
        self.player.lifecycle(ctx, event, data, env);
        self.volume.lifecycle(ctx, event, data, env);
    }

    fn update(&mut self, ctx: &mut UpdateCtx, _old_data: &T, data: &T, env: &Env) {
        self.item.update(ctx, data, env);
        self.player.update(ctx, data, env);
        self.volume.update(ctx, data, env);
    }

    fn layout(&mut self, ctx: &mut LayoutCtx, bc: &BoxConstraints, data: &T, env: &Env) -> Size {
        let max = bc.max();

        let volume = self.volume.layout(ctx, &bc.loosen(), data, env);
        let volume_x = (max.width - volume.width).max(0.0);
        let player = self.player.layout(
            ctx,
            &BoxConstraints::new(Size::ZERO, Size::new(volume_x, max.height)),
            data,
            env,
        );
        let player_x = ((max.width - player.width) / 2.0)
            .min(volume_x - player.width)
            .max(0.0);
        let item = self.item.layout(
            ctx,
            &BoxConstraints::new(Size::ZERO, Size::new(player_x, max.height)),
            data,
            env,
        );
        let height = bc
            .constrain(Size::new(
                max.width,
                item.height.max(player.height).max(volume.height),
            ))
            .height;
        self.item
            .set_origin(ctx, Point::new(0.0, (height - item.height) / 2.0));
        self.player
            .set_origin(ctx, Point::new(player_x, (height - player.height) / 2.0));
        self.volume
            .set_origin(ctx, Point::new(volume_x, (height - volume.height) / 2.0));
        Size::new(max.width, height)
    }

    fn paint(&mut self, ctx: &mut PaintCtx, data: &T, env: &Env) {
        self.item.paint(ctx, data, env);
        self.player.paint(ctx, data, env);
        self.volume.paint(ctx, data, env);
    }
}

struct SeekBar {
    drag_track: Option<psst_core::item_id::ItemId>,
}

const SEEK_INSET: f64 = 14.0;

impl SeekBar {
    fn new() -> Self {
        Self { drag_track: None }
    }

    fn fraction(x: f64, width: f64) -> f64 {
        ((x - SEEK_INSET) / (width - 2.0 * SEEK_INSET).max(1.0)).clamp(0.0, 1.0)
    }

    fn marker(playback: &Playback, width: f64) -> Option<f64> {
        let playing = playback
            .now_playing
            .as_ref()
            .filter(|_| !playback.dj_speaking)?;
        let duration = playback.duration().as_secs_f64();
        let position = playback
            .seek_preview
            .unwrap_or(playing.progress)
            .as_secs_f64();
        (duration > 0.0).then(|| {
            let rail_width = (width - 2.0 * SEEK_INSET).max(0.0);
            SEEK_INSET + rail_width * (position / duration).clamp(0.0, 1.0)
        })
    }
}

impl Widget<Playback> for SeekBar {
    fn event(&mut self, ctx: &mut EventCtx, event: &Event, data: &mut Playback, _: &Env) {
        let current_track = data.now_playing.as_ref().map(|playing| playing.item.id());
        let duration = data.duration();
        let seekable = current_track.is_some()
            && !duration.is_zero()
            && data.state != PlaybackState::Loading
            && !data.dj_speaking;
        match event {
            Event::MouseDown(mouse) if seekable && mouse.button == MouseButton::Left => {
                self.drag_track = current_track;
                data.seek_preview =
                    Some(duration.mul_f64(Self::fraction(mouse.pos.x, ctx.size().width)));
                ctx.set_active(true);
                ctx.request_paint();
                ctx.set_handled();
            }
            Event::MouseMove(mouse) if seekable => {
                ctx.set_cursor(&Cursor::Pointer);
                if ctx.is_active() && self.drag_track == current_track {
                    data.seek_preview =
                        Some(duration.mul_f64(Self::fraction(mouse.pos.x, ctx.size().width)));
                    ctx.request_paint();
                }
            }
            Event::MouseUp(mouse) if ctx.is_active() && mouse.button == MouseButton::Left => {
                let dragged = self.drag_track.take();
                data.seek_preview = None;
                ctx.set_active(false);
                ctx.request_paint();
                if seekable && dragged == current_track {
                    ctx.submit_command(
                        cmd::PLAY_SEEK.with(Self::fraction(mouse.pos.x, ctx.size().width)),
                    );
                }
                ctx.set_handled();
            }
            _ => {}
        }
    }

    fn lifecycle(&mut self, ctx: &mut LifeCycleCtx, event: &LifeCycle, _: &Playback, _: &Env) {
        if matches!(event, LifeCycle::HotChanged(_)) {
            ctx.request_paint();
        }
    }

    fn update(&mut self, ctx: &mut UpdateCtx, old: &Playback, data: &Playback, _: &Env) {
        if ctx.env_changed() || old.seek_preview.is_some() != data.seek_preview.is_some() {
            ctx.request_paint();
            return;
        }
        let size = ctx.size();
        match (
            Self::marker(old, size.width),
            Self::marker(data, size.width),
        ) {
            (Some(old), Some(new)) if old != new => {
                // Include the end caps and the thumb at both positions.
                let center = size.height / 2.0;
                ctx.request_paint_rect(Rect::new(
                    old.min(new) - 8.0,
                    center - 8.0,
                    old.max(new) + 8.0,
                    center + 8.0,
                ));
            }
            (Some(_), None) | (None, Some(_)) => ctx.request_paint(),
            _ => {}
        }
    }

    fn layout(&mut self, _: &mut LayoutCtx, bc: &BoxConstraints, _: &Playback, _: &Env) -> Size {
        bc.constrain(Size::new(bc.max().width, 24.0))
    }

    fn paint(&mut self, ctx: &mut PaintCtx, data: &Playback, env: &Env) {
        let bounds = ctx.size();
        let width = (bounds.width - 2.0 * SEEK_INSET).max(0.0);
        let y = bounds.height / 2.0;
        let rail = Rect::from_origin_size((SEEK_INSET, y - 3.0), (width, 6.0));
        ctx.fill(rail.to_rounded_rect(3.0), &env.get(theme::GREY_500));
        if let Some(marker) = Self::marker(data, bounds.width) {
            let elapsed = Rect::new(rail.x0, rail.y0, marker, rail.y1);
            let fill = env.get(theme::PLAYER_ACCENT);
            ctx.fill(elapsed.to_rounded_rect(3.0), &fill);
            if ctx.is_hot() || data.seek_preview.is_some() {
                let thumb = druid::kurbo::Circle::new((marker, y), 6.0);
                ctx.fill(thumb, &fill);
            }
        }
    }
}
