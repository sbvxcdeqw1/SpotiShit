use std::{
    cell::Cell,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use druid::{
    lens::Map,
    widget::prelude::*,
    widget::{
        Axis, Button, Checkbox, Controller, CrossAxisAlignment, Either, Flex, Label, LineBreaking,
        List, Scroll, ViewSwitcher,
    },
    Data, Env, Event, EventCtx, LensExt, LifeCycle, LifeCycleCtx, Point, Selector, TimerToken,
    UpdateCtx, Widget, WidgetExt, WidgetPod,
};
use psst_core::item_id::ItemIdType;

use crate::{
    cmd,
    data::{AppState, Ctx, LyricLine, Nav, NowPlaying, Playback, Promise, Track, TrackId},
    webapi::WebApi,
    widget::{Async, Border, Maybe, MyWidgetExt},
};

use super::{playback, theme, track, utils};

pub const SHOW_LYRICS: Selector<Arc<Track>> = Selector::new("app.show-lyrics");
pub const LOAD_CANVAS: Selector<TrackId> = Selector::new("app.load-canvas");
const FOLLOW_LINE: Selector = Selector::new("lyrics.follow-line");
const CENTER_LINE: Selector<f64> = Selector::new("lyrics.center-line");
const MANUAL_SCROLL_PAUSE: Duration = Duration::from_secs(5);

#[derive(Clone, Data)]
struct LyricCursor {
    line: Option<usize>,
    follow: bool,
}

type LyricRows = Ctx<LyricCursor, Arc<Vec<LyricLine>>>;
type LyricRow = Ctx<LyricCursor, LyricLine>;

pub fn load_lyrics(track: Arc<Track>) -> Result<Arc<Vec<LyricLine>>, crate::error::Error> {
    let spotify = WebApi::global().get_lyrics(track.id.0.to_base62());
    let mut lines: Vec<_> = match &spotify {
        Ok(lines) => lines
            .iter()
            .filter(|line| !line.words.trim().is_empty())
            .enumerate()
            .map(|(index, line)| LyricLine {
                index,
                offset_ms: line.start_time_ms.parse().ok(),
                words: Arc::from(line.words.as_str()),
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    if lines.is_empty() {
        match WebApi::global().search_fallback_lyrics(&track)? {
            Some((text, synced)) => {
                for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
                    if synced {
                        if let Some((offset, words)) = parse_lrc_line(line) {
                            lines.push(LyricLine {
                                index: lines.len(),
                                offset_ms: Some(offset),
                                words: words.into(),
                            });
                        }
                    } else {
                        lines.push(LyricLine {
                            index: lines.len(),
                            offset_ms: None,
                            words: line.into(),
                        });
                    }
                }
            }
            None => {
                if let Err(error) = spotify {
                    if !matches!(error, crate::error::Error::WebApiStatus(404)) {
                        return Err(error);
                    }
                }
            }
        }
    }
    let timed = lines.iter().all(|line| line.offset_ms.is_some())
        && lines.iter().any(|line| line.offset_ms > Some(0))
        && lines
            .windows(2)
            .all(|pair| pair[0].offset_ms <= pair[1].offset_ms);
    if !timed {
        for line in &mut lines {
            line.offset_ms = None;
        }
    }
    Ok(Arc::new(lines))
}

fn parse_lrc_line(line: &str) -> Option<(u64, &str)> {
    let (timestamp, words) = line.strip_prefix('[')?.split_once(']')?;
    let (minutes, seconds) = timestamp.split_once(':')?;
    let minutes = minutes.parse::<u64>().ok()?;
    let seconds = seconds.parse::<f64>().ok()?;
    let words = words.trim();
    if !(0.0..60.0).contains(&seconds) || words.is_empty() {
        return None;
    }
    Some((
        minutes
            .checked_mul(60_000)?
            .checked_add((seconds * 1000.0).round() as u64)?,
        words,
    ))
}

pub fn playing_track(data: &AppState) -> Option<&Arc<Track>> {
    let track = data.playback.now_playing.as_ref()?.item.track()?;
    (track.id.0.id_type == ItemIdType::Track).then_some(track)
}

fn current_track(data: &AppState) -> Option<TrackId> {
    playing_track(data).map(|track| track.id)
}

pub fn visible_track(data: &AppState) -> Option<TrackId> {
    if sidebar_open(data) || matches!(data.nav, Nav::Lyrics) {
        current_track(data)
    } else {
        None
    }
}

pub(super) fn sidebar_open(data: &AppState) -> bool {
    if !data.show_now_playing || matches!(data.nav, Nav::Lyrics) {
        return false;
    }
    if matches!(data.nav, Nav::Preferences) {
        #[cfg(windows)]
        return data.preferences.active == crate::data::PreferencesTab::Resources;
        #[cfg(not(windows))]
        return false;
    }
    true
}

pub(super) struct SidebarWidth<W> {
    inner: WidgetPod<AppState, W>,
    preferred_width: Option<f64>,
    drag: Option<(f64, f64)>,
}

const SIDEBAR_HANDLE_WIDTH: f64 = 8.0;

impl<W: Widget<AppState>> SidebarWidth<W> {
    pub fn new(inner: W) -> Self {
        Self {
            inner: WidgetPod::new(inner),
            preferred_width: None,
            drag: None,
        }
    }
}

impl<W: Widget<AppState>> Widget<AppState> for SidebarWidth<W> {
    fn event(&mut self, ctx: &mut EventCtx, event: &Event, data: &mut AppState, env: &Env) {
        if sidebar_open(data) {
            let over_handle = |x| (0.0..SIDEBAR_HANDLE_WIDTH).contains(&x);
            match event {
                Event::MouseDown(mouse) if mouse.button.is_left() && over_handle(mouse.pos.x) => {
                    self.drag = Some((mouse.window_pos.x, ctx.size().width));
                    ctx.set_active(true);
                    ctx.set_cursor(&druid_shell::Cursor::ResizeLeftRight);
                    ctx.set_handled();
                }
                Event::MouseMove(mouse) => {
                    if let Some((start_x, start_width)) = self.drag {
                        self.preferred_width = Some(start_width + start_x - mouse.window_pos.x);
                        ctx.request_layout();
                        ctx.set_cursor(&druid_shell::Cursor::ResizeLeftRight);
                        ctx.set_handled();
                    } else if ctx.is_hot() && over_handle(mouse.pos.x) {
                        ctx.set_cursor(&druid_shell::Cursor::ResizeLeftRight);
                    } else {
                        ctx.clear_cursor();
                    }
                }
                Event::MouseUp(mouse) if mouse.button.is_left() && self.drag.take().is_some() => {
                    ctx.set_active(false);
                    ctx.set_handled();
                }
                _ => {}
            }
        } else if self.drag.take().is_some() {
            ctx.set_active(false);
        }
        self.inner.event(ctx, event, data, env);
    }

    fn lifecycle(&mut self, ctx: &mut LifeCycleCtx, event: &LifeCycle, data: &AppState, env: &Env) {
        self.inner.lifecycle(ctx, event, data, env);
    }

    fn update(&mut self, ctx: &mut UpdateCtx, _: &AppState, data: &AppState, env: &Env) {
        self.inner.update(ctx, data, env);
    }

    fn layout(
        &mut self,
        ctx: &mut LayoutCtx,
        bc: &BoxConstraints,
        data: &AppState,
        env: &Env,
    ) -> Size {
        let window_width = ctx.window().get_size().width;
        let default_width = (window_width * 0.40).min(430.0);
        let max_width = (window_width * 0.53)
            .min(520.0)
            .min(bc.max().width)
            .max(bc.min().width);
        let min_width = 230.0_f64.max(bc.min().width).min(max_width);
        let width = self
            .preferred_width
            .unwrap_or(default_width)
            .clamp(min_width, max_width);
        let handle = if sidebar_open(data) {
            SIDEBAR_HANDLE_WIDTH
        } else {
            0.0
        };
        let constraints = if handle > 0.0 {
            let content_width = (width - handle).max(0.0);
            BoxConstraints::new(
                Size::new(content_width, bc.min().height),
                Size::new(content_width, bc.max().height),
            )
        } else {
            *bc
        };
        let size = self.inner.layout(ctx, &constraints, data, env);
        self.inner.set_origin(ctx, Point::new(handle, 0.0));
        bc.constrain(Size::new(size.width + handle, size.height))
    }

    fn paint(&mut self, ctx: &mut PaintCtx, data: &AppState, env: &Env) {
        self.inner.paint(ctx, data, env);
        if sidebar_open(data) {
            let center = ctx.size().height * 0.5;
            let grip = druid::kurbo::RoundedRect::new(3.0, center - 16.0, 5.0, center + 16.0, 1.0);
            ctx.fill(grip, &env.get(theme::GREY_400));
        }
    }
}

pub fn lyrics_widget(in_sidebar: bool) -> impl Widget<AppState> {
    let media_gap = if in_sidebar { 6.0 } else { 12.0 };
    let header = Flex::row()
        .with_flex_child(
            Label::new("Сейчас играет").with_font(theme::UI_FONT_MEDIUM),
            1.0,
        )
        .with_child(
            Button::new("Закрыть").on_click(|ctx, _, _| ctx.submit_command(cmd::TOGGLE_LYRICS)),
        )
        .padding((16.0, 12.0));
    let info = Maybe::or_empty(track_info_widget)
        .lens(AppState::playback.then(Playback::now_playing))
        .padding((16.0, 0.0, 16.0, media_gap));
    let lyrics = Either::new(
        |data: &AppState, _| current_track(data).is_some(),
        Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Start)
            .with_child(
                Flex::row()
                    .must_fill_main_axis(true)
                    .cross_axis_alignment(CrossAxisAlignment::Center)
                    .with_flex_child(
                        Label::new("Текст песни").with_font(theme::UI_FONT_MEDIUM),
                        1.0,
                    )
                    .with_spacer(8.0)
                    .with_child(ViewSwitcher::new(
                        |data: &AppState, _| match &data.lyrics {
                            Promise::Resolved { val, .. } if !val.is_empty() => {
                                if val[0].offset_ms.is_some() {
                                    1
                                } else {
                                    2
                                }
                            }
                            Promise::Rejected { .. } => 3,
                            _ => 0,
                        },
                        |mode, _, _| match mode {
                            1 => Flex::row()
                                .cross_axis_alignment(CrossAxisAlignment::Center)
                                .with_child(
                                    Checkbox::new("")
                                        .env_scope(|env, _| {
                                            env.set(druid::theme::BASIC_WIDGET_HEIGHT, 16.0);
                                            env.set(
                                                druid::theme::WIDGET_CONTROL_COMPONENT_PADDING,
                                                0.0,
                                            );
                                        })
                                        .fix_size(16.0, 16.0),
                                )
                                .with_spacer(8.0)
                                .with_child(
                                    Label::new("Автопрокрутка")
                                        .on_click(|_, follow: &mut bool, _| *follow = !*follow),
                                )
                                .lens(AppState::follow_lyrics)
                                .boxed(),
                            2 => Label::new("Без синхронизации")
                                .with_text_size(theme::TEXT_SIZE_SMALL)
                                .with_text_color(theme::PLACEHOLDER_COLOR)
                                .boxed(),
                            3 => Button::new("Повторить")
                                .on_click(|ctx, data, _| {
                                    if let Some(track) = playing_track(data) {
                                        ctx.submit_command(SHOW_LYRICS.with(track.clone()));
                                    }
                                })
                                .boxed(),
                            _ => crate::widget::Empty.boxed(),
                        },
                    ))
                    .padding((8.0, 4.0)),
            )
            .with_flex_child(
                Scroll::new(track_lyrics_widget())
                    .vertical()
                    .controller(LyricScroll::default())
                    .expand(),
                1.0,
            )
            .padding(8.0)
            .background(theme::BACKGROUND_LIGHT)
            .rounded(10.0)
            .padding((10.0, 0.0, 10.0, 10.0)),
        Either::new(
            |data: &AppState, _| data.playback.now_playing.is_some(),
            message("Текст недоступен"),
            message("Включите трек, чтобы увидеть обложку и текст"),
        ),
    );
    let viewport_height = in_sidebar.then(|| Rc::new(Cell::new(0.0)));
    let media_inset = if in_sidebar { 8.0 } else { 16.0 };
    let media = track_media_widget(viewport_height.clone()).padding((
        media_inset,
        0.0,
        media_inset,
        media_gap,
    ));
    let panel = if in_sidebar {
        let body = SidebarBody {
            track: WidgetPod::new(Flex::column().with_child(media).with_child(info)),
            lyrics: WidgetPod::new(lyrics),
        };
        let scroll = SidebarScroll {
            inner: Scroll::new(body).vertical().content_must_fill(true),
            viewport_height: viewport_height.expect("sidebar viewport"),
        };
        Flex::column()
            .with_child(header)
            .with_flex_child(scroll, 1.0)
    } else {
        Flex::column()
            .with_child(header)
            .with_flex_child(media, 2.5)
            .with_child(info)
            .with_flex_child(lyrics, 1.0)
    };
    panel
        .background(Border::Left.with_color(theme::GREY_500))
        .background(theme::BACKGROUND_DARK)
}

struct SidebarBody<T, L> {
    track: WidgetPod<AppState, T>,
    lyrics: WidgetPod<AppState, L>,
}

impl<T: Widget<AppState>, L: Widget<AppState>> Widget<AppState> for SidebarBody<T, L> {
    fn event(&mut self, ctx: &mut EventCtx, event: &Event, data: &mut AppState, env: &Env) {
        self.track.event(ctx, event, data, env);
        self.lyrics.event(ctx, event, data, env);
    }

    fn lifecycle(&mut self, ctx: &mut LifeCycleCtx, event: &LifeCycle, data: &AppState, env: &Env) {
        self.track.lifecycle(ctx, event, data, env);
        self.lyrics.lifecycle(ctx, event, data, env);
    }

    fn update(&mut self, ctx: &mut UpdateCtx, _: &AppState, data: &AppState, env: &Env) {
        self.track.update(ctx, data, env);
        self.lyrics.update(ctx, data, env);
    }

    fn layout(
        &mut self,
        ctx: &mut LayoutCtx,
        bc: &BoxConstraints,
        data: &AppState,
        env: &Env,
    ) -> Size {
        const MIN_LYRICS_HEIGHT: f64 = 200.0;
        let track = self.track.layout(ctx, &bc.loosen(), data, env);
        self.track.set_origin(ctx, Point::ORIGIN);

        // Fill the sidebar when there is room. For a tall Canvas, preserve
        // a readable lyrics area and let the outer scroll reveal it.
        let height = (bc.min().height - track.height).max(MIN_LYRICS_HEIGHT);
        let lyrics_bc = BoxConstraints::tight(Size::new(bc.max().width, height));
        let lyrics = self.lyrics.layout(ctx, &lyrics_bc, data, env);
        self.lyrics.set_origin(ctx, Point::new(0.0, track.height));
        bc.constrain(Size::new(
            track.width.max(lyrics.width),
            track.height + lyrics.height,
        ))
    }

    fn paint(&mut self, ctx: &mut PaintCtx, data: &AppState, env: &Env) {
        self.track.paint(ctx, data, env);
        self.lyrics.paint(ctx, data, env);
    }
}

struct SidebarScroll<W> {
    inner: Scroll<AppState, W>,
    viewport_height: Rc<Cell<f64>>,
}

impl<W: Widget<AppState>> Widget<AppState> for SidebarScroll<W> {
    fn event(&mut self, ctx: &mut EventCtx, event: &Event, data: &mut AppState, env: &Env) {
        #[cfg(windows)]
        if let Event::Notification(note) = event {
            if let Some(delta) = note.get(super::video::CANVAS_WHEEL) {
                self.inner.scroll_by(ctx, druid::Vec2::new(0.0, *delta));
                ctx.set_handled();
                return;
            }
        }
        self.inner.event(ctx, event, data, env);
    }

    fn lifecycle(&mut self, ctx: &mut LifeCycleCtx, event: &LifeCycle, data: &AppState, env: &Env) {
        self.inner.lifecycle(ctx, event, data, env);
    }

    fn update(&mut self, ctx: &mut UpdateCtx, old: &AppState, data: &AppState, env: &Env) {
        self.inner.update(ctx, old, data, env);
    }

    fn layout(
        &mut self,
        ctx: &mut LayoutCtx,
        bc: &BoxConstraints,
        data: &AppState,
        env: &Env,
    ) -> Size {
        let height = bc.max().height;
        self.viewport_height.set(height);
        let viewport = BoxConstraints::new(Size::new(bc.min().width, height), bc.max());
        self.inner.layout(ctx, &viewport, data, env)
    }

    fn paint(&mut self, ctx: &mut PaintCtx, data: &AppState, env: &Env) {
        self.inner.paint(ctx, data, env);
    }
}

pub(super) fn canvas_source(data: &AppState) -> Option<&Arc<str>> {
    match &data.canvas {
        Promise::Resolved { def, val } if Some(*def) == visible_track(data) => val.as_ref(),
        _ => None,
    }
}

fn track_media_widget(viewport_height: Option<Rc<Cell<f64>>>) -> impl Widget<AppState> {
    let in_sidebar = viewport_height.is_some();
    let cover = move || {
        Maybe::or_empty(move || {
            let size = if in_sidebar {
                480.0
            } else {
                theme::NOW_PLAYING_ART_SIZE
            };
            playback::now_playing_cover(size, theme::NOW_PLAYING_ART_RADIUS)
        })
        .lens(AppState::playback.then(Playback::now_playing))
        .center()
    };
    ViewSwitcher::new(
        move |data: &AppState, _| {
            if in_sidebar {
                sidebar_open(data)
            } else {
                matches!(data.nav, Nav::Lyrics)
            }
        },
        move |visible, _, _| {
            #[cfg(windows)]
            if *visible {
                return super::video::preview(cover(), viewport_height.clone()).boxed();
            }
            let _ = visible;
            if in_sidebar {
                cover().fix_height(theme::NOW_PLAYING_ART_SIZE).boxed()
            } else {
                cover().expand().boxed()
            }
        },
    )
}

fn track_info_widget() -> impl Widget<NowPlaying> {
    let album_destination = |item: &NowPlaying| {
        item.cover_destination()
            .filter(|nav| matches!(nav, Nav::AlbumDetail(album, _) if !album.id.is_empty()))
    };
    Flex::column()
        .cross_axis_alignment(CrossAxisAlignment::Start)
        .with_child(
            Label::dynamic(|item: &NowPlaying, _| item.item.name().to_string())
                .with_font(theme::UI_FONT_MEDIUM)
                .with_text_size(20.0)
                .with_line_break_mode(LineBreaking::Clip)
                .on_left_click_when(
                    move |item| album_destination(item).is_some(),
                    move |ctx, _, item, _| {
                        if let Some(album) = album_destination(item) {
                            ctx.submit_command(cmd::NAVIGATE.with(album));
                        }
                    },
                ),
        )
        .with_child(
            crate::data::PlayableMatcher::new()
                .track(track::credits_links(true, false, None, true))
                .episode(
                    Label::raw()
                        .with_text_color(theme::PLACEHOLDER_COLOR)
                        .with_line_break_mode(LineBreaking::Clip)
                        .lens(
                            crate::data::Episode::show
                                .in_arc()
                                .then(crate::data::ShowLink::name),
                        ),
                )
                .lens(NowPlaying::item)
                .expand_width(),
        )
}

fn track_lyrics_widget() -> impl Widget<AppState> {
    Async::new(
        utils::spinner_widget,
        || {
            Either::new(
                |rows: &LyricRows, _| rows.data.is_empty(),
                message("Текст песни недоступен"),
                List::new(lyric_row_widget),
            )
        },
        || message("Текст песни недоступен"),
    )
    .lens(Map::new(lyrics_view, |_, _| {}))
}

fn lyrics_view(data: &AppState) -> Promise<LyricRows, TrackId> {
    let Some(track) = current_track(data) else {
        return Promise::Empty;
    };
    match &data.lyrics {
        Promise::Resolved { def, val } if *def == track => {
            let progress = data
                .playback
                .now_playing
                .as_ref()
                .map_or(0, |item| item.progress.as_millis() as u64);
            let next = val.partition_point(|line| line.offset_ms.is_some_and(|ms| ms <= progress));
            Promise::Resolved {
                def: track,
                val: Ctx::new(
                    LyricCursor {
                        line: next.checked_sub(1),
                        follow: data.follow_lyrics,
                    },
                    val.clone(),
                ),
            }
        }
        Promise::Rejected { def, err } if *def == track => Promise::Rejected {
            def: track,
            err: err.clone(),
        },
        _ => Promise::Deferred { def: track },
    }
}

fn message<T: Data>(text: &'static str) -> impl Widget<T> {
    Label::new(text)
        .with_text_color(theme::PLACEHOLDER_COLOR)
        .with_line_break_mode(LineBreaking::WordWrap)
        .padding(8.0)
}

fn active(row: &LyricRow) -> bool {
    row.ctx.line == Some(row.data.index)
}

fn lyric_row_widget() -> impl Widget<LyricRow> {
    Label::raw()
        .with_font(theme::UI_FONT_MEDIUM)
        .with_text_size(18.0)
        .with_line_break_mode(LineBreaking::WordWrap)
        .lens(Ctx::data().then(LyricLine::words))
        .padding((10.0, 6.0, 16.0, 6.0))
        .expand_width()
        .env_scope(|env, row: &LyricRow| {
            if row.data.offset_ms.is_some() && !active(row) {
                env.set(theme::TEXT_COLOR, env.get(theme::PLACEHOLDER_COLOR));
            }
        })
        .background(druid::widget::Painter::new(|ctx, row: &LyricRow, env| {
            if active(row) {
                let bounds = ctx.size().to_rounded_rect(6.0);
                use druid::RenderContext;
                ctx.fill(bounds, &env.get(theme::GREY_500));
            }
        }))
        .on_left_click_when(
            |row: &LyricRow| row.data.offset_ms.is_some(),
            |ctx, _, row, _| {
                if let Some(ms) = row.data.offset_ms {
                    ctx.submit_command(cmd::SKIP_TO_POSITION.with(ms));
                }
            },
        )
        .on_command(FOLLOW_LINE, |ctx, _, row| {
            if row.ctx.follow && active(row) {
                let center = ctx.to_window(Point::new(0.0, ctx.size().height / 2.0));
                ctx.submit_notification(CENTER_LINE.with(center.y));
            }
        })
        .controller(FollowLyric)
}

#[derive(Default)]
struct LyricScroll {
    motion: Option<ScrollMotion>,
    centered: bool,
    manual_pause: Option<(TimerToken, Instant)>,
}

struct ScrollMotion {
    from: f64,
    to: f64,
    elapsed_ns: u64,
}

fn align_scroll_offset(ctx: &EventCtx, offset: f64) -> f64 {
    let scale = ctx.window().get_scale().unwrap_or_default().y();
    let top = ctx.window_origin().y;
    top - ((top - offset) * scale).round() / scale
}

impl<W: Widget<AppState>> Controller<AppState, Scroll<AppState, W>> for LyricScroll {
    fn event(
        &mut self,
        child: &mut Scroll<AppState, W>,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut AppState,
        env: &Env,
    ) {
        if let Event::Timer(timer) = event {
            if let Some((token, resume_at)) = self.manual_pause {
                if *timer == token {
                    if ctx.is_active() {
                        self.manual_pause =
                            Some((ctx.request_timer(MANUAL_SCROLL_PAUSE), resume_at));
                    } else if let Some(remaining) = resume_at.checked_duration_since(Instant::now())
                    {
                        self.manual_pause = Some((ctx.request_timer(remaining), resume_at));
                    } else {
                        self.manual_pause = None;
                        if data.follow_lyrics {
                            ctx.submit_command(FOLLOW_LINE.to(ctx.widget_id()));
                        }
                    }
                    ctx.set_handled();
                    return;
                }
            }
        }
        if let Event::Notification(note) = event {
            if let Some(&center_y) = note.get(CENTER_LINE) {
                if data.follow_lyrics && self.manual_pause.is_none() {
                    let view = child.viewport_rect();
                    let center_in_content = center_y - ctx.window_origin().y + view.y0;
                    let target = (center_in_content - view.height() / 2.0)
                        .clamp(0.0, (child.child_size().height - view.height()).max(0.0));
                    if self.centered && (target - view.y0).abs() <= view.height() {
                        self.motion = Some(ScrollMotion {
                            from: view.y0,
                            to: target,
                            elapsed_ns: 0,
                        });
                        ctx.request_anim_frame();
                    } else {
                        self.motion = None;
                        let target = align_scroll_offset(ctx, target);
                        child.scroll_to_on_axis(ctx, Axis::Vertical, target);
                        self.centered = true;
                    }
                }
                ctx.set_handled();
                return;
            }
        }
        if let Event::AnimFrame(interval) = event {
            if let Some(motion) = self.motion.as_mut().filter(|_| data.follow_lyrics) {
                const DURATION_NS: u64 = 170_000_000;
                motion.elapsed_ns = motion.elapsed_ns.saturating_add(*interval);
                let progress = (motion.elapsed_ns as f64 / DURATION_NS as f64).min(1.0);
                let eased = 1.0 - (1.0 - progress).powi(3);
                let target =
                    align_scroll_offset(ctx, motion.from + (motion.to - motion.from) * eased);
                child.scroll_to_on_axis(ctx, Axis::Vertical, target);
                if progress < 1.0 {
                    ctx.request_anim_frame();
                } else {
                    self.motion = None;
                }
            }
        }
        let offset = child.offset();
        let was_active = ctx.is_active();
        child.event(ctx, event, data, env);
        let moved_manually = child.offset() != offset
            && matches!(
                event,
                Event::Wheel(_) | Event::MouseMove(_) | Event::MouseDown(_)
            );
        let still_wheeling = self.manual_pause.is_some()
            && matches!(event, Event::Wheel(mouse) if mouse.wheel_delta.y != 0.0);
        let scrollbar_pressed_or_released = was_active != ctx.is_active()
            && matches!(event, Event::MouseDown(_) | Event::MouseUp(_));
        if moved_manually {
            let target = align_scroll_offset(ctx, child.offset().y);
            child.scroll_to_on_axis(ctx, Axis::Vertical, target);
        }
        if data.follow_lyrics && (moved_manually || still_wheeling || scrollbar_pressed_or_released)
        {
            self.motion = None;
            let resume_at = Instant::now() + MANUAL_SCROLL_PAUSE;
            let token = self.manual_pause.map_or_else(
                || ctx.request_timer(MANUAL_SCROLL_PAUSE),
                |(token, _)| token,
            );
            self.manual_pause = Some((token, resume_at));
        }
    }

    fn update(
        &mut self,
        child: &mut Scroll<AppState, W>,
        ctx: &mut UpdateCtx,
        old: &AppState,
        data: &AppState,
        env: &Env,
    ) {
        if !data.follow_lyrics || current_track(old) != current_track(data) {
            self.centered = false;
            self.motion = None;
            self.manual_pause = None;
        }
        child.update(ctx, old, data, env);
    }
}

struct FollowLyric;

impl<W: Widget<LyricRow>> Controller<LyricRow, W> for FollowLyric {
    fn lifecycle(
        &mut self,
        child: &mut W,
        ctx: &mut LifeCycleCtx,
        event: &LifeCycle,
        row: &LyricRow,
        env: &Env,
    ) {
        if matches!(event, LifeCycle::WidgetAdded) && row.ctx.follow && active(row) {
            ctx.submit_command(FOLLOW_LINE.to(ctx.widget_id()));
        }
        child.lifecycle(ctx, event, row, env);
    }

    fn update(
        &mut self,
        child: &mut W,
        ctx: &mut UpdateCtx,
        old: &LyricRow,
        row: &LyricRow,
        env: &Env,
    ) {
        if row.ctx.follow && active(row) && (!active(old) || !old.ctx.follow) {
            ctx.submit_command(FOLLOW_LINE.to(ctx.widget_id()));
        }
        child.update(ctx, old, row, env);
    }
}
