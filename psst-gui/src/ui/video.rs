use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    rc::Rc,
    sync::OnceLock,
    time::Duration,
};

use druid::{
    BoxConstraints, Env, Event, EventCtx, ExtEventSink, LayoutCtx, LifeCycle, LifeCycleCtx,
    PaintCtx, Point, Rect, RenderContext, Selector, Size, TimerToken, UpdateCtx, Widget, WidgetId,
    WidgetPod, WindowHandle,
};
use raw_window_handle::{HasRawWindowHandle, RawWindowHandle};
use webview2_com::{
    CoTaskMemPWSTR, CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler,
    Microsoft::Web::WebView2::Win32::{
        ICoreWebView2Controller, ICoreWebView2Controller2, ICoreWebView2Controller3,
        ICoreWebView2Environment, ICoreWebView2Environment8, ICoreWebView2EnvironmentOptions,
        COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS, COREWEBVIEW2_COLOR,
    },
    NewWindowRequestedEventHandler, WebMessageReceivedEventHandler,
};
use windows::{
    core::{w, Interface, HRESULT, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{HWND, RECT},
        System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED},
        UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetClientRect, SetWindowPos, SWP_HIDEWINDOW,
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WINDOW_STYLE,
            WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_TRANSPARENT,
        },
    },
};

use crate::data::{AppState, CanvasSource, Config, PlaybackState};

const CANVAS_UPDATED: Selector = Selector::new("canvas.updated");
pub(super) const CANVAS_WHEEL: Selector<f64> = Selector::new("canvas.wheel");
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);

pub fn preview<W: Widget<AppState>>(
    cover: W,
    sidebar_height: Option<Rc<Cell<f64>>>,
) -> impl Widget<AppState> {
    Canvas {
        cover: WidgetPod::new(cover),
        source: None,
        controller: Default::default(),
        page: Rc::new(CanvasPage::default()),
        sent_media_state: None,
        idle_timer: None,
        hwnd: HWND::default(),
        host: HWND::default(),
        host_bounds: None,
        bounds: None,
        frame: Rect::ZERO,
        reveal: 0.0,
        viewport: None,
        in_sidebar: sidebar_height.is_some(),
        sidebar_height,
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum CanvasStatus {
    #[default]
    Loading,
    Playing,
    Failed,
}

#[derive(Default)]
struct CanvasPage {
    mounted: Cell<bool>,
    generation: Cell<u32>,
    status: Cell<CanvasStatus>,
    expanded: Cell<bool>,
    aspect_height: Cell<f64>,
}

struct Canvas<W> {
    cover: WidgetPod<AppState, W>,
    source: Option<CanvasSource>,
    controller: Rc<RefCell<Option<ICoreWebView2Controller>>>,
    page: Rc<CanvasPage>,
    sent_media_state: Option<(u32, bool)>,
    idle_timer: Option<TimerToken>,
    hwnd: HWND,
    host: HWND,
    host_bounds: Option<RECT>,
    bounds: Option<RECT>,
    frame: Rect,
    reveal: f64,
    viewport: Option<(Point, Rect)>,
    in_sidebar: bool,
    sidebar_height: Option<Rc<Cell<f64>>>,
}

impl<W> Drop for Canvas<W> {
    fn drop(&mut self) {
        if let Some(controller) = self.controller.borrow_mut().take() {
            let _ = unsafe { controller.Close() };
        }
        if !self.host.0.is_null() {
            let _ = unsafe { DestroyWindow(self.host) };
        }
    }
}

impl<W: Widget<AppState>> Widget<AppState> for Canvas<W> {
    fn event(&mut self, ctx: &mut EventCtx, event: &Event, data: &mut AppState, env: &Env) {
        if let Event::AnimFrame(ns) = event {
            let target = if data.canvas_expanded { 1.0 } else { 0.0 };
            if self.in_sidebar && self.reveal != target {
                let step = (*ns as f64 / 230_000_000.0).min(0.25);
                self.reveal += (target - self.reveal).clamp(-step, step);
                ctx.request_layout();
                ctx.request_paint();
                if self.reveal != target {
                    ctx.request_anim_frame();
                }
            }
        }
        if let Event::Timer(token) = event {
            if self.idle_timer == Some(*token) {
                self.idle_timer = None;
                if self.source.is_none() {
                    self.close_webview();
                }
                ctx.set_handled();
                return;
            }
        }
        if let Event::Command(command) = event {
            if command.is(CANVAS_UPDATED) {
                if self.in_sidebar {
                    if self.page.status.get() == CanvasStatus::Failed {
                        self.page.expanded.set(false);
                    }
                    data.canvas_expanded = self.page.expanded.get();
                }
                self.send_media_state(data.playback.state);
                ctx.request_layout();
                ctx.request_paint();
                ctx.set_handled();
            } else if let Some(delta) = command.get(CANVAS_WHEEL) {
                if self.in_sidebar {
                    ctx.submit_notification(CANVAS_WHEEL.with(*delta));
                }
                ctx.set_handled();
            }
        }
        self.cover.event(ctx, event, data, env);
    }

    fn lifecycle(&mut self, ctx: &mut LifeCycleCtx, event: &LifeCycle, data: &AppState, env: &Env) {
        self.cover.lifecycle(ctx, event, data, env);
        if let LifeCycle::ViewContextChanged(view) = event {
            self.viewport = Some((view.window_origin, view.clip));
            if self.frame.intersect(view.clip).is_empty() && self.in_sidebar {
                self.set_host_bounds(None);
            }
        }
        if matches!(event, LifeCycle::WidgetAdded) {
            self.page
                .expanded
                .set(self.in_sidebar && data.canvas_expanded);
            self.reveal = if data.canvas_expanded { 1.0 } else { 0.0 };
            self.sync_source(data);
            if self.source.is_some() {
                self.ensure_webview(ctx.window(), ctx.get_external_handle(), ctx.widget_id());
            }
        }
    }

    fn update(&mut self, ctx: &mut UpdateCtx, old: &AppState, data: &AppState, env: &Env) {
        self.cover.update(ctx, data, env);
        if self.in_sidebar && old.window_viewport != data.window_viewport {
            ctx.request_layout();
        }
        if self.in_sidebar && old.canvas_expanded != data.canvas_expanded {
            self.page.expanded.set(data.canvas_expanded);
            ctx.request_anim_frame();
        }
        if self.sync_source(data) {
            self.set_host_bounds(None);
            if self.source.is_some() {
                self.idle_timer = None;
                self.ensure_webview(ctx.window(), ctx.get_external_handle(), ctx.widget_id());
            } else if !self.host.0.is_null() {
                self.idle_timer = Some(ctx.request_timer(IDLE_TIMEOUT));
            }
            ctx.request_layout();
            ctx.request_paint();
        }
        self.send_media_state(data.playback.state);
    }

    fn layout(
        &mut self,
        ctx: &mut LayoutCtx,
        bc: &BoxConstraints,
        data: &AppState,
        env: &Env,
    ) -> Size {
        let mut size = bc.max();
        let mut width = size.width;
        if let Some(viewport_height) = &self.sidebar_height {
            let height = if self.page.status.get() == CanvasStatus::Playing {
                sidebar_canvas_height(
                    width,
                    viewport_height.get(),
                    self.page.aspect_height.get(),
                    self.reveal,
                )
            } else {
                width = width.min(370.0);
                width
            };
            size.height = size.height.min(height);
        }
        let size = bc.constrain(size);
        self.frame = Rect::from_origin_size(
            Point::new((size.width - width) / 2.0, 0.0),
            Size::new(width, size.height),
        );
        self.cover
            .layout(ctx, &BoxConstraints::tight(self.frame.size()), data, env);
        self.cover.set_origin(ctx, self.frame.origin());
        size
    }

    fn paint(&mut self, ctx: &mut PaintCtx, data: &AppState, env: &Env) {
        let playing = self.page.status.get() == CanvasStatus::Playing;
        if !playing {
            let shape = self.frame.to_rounded_rect(14.0);
            ctx.with_save(|ctx| {
                if self.in_sidebar {
                    ctx.clip(shape);
                }
                self.cover.paint(ctx, data, env);
            });
        }
        let mut client = RECT::default();
        if !playing || unsafe { GetClientRect(self.hwnd, &mut client) }.is_err() {
            self.set_host_bounds(None);
            return;
        }
        let (visible, full) = if self.page.expanded.get() && !self.in_sidebar {
            (client, client)
        } else {
            let Some((origin, clip)) = self.viewport else {
                self.set_host_bounds(None);
                return;
            };
            let offset = origin.to_vec2();
            let area = self.frame + offset;
            let viewport = data.window_viewport;
            let scale = ctx.window().get_scale().unwrap_or_default();
            let (sx, sy) = if viewport.width > 0.0 && viewport.height > 0.0 {
                (
                    f64::from(client.right) / viewport.width,
                    f64::from(client.bottom) / viewport.height,
                )
            } else {
                (scale.x(), scale.y())
            };
            let pixels = |rect: Rect| RECT {
                left: (rect.x0 * sx).round() as i32,
                top: (rect.y0 * sy).round() as i32,
                right: (rect.x1 * sx).round() as i32,
                bottom: (rect.y1 * sy).round() as i32,
            };
            let clipped = pixels(self.frame.intersect(clip) + offset);
            let visible = RECT {
                left: clipped.left.max(0),
                top: clipped.top.max(0),
                right: clipped.right.min(client.right),
                bottom: clipped.bottom.min(client.bottom),
            };
            (visible, pixels(area))
        };
        if visible.right <= visible.left || visible.bottom <= visible.top {
            self.set_host_bounds(None);
            return;
        }
        let bounds = RECT {
            left: full.left - visible.left,
            top: full.top - visible.top,
            right: full.right - visible.left,
            bottom: full.bottom - visible.top,
        };
        let ready = {
            let controller = self.controller.borrow();
            if let Some(controller) = controller.as_ref() {
                if self.bounds != Some(bounds) && unsafe { controller.SetBounds(bounds) }.is_ok() {
                    self.bounds = Some(bounds);
                }
            }
            self.bounds == Some(bounds)
        };
        self.set_host_bounds(ready.then_some(visible));
    }
}

fn sidebar_canvas_height(width: f64, viewport_height: f64, aspect_height: f64, reveal: f64) -> f64 {
    // Animate only the bottom crop. The source stays pinned to the top at full width.
    let full = width * aspect_height;
    let preview = (full * 0.88).min(viewport_height * 0.94);
    let eased = reveal * reveal * (3.0 - 2.0 * reveal);
    preview + (full - preview) * eased
}

#[test]
fn canvas_reveal_keeps_full_height_and_reverses_smoothly() {
    let height = |progress| sidebar_canvas_height(540.0, 800.0, 16.0 / 9.0, progress);
    assert_eq!(height(0.0), 752.0);
    assert_eq!(height(1.0), 960.0);
    assert_eq!(height(0.5), 856.0);
    assert!(height(0.1) < height(0.2));
}

struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

thread_local! {
    static COM_APARTMENT: windows::core::Result<ComApartment> =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.ok().map(|_| ComApartment);
    static CANVAS_ENVIRONMENT: RefCell<Option<ICoreWebView2Environment>> = const { RefCell::new(None) };
}

pub(super) fn process_ids() -> Vec<u32> {
    CANVAS_ENVIRONMENT.with(|cached| {
        let Some(environment) = cached
            .borrow()
            .as_ref()
            .and_then(|environment| environment.cast::<ICoreWebView2Environment8>().ok())
        else {
            return Vec::new();
        };
        unsafe {
            let Ok(processes) = environment.GetProcessInfos() else {
                return Vec::new();
            };
            let mut count = 0;
            if processes.Count(&mut count).is_err() {
                return Vec::new();
            }
            (0..count)
                .filter_map(|index| {
                    let mut pid = 0;
                    processes
                        .GetValueAtIndex(index)
                        .ok()?
                        .ProcessId(&mut pid)
                        .ok()?;
                    (pid > 0).then_some(pid as u32)
                })
                .collect()
        }
    })
}

type CreateEnvironment =
    unsafe extern "system" fn(PCWSTR, PCWSTR, *mut c_void, *mut c_void) -> HRESULT;

fn create_environment() -> Result<CreateEnvironment, String> {
    static LOADER: OnceLock<libloading::Library> = OnceLock::new();
    if LOADER.get().is_none() {
        let path = std::env::current_exe()
            .map_err(|error| error.to_string())?
            .with_file_name("WebView2Loader.dll");
        let library =
            unsafe { libloading::Library::new(path) }.map_err(|error| error.to_string())?;
        let _ = LOADER.set(library);
    }
    let library = LOADER.get().expect("WebView2 loader installed");
    unsafe { library.get::<CreateEnvironment>(b"CreateCoreWebView2EnvironmentWithOptions\0") }
        .map(|symbol| *symbol)
        .map_err(|error| error.to_string())
}

impl<W> Canvas<W> {
    fn ensure_webview(&mut self, window: &WindowHandle, sink: ExtEventSink, target: WidgetId) {
        if self.host.0.is_null() {
            if let Err(error) = self.start(window, sink, target) {
                log::warn!("Canvas WebView: {error}");
                self.close_webview();
            }
        }
    }

    fn close_webview(&mut self) {
        if let Some(controller) = self.controller.borrow_mut().take() {
            let _ = unsafe { controller.Close() };
        }
        if !self.host.0.is_null() {
            let _ = unsafe { DestroyWindow(self.host) };
            self.host = HWND::default();
        }
        // Discard callbacks from any controller creation still in flight.
        self.controller = Default::default();
        let expanded = self.page.expanded.get();
        self.page = Rc::new(CanvasPage::default());
        self.page.expanded.set(expanded);
        self.sent_media_state = None;
        self.host_bounds = None;
        self.bounds = None;
    }

    fn set_host_bounds(&mut self, bounds: Option<RECT>) {
        if self.host.0.is_null() || self.host_bounds == bounds {
            return;
        }
        // Moving a visible WebView while it resizes can expose its old frame.
        // Hide the parent in place until the new frame has valid bounds.
        let flags = match bounds {
            Some(_) => SWP_SHOWWINDOW,
            None => SWP_HIDEWINDOW | SWP_NOMOVE | SWP_NOSIZE,
        };
        let rect = bounds.unwrap_or_default();
        let moved = unsafe {
            SetWindowPos(
                self.host,
                None,
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
                SWP_NOACTIVATE | SWP_NOZORDER | flags,
            )
        };
        if moved.is_ok() {
            self.host_bounds = bounds;
        }
    }

    fn sync_source(&mut self, data: &AppState) -> bool {
        let source = super::lyrics::canvas_source(data).cloned();
        if self.source == source {
            return false;
        }
        self.source = source;
        self.page
            .generation
            .set(self.page.generation.get().wrapping_add(1));
        self.page.status.set(CanvasStatus::Loading);
        true
    }

    fn send_media_state(&mut self, playback: PlaybackState) {
        let generation = self.page.generation.get();
        let playing = playback == PlaybackState::Playing;
        if !self.page.mounted.get() || self.sent_media_state == Some((generation, playing)) {
            return;
        }
        let controller = self.controller.borrow();
        let Some(controller) = controller.as_ref() else {
            return;
        };
        let message = HSTRING::from(
            serde_json::json!({
                "generation": generation,
                "source": self.source.as_ref(),
                "playing": playing,
                "expanded": self.page.expanded.get(),
                "sidebar": self.in_sidebar,
            })
            .to_string(),
        );
        match unsafe {
            controller
                .CoreWebView2()
                .and_then(|view| view.PostWebMessageAsJson(&message))
        } {
            Ok(()) => self.sent_media_state = Some((generation, playing)),
            Err(error) => log::warn!("Canvas could not update playback: {error}"),
        }
    }

    fn start(
        &mut self,
        window: &WindowHandle,
        sink: ExtEventSink,
        target: WidgetId,
    ) -> Result<(), String> {
        COM_APARTMENT.with(|result| result.as_ref().map(|_| ()).map_err(ToString::to_string))?;
        let RawWindowHandle::Win32(window) = window.raw_window_handle() else {
            return Err("Canvas requires a Windows window.".into());
        };
        self.hwnd = HWND(window.hwnd);
        // An owner-drawn static window without a background clips the native
        // WebView while the sidebar scrolls past it.
        const OWNER_DRAWN_STATIC: WINDOW_STYLE = WINDOW_STYLE(0x000D);
        let host = unsafe {
            CreateWindowExW(
                WS_EX_TRANSPARENT,
                w!("STATIC"),
                PCWSTR::null(),
                WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN | OWNER_DRAWN_STATIC,
                0,
                0,
                1,
                1,
                Some(self.hwnd),
                None,
                None,
                None,
            )
        }
        .map_err(|error| error.to_string())?;
        self.host = host;
        let controller = Rc::downgrade(&self.controller);
        let page = self.page.clone();
        let open = move |result: windows::core::Result<()>,
                         environment: Option<ICoreWebView2Environment>|
              -> windows::core::Result<()> {
            let Some(environment) = environment.filter(|_| result.is_ok()) else {
                log::warn!("Canvas WebView environment did not start");
                return Ok(());
            };
            if controller.upgrade().is_none() {
                return Ok(());
            }
            CANVAS_ENVIRONMENT.with(|cached| cached.replace(Some(environment.clone())));

            let controller = controller.clone();
            let sink = sink.clone();
            let page = page.clone();
            let completed = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                move |result, view| {
                    let Some(view) = view.filter(|_| result.is_ok()) else {
                        CANVAS_ENVIRONMENT.with(|cached| cached.replace(None));
                        log::warn!("Canvas WebView controller did not start");
                        return Ok(());
                    };
                    if let Some(controller) = controller.upgrade() {
                        match show_canvas(&view, sink.clone(), target, page.clone()) {
                            Ok(()) => *controller.borrow_mut() = Some(view),
                            Err(error) => {
                                log::warn!("Canvas WebView could not load its document: {error}");
                                let _ = unsafe { view.Close() };
                            }
                        }
                    } else {
                        let _ = unsafe { view.Close() };
                    }
                    Ok(())
                },
            ));

            if let Err(error) =
                unsafe { environment.CreateCoreWebView2Controller(host, &completed) }
            {
                CANVAS_ENVIRONMENT.with(|cached| cached.replace(None));
                return Err(error);
            }
            Ok(())
        };

        if let Some(environment) = CANVAS_ENVIRONMENT.with(|cached| cached.borrow().clone()) {
            return open(Ok(()), Some(environment)).map_err(|error| error.to_string());
        }
        let browser_arguments = crate::vless::webview_arguments();
        let folder = if browser_arguments.is_some() {
            "canvas-webview-vless"
        } else {
            "canvas-webview"
        };
        let data = HSTRING::from(
            Config::cache_dir()
                .ok_or("Canvas cache is unavailable.")?
                .join(folder)
                .as_os_str(),
        );
        let options: ICoreWebView2EnvironmentOptions =
            CoreWebView2EnvironmentOptions::default().into();
        if let Some(arguments) = browser_arguments {
            unsafe { options.SetAdditionalBrowserArguments(&HSTRING::from(arguments)) }
                .map_err(|error| error.to_string())?;
        }
        let completed = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(open));
        let create = create_environment()?;
        unsafe {
            create(
                PCWSTR::null(),
                PCWSTR(data.as_ptr()),
                options.as_raw(),
                completed.as_raw(),
            )
        }
        .ok()
        .map_err(|error| error.to_string())
    }
}

fn show_canvas(
    controller: &ICoreWebView2Controller,
    sink: ExtEventSink,
    target: druid::WidgetId,
    page: Rc<CanvasPage>,
) -> windows::core::Result<()> {
    unsafe {
        // Keep streaming active while the cover occupies the full card until the first frame.
        if let Ok(controller3) = controller.cast::<ICoreWebView2Controller3>() {
            controller3.SetBoundsMode(COREWEBVIEW2_BOUNDS_MODE_USE_RAW_PIXELS)?;
        }
        controller.SetBounds(RECT {
            right: 1,
            bottom: 1,
            ..RECT::default()
        })?;
        if let Ok(controller2) = controller.cast::<ICoreWebView2Controller2>() {
            let _ = controller2.SetDefaultBackgroundColor(COREWEBVIEW2_COLOR {
                A: 0,
                R: 0,
                G: 0,
                B: 0,
            });
        }
        controller.SetIsVisible(true)?;
        let webview = controller.CoreWebView2()?;
        webview.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(|_, args| {
                if let Some(args) = args {
                    args.SetHandled(true)?;
                }
                Ok(())
            })),
            &mut 0,
        )?;
        webview.add_WebMessageReceived(
            &WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    let mut raw = PWSTR::null();
                    args.TryGetWebMessageAsString(&mut raw)?;
                    let message = CoTaskMemPWSTR::from(raw).to_string();
                    if let Some(delta) = message.strip_prefix("wheel:") {
                        if let Ok(delta) = delta.parse::<f64>() {
                            if delta.is_finite() {
                                let _ = sink.submit_command(
                                    CANVAS_WHEEL,
                                    delta.clamp(-2000.0, 2000.0),
                                    target,
                                );
                            }
                        }
                        return Ok(());
                    }
                    match message.as_str() {
                        "pointer-down" => {
                            let _ = sink.submit_command(
                                super::search::SEARCH_POINTER_DOWN,
                                None,
                                crate::cmd::WIDGET_SEARCH_INPUT,
                            );
                            return Ok(());
                        }
                        "mounted" => page.mounted.set(true),
                        "expand" => page.expanded.set(true),
                        "collapse" => page.expanded.set(false),
                        _ => {
                            let Some((kind, payload)) = message.split_once(':') else {
                                return Ok(());
                            };
                            let (generation, details) =
                                payload.split_once(':').unwrap_or((payload, ""));
                            if generation.parse::<u32>().ok() != Some(page.generation.get()) {
                                return Ok(());
                            }
                            match kind {
                                "ready" => {
                                    let Some((width, height)) = details.split_once('x') else {
                                        return Ok(());
                                    };
                                    let (Ok(width), Ok(height)) =
                                        (width.parse::<u32>(), height.parse::<u32>())
                                    else {
                                        return Ok(());
                                    };
                                    if width == 0 || height == 0 {
                                        return Ok(());
                                    }
                                    let aspect = f64::from(height) / f64::from(width);
                                    if !aspect.is_finite() || !(0.05..=20.0).contains(&aspect) {
                                        return Ok(());
                                    }
                                    page.aspect_height.set(aspect);
                                    page.status.set(CanvasStatus::Playing);
                                    log::info!("Canvas playback started ({width}×{height})");
                                    if std::env::args_os().any(|arg| arg == "--report-canvas-size")
                                    {
                                        if let Some(cache) = Config::cache_dir() {
                                            let _ = std::fs::write(
                                                cache.join("canvas-size.txt"),
                                                format!("{width}x{height}"),
                                            );
                                        }
                                    }
                                }
                                "failed" => {
                                    page.status.set(CanvasStatus::Failed);
                                    log::warn!("Canvas media could not be played");
                                }
                                _ => return Ok(()),
                            }
                        }
                    }
                    let _ = sink.submit_command(CANVAS_UPDATED, (), target);
                }
                Ok(())
            })),
            &mut 0,
        )?;
        webview.NavigateToString(&HSTRING::from(CANVAS_DOCUMENT))
    }
}

const CANVAS_DOCUMENT: &str = r#"<!doctype html>
        <html lang="ru">
        <meta charset="utf-8">
        <meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; media-src https: blob:; connect-src https://video-fa.scdn.co https://video-cf.spotifycdn.com">
        <style>
          html, body { margin:0; width:100%; height:100%; overflow:hidden; user-select:none; -webkit-user-drag:none; }
          body { position:relative; }
          body.full-window { background:#100e15; }
          video { display:block; width:100%; height:100%; object-fit:contain; }
          body.sidebar { clip-path:inset(0 round 14px); }
          body.sidebar video { height:auto; object-position:50% 0; }
          @media (prefers-reduced-motion:no-preference) {
            video.reveal { animation:enter 180ms ease-out; }
            @keyframes enter { from { opacity:0.65; } to { opacity:1; } }
          }
          button {
            appearance:none; position:absolute; inset:0; width:100%; padding:0;
            background:transparent; cursor:pointer; color:white;
          }
          video, video:focus, button, button:hover, button:active, button:focus, button:focus-visible {
            border:0; outline:0; box-shadow:none;
          }
          .keyboard button:focus-visible::after {
            content:attr(data-hint); position:absolute; top:10px; left:10px;
            padding:6px 10px; border-radius:8px;
            background:#211a2d; font:14px 'Segoe UI', sans-serif;
          }
        </style>
        <video aria-label="Canvas" draggable="false" muted playsinline loop preload="auto"></video>
        <button type="button" aria-label="Развёрнутый Canvas" aria-pressed="false" data-hint="Развернуть Canvas"></button>
        <script>
          const video = document.querySelector('video');
          const button = document.querySelector('button');
          const host = window.chrome.webview;
          let sidebar = true;
          function renderExpanded(expanded) {
            button.setAttribute('aria-pressed', expanded);
            button.dataset.hint = expanded ? 'Свернуть Canvas' : 'Развернуть Canvas';
            document.body.classList.toggle('sidebar', sidebar);
            document.body.classList.toggle('full-window', expanded && !sidebar);
          }
          function setExpanded(expanded) {
            host.postMessage(expanded ? 'expand' : 'collapse');
            renderExpanded(expanded);
          }
          let press;
          let dragged = false;
          button.addEventListener('pointerdown', event => {
            host.postMessage('pointer-down');
            document.body.classList.remove('keyboard');
            press = [event.clientX, event.clientY];
            dragged = false;
          });
          button.addEventListener('pointermove', event => {
            if (press && event.buttons === 1 &&
                Math.hypot(event.clientX - press[0], event.clientY - press[1]) > 5) dragged = true;
          });
          button.addEventListener('click', event => {
            if (event.detail === 0 || !dragged) setExpanded(button.getAttribute('aria-pressed') !== 'true');
            press = undefined;
          });
          window.addEventListener('dragstart', event => event.preventDefault());
          window.addEventListener('wheel', event => {
            if (!sidebar || !event.deltaY) return;
            event.preventDefault();
            const unit = event.deltaMode === 1 ? 28 : event.deltaMode === 2 ? innerHeight : 1;
            host.postMessage('wheel:' + event.deltaY * unit);
          }, { passive: false });
          window.addEventListener('keydown', event => {
            if (event.key === 'Tab') document.body.classList.add('keyboard');
            if (event.key === 'Escape' && button.getAttribute('aria-pressed') === 'true') {
              event.preventDefault();
              setExpanded(false);
            }
          });
          let generation;
          let currentSource;
          let streamJob;
          let playing = false;
          video.muted = true;
          let frameReported = false;
          function syncPlayback() {
            if (currentSource && playing) video.play().catch(() => {});
            else video.pause();
          }
          function stopStream() {
            if (!streamJob) return;
            streamJob.controller.abort();
            URL.revokeObjectURL(streamJob.url);
            streamJob = undefined;
          }
          function useDirectSource() {
            stopStream();
            frameReported = false;
            video.src = currentSource.url;
            syncPlayback();
          }
          function once(target, name, signal) {
            return new Promise((resolve, reject) => {
              const listener = new AbortController();
              function finish(error) {
                listener.abort();
                signal.removeEventListener('abort', onAbort);
                if (error) reject(error);
                else resolve();
              }
              function onAbort() { finish(new Error('Canvas stream cancelled')); }
              if (signal.aborted) { onAbort(); return; }
              signal.addEventListener('abort', onAbort, { once: true });
              target.addEventListener(name, () => finish(), { signal: listener.signal });
              target.addEventListener('error', () => finish(new Error('Canvas stream failed')),
                { signal: listener.signal });
            });
          }
          async function useStream(stream) {
            const media = new MediaSource();
            const job = {
              controller: new AbortController(),
              url: URL.createObjectURL(media),
            };
            const signal = job.controller.signal;
            streamJob = job;
            // Fetch one segment ahead, but append in manifest order. A slow
            // connection should only fall back when progress actually stalls.
            let deadline;
            function resetDeadline() {
              clearTimeout(deadline);
              deadline = setTimeout(() => job.controller.abort(), 3000);
            }
            async function download(url) {
              const response = await fetch(url, { signal, credentials: 'omit', redirect: 'error' });
              if (!response.ok) throw new Error('Canvas segment unavailable');
              return response.arrayBuffer();
            }
            function schedule(index) {
              if (index >= stream.segments.length) return;
              const pending = download(stream.segments[index]);
              pending.catch(() => {}); // May be cancelled before the next append.
              return pending;
            }
            resetDeadline();
            try {
              let pending = schedule(0);
              const opened = once(media, 'sourceopen', signal);
              video.src = job.url;
              syncPlayback();
              await opened;
              const buffer = media.addSourceBuffer(stream.mime);
              let total = 0;
              for (let i = 0; i < stream.segments.length; i++) {
                const next = schedule(i + 1);
                const bytes = await pending;
                pending = next;
                if (signal.aborted) throw new Error('Canvas stream cancelled');
                resetDeadline();
                total += bytes.byteLength;
                if (total > 8 * 1024 * 1024) throw new Error('Canvas stream too large');
                if (signal.aborted) throw new Error('Canvas stream cancelled');
                // Arm the event listeners before feeding the media buffer.
                const appended = once(buffer, 'updateend', signal);
                try {
                  buffer.appendBuffer(bytes);
                } catch (error) {
                  appended.catch(() => {});
                  throw error;
                }
                await appended;
              }
              if (signal.aborted) throw new Error('Canvas stream cancelled');
              if (media.readyState === 'open') media.endOfStream();
            } catch {
              if (streamJob === job) useDirectSource();
            } finally {
              clearTimeout(deadline);
            }
          }
          video.addEventListener('loadeddata', () => {
            if (currentSource && video.currentSrc === video.src && !frameReported &&
                video.videoWidth && video.videoHeight) {
              frameReported = true;
              video.classList.add('reveal');
              host.postMessage('ready:' + generation + ':' + video.videoWidth + 'x' + video.videoHeight);
            }
          });
          video.addEventListener('error', () => {
            if (!currentSource || !video.error || video.currentSrc !== video.src) return;
            if (streamJob) useDirectSource();
            else host.postMessage('failed:' + generation);
          });
          host.addEventListener('message', ({data}) => {
            sidebar = data.sidebar;
            playing = data.playing;
            renderExpanded(data.expanded);
            if (generation !== data.generation) {
              generation = data.generation;
              stopStream();
              video.classList.remove('reveal');
              currentSource = data.source;
              frameReported = false;
              if (currentSource) {
                const stream = currentSource.stream;
                if (stream && window.MediaSource?.isTypeSupported(stream.mime)) useStream(stream);
                else useDirectSource();
              } else {
                video.removeAttribute('src');
                video.load();
              }
            }
            syncPlayback();
          });
          host.postMessage('mounted');
        </script>
        </html>"#;
