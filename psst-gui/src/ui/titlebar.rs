use druid::{
    commands,
    kurbo::{Affine, BezPath, Circle, Line, Point, Rect},
    piet::LinearGradient,
    widget::{Controller, Flex, Painter},
    Color, Env, Event, EventCtx, KbKey, LifeCycle, LifeCycleCtx, MouseButton, RenderContext,
    UnitPoint, UpdateCtx, Widget, WidgetExt,
};
use druid_shell::WindowState;
use raw_window_handle::{HasRawWindowHandle, RawWindowHandle};

use std::{ffi::c_void, mem::size_of, time::Duration};

use windows::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::{PostMessageW as PostWindowMessage, WM_APP, WM_NCDESTROY},
    },
};

use crate::{
    data::{config::WindowPlacement, AppState},
    widget::Border,
};

use super::theme;

pub fn widget() -> impl Widget<AppState> {
    let mark = Painter::new(|ctx, _: &AppState, _| {
        let scale = ctx.size().width / 32.0;
        ctx.with_save(|ctx| {
            ctx.transform(Affine::scale(scale));
            let gradient = LinearGradient::new(
                UnitPoint::TOP_LEFT,
                UnitPoint::BOTTOM_RIGHT,
                (Color::rgb8(184, 141, 247), Color::rgb8(119, 64, 215)),
            );
            ctx.fill(Circle::new((16.0, 16.0), 15.0), &gradient);
            let ink = Color::rgb8(248, 241, 255);
            let mut play = BezPath::new();
            play.move_to((13.5, 9.0));
            play.line_to((24.0, 15.1));
            play.quad_to((25.4, 16.0), (24.0, 16.9));
            play.line_to((13.5, 23.0));
            play.quad_to((12.0, 23.8), (12.0, 22.0));
            play.line_to((12.0, 10.0));
            play.quad_to((12.0, 8.2), (13.5, 9.0));
            play.close_path();
            ctx.fill(play, &ink);
            ctx.fill(Rect::new(8.0, 12.0, 10.0, 20.0).to_rounded_rect(1.0), &ink);
            ctx.fill(Rect::new(4.5, 14.0, 6.3, 18.0).to_rounded_rect(0.9), &ink);
        });
    })
    .fix_size(30.0, 30.0)
    .padding((16.0, 0.0, 18.0, 0.0));

    Flex::row()
        .must_fill_main_axis(true)
        .with_child(mark)
        .with_flex_child(crate::widget::Empty.expand().controller(DragRegion), 1.0)
        .with_child(WindowAction::Minimize.widget())
        .with_child(WindowAction::Maximize.widget())
        .with_child(WindowAction::Close.widget())
        .fix_height(44.0)
        .background(Border::Bottom.with_color(theme::GREY_500))
        .background(theme::PLAYER_SURFACE)
}

#[derive(Clone, Copy)]
enum WindowAction {
    Minimize,
    Maximize,
    Close,
}

impl WindowAction {
    fn widget(self) -> impl Widget<AppState> {
        Painter::new(move |ctx, _, env| {
            let bounds = ctx.size().to_rect().inset(-2.0).to_rounded_rect(8.0);
            let foreground = env.get(theme::FOREGROUND_LIGHT);
            if ctx.is_hot() {
                let background = match self {
                    Self::Close => env.get(theme::RED).with_alpha(0.35),
                    _ => env.get(theme::LINK_HOT_COLOR),
                };
                ctx.fill(bounds, &background);
            }
            if ctx.has_focus() {
                ctx.stroke(bounds, &env.get(theme::PLAYER_ACCENT), 1.5);
            }

            let Point { x, y } = ctx.size().to_rect().center();
            let maximized = ctx.window().get_window_state() == WindowState::Maximized;
            let mut line = |a, b| ctx.stroke(Line::new(a, b), &foreground, 1.5);
            match self {
                Self::Minimize => line((x - 5.0, y + 3.0), (x + 5.0, y + 3.0)),
                Self::Maximize => {
                    if maximized {
                        line((x - 1.0, y - 6.0), (x + 6.0, y - 6.0));
                        line((x + 6.0, y - 6.0), (x + 6.0, y + 1.0));
                        ctx.stroke(
                            Rect::new(x - 5.0, y - 2.0, x + 2.0, y + 5.0),
                            &foreground,
                            1.5,
                        );
                    } else {
                        ctx.stroke(
                            Rect::new(x - 5.0, y - 5.0, x + 5.0, y + 5.0),
                            &foreground,
                            1.5,
                        );
                    }
                }
                Self::Close => {
                    line((x - 4.5, y - 4.5), (x + 4.5, y + 4.5));
                    line((x + 4.5, y - 4.5), (x - 4.5, y + 4.5));
                }
            }
        })
        .fix_size(44.0, 44.0)
        .controller(self)
    }

    fn activate(self, ctx: &mut EventCtx) {
        let mut window = ctx.window().clone();
        match self {
            Self::Minimize => window.set_window_state(WindowState::Minimized),
            Self::Maximize => {
                window.set_window_state(if window.get_window_state() == WindowState::Maximized {
                    WindowState::Restored
                } else {
                    WindowState::Maximized
                })
            }
            Self::Close => ctx.submit_command(commands::CLOSE_WINDOW.to(ctx.window_id())),
        };
        ctx.set_handled();
    }
}

impl<W: Widget<AppState>> Controller<AppState, W> for WindowAction {
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut AppState,
        env: &Env,
    ) {
        match event {
            Event::MouseDown(mouse) if mouse.button == MouseButton::Left => {
                ctx.set_active(true);
                ctx.set_handled();
            }
            Event::MouseUp(mouse) if mouse.button == MouseButton::Left && ctx.is_active() => {
                ctx.set_active(false);
                if ctx.is_hot() {
                    self.activate(ctx);
                }
            }
            Event::KeyDown(key) if ctx.is_focused() => {
                if key.key == KbKey::Tab {
                    if key.mods.shift() {
                        ctx.focus_prev();
                    } else {
                        ctx.focus_next();
                    }
                    ctx.set_handled();
                } else if key.key == KbKey::Enter || key.key == KbKey::Character(" ".into()) {
                    self.activate(ctx);
                }
            }
            _ => {}
        }
        child.event(ctx, event, data, env);
    }

    fn lifecycle(
        &mut self,
        child: &mut W,
        ctx: &mut LifeCycleCtx,
        event: &LifeCycle,
        data: &AppState,
        env: &Env,
    ) {
        match event {
            LifeCycle::BuildFocusChain => ctx.register_for_focus(),
            LifeCycle::HotChanged(_) | LifeCycle::FocusChanged(_) => ctx.request_paint(),
            _ => {}
        }
        child.lifecycle(ctx, event, data, env);
    }
}

struct DragRegion;

impl<W: Widget<AppState>> Controller<AppState, W> for DragRegion {
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut AppState,
        env: &Env,
    ) {
        if matches!(event, Event::WindowConnected) {
            if let RawWindowHandle::Win32(window) = ctx.window().raw_window_handle() {
                install_window_icon(window.hwnd);
                style_window_frame(window.hwnd, env.get(theme::GREY_500));
            }
        } else if let Event::MouseDown(mouse) = event {
            if mouse.button == MouseButton::Left {
                if mouse.count == 2 {
                    WindowAction::Maximize.activate(ctx);
                } else if let RawWindowHandle::Win32(window) = ctx.window().raw_window_handle() {
                    begin_drag(window.hwnd);
                    ctx.set_handled();
                }
            }
        }
        child.event(ctx, event, data, env);
    }

    fn update(
        &mut self,
        child: &mut W,
        ctx: &mut UpdateCtx,
        old: &AppState,
        data: &AppState,
        env: &Env,
    ) {
        if !druid::Data::same(&old.config.theme, &data.config.theme) {
            if let RawWindowHandle::Win32(window) = ctx.window().raw_window_handle() {
                style_window_frame(window.hwnd, env.get(theme::GREY_500));
            }
        }
        child.update(ctx, old, data, env);
    }
}

fn style_window_frame(window: *mut c_void, border: Color) {
    const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
    const DWMWA_BORDER_COLOR: u32 = 34;
    const DWMWCP_ROUND: u32 = 2;
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            window: *mut c_void,
            attribute: u32,
            value: *const u32,
            size: u32,
        ) -> i32;
    }
    let (red, green, blue, _) = border.as_rgba8();
    let color = u32::from_le_bytes([red, green, blue, 0]);
    let size = size_of::<u32>() as u32;
    unsafe {
        DwmSetWindowAttribute(window, DWMWA_WINDOW_CORNER_PREFERENCE, &DWMWCP_ROUND, size);
        DwmSetWindowAttribute(window, DWMWA_BORDER_COLOR, &color, size);
    }
}
#[link(name = "user32")]
unsafe extern "system" {
    fn ReleaseCapture() -> i32;
    fn GetCursorPos(point: *mut windows::Win32::Foundation::POINT) -> i32;
    fn PostMessageW(
        window: *mut std::ffi::c_void,
        message: u32,
        wparam: usize,
        lparam: isize,
    ) -> i32;
    fn LoadIconW(module: *mut std::ffi::c_void, resource: *const u16) -> *mut std::ffi::c_void;
}

fn install_window_icon(window: *mut std::ffi::c_void) {
    const WM_SETICON: u32 = 0x0080;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> *mut std::ffi::c_void;
    }
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let icon = LoadIconW(module, std::ptr::without_provenance(1));
        if !icon.is_null() {
            PostMessageW(window, WM_SETICON, 0, icon as isize);
            PostMessageW(window, WM_SETICON, 1, icon as isize);
        }
    }
}

fn begin_drag(window: *mut std::ffi::c_void) {
    const WM_NCLBUTTONDOWN: u32 = 0x00a1;
    const HTCAPTION: usize = 2;
    let mut point = windows::Win32::Foundation::POINT::default();
    unsafe {
        if GetCursorPos(&mut point) != 0 {
            let packed = ((point.y as u16 as u32) << 16) | point.x as u16 as u32;
            ReleaseCapture();
            PostMessageW(window, WM_NCLBUTTONDOWN, HTCAPTION, packed as isize);
        }
    }
}

#[derive(Default)]
pub struct RememberWindow {
    timer: Option<druid::TimerToken>,
}

impl<W: Widget<AppState>> Controller<AppState, W> for RememberWindow {
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut AppState,
        env: &Env,
    ) {
        let RawWindowHandle::Win32(window) = ctx.window().raw_window_handle() else {
            child.event(ctx, event, data, env);
            return;
        };
        match event {
            Event::WindowSize(size) => data.window_viewport = *size,
            Event::WindowConnected => {
                if let Some(saved) = data.config.window_placement {
                    queue_window_restore(HWND(window.hwnd), saved);
                }
                self.timer = Some(ctx.request_timer(Duration::from_secs(1)));
            }
            Event::Timer(timer) if Some(*timer) == self.timer => {
                remember_window(window.hwnd, data);
                self.timer = Some(ctx.request_timer(Duration::from_secs(1)));
                ctx.set_handled();
                return;
            }
            Event::WindowCloseRequested | Event::WindowDisconnected => {
                remember_window(window.hwnd, data)
            }
            _ => {}
        }
        child.event(ctx, event, data, env);
    }
}

const RESTORE_PLACEMENT: u32 = WM_APP + 0x530;
const PLACEMENT_SUBCLASS: usize = 1;

fn queue_window_restore(hwnd: HWND, saved: WindowPlacement) {
    let placement = Box::into_raw(Box::new(saved));
    unsafe {
        if !SetWindowSubclass(
            hwnd,
            Some(placement_subclass),
            PLACEMENT_SUBCLASS,
            placement as usize,
        )
        .as_bool()
        {
            drop(Box::from_raw(placement));
            log::warn!("Failed to install the window placement callback");
            return;
        }
        // Druid's idle callbacks still hold its native window borrow. A separate
        // window message lets the resize reach Druid outside that borrow.
        if let Err(error) = PostWindowMessage(Some(hwnd), RESTORE_PLACEMENT, WPARAM(0), LPARAM(0)) {
            if RemoveWindowSubclass(hwnd, Some(placement_subclass), PLACEMENT_SUBCLASS).as_bool() {
                drop(Box::from_raw(placement));
            }
            log::warn!("Failed to queue window placement: {error}");
        }
    }
}

unsafe extern "system" fn placement_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    if msg == RESTORE_PLACEMENT
        && unsafe { RemoveWindowSubclass(hwnd, Some(placement_subclass), id) }.as_bool()
    {
        let saved = unsafe { Box::from_raw(data as *mut WindowPlacement) };
        restore_window(hwnd.0, *saved);
        return LRESULT(0);
    }
    if msg == WM_NCDESTROY {
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(placement_subclass), id) };
        drop(unsafe { Box::from_raw(data as *mut WindowPlacement) });
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

const SW_SHOWNORMAL: u32 = 1;
const SW_SHOWMINIMIZED: u32 = 2;
const SW_SHOWMAXIMIZED: u32 = 3;
const WPF_RESTORETOMAXIMIZED: u32 = 2;

#[repr(C)]
struct NativePlacement {
    length: u32,
    flags: u32,
    show: u32,
    minimized: POINT,
    maximized: POINT,
    normal: RECT,
}

impl Default for NativePlacement {
    fn default() -> Self {
        Self {
            length: size_of::<Self>() as u32,
            flags: 0,
            show: SW_SHOWNORMAL,
            minimized: POINT::default(),
            maximized: POINT::default(),
            normal: RECT::default(),
        }
    }
}

#[link(name = "user32")]
unsafe extern "system" {
    fn GetWindowPlacement(window: *mut c_void, placement: *mut NativePlacement) -> i32;
    fn SetWindowPlacement(window: *mut c_void, placement: *const NativePlacement) -> i32;
}

fn remember_window(hwnd: *mut c_void, data: &mut AppState) {
    let mut placement = NativePlacement::default();
    if unsafe { GetWindowPlacement(hwnd, &mut placement) } == 0 {
        return;
    }
    let RECT {
        left,
        top,
        right,
        bottom,
    } = placement.normal;
    let saved = WindowPlacement {
        left,
        top,
        right,
        bottom,
        maximized: placement.show == SW_SHOWMAXIMIZED
            || (placement.show == SW_SHOWMINIMIZED
                && (placement.flags & WPF_RESTORETOMAXIMIZED != 0
                    || data
                        .config
                        .window_placement
                        .is_some_and(|last| last.maximized))),
    };
    if right > left && bottom > top && data.config.window_placement != Some(saved) {
        data.config.window_placement = Some(saved);
        data.config.save();
    }
}

fn restore_window(hwnd: *mut c_void, saved: WindowPlacement) {
    if saved.right <= saved.left || saved.bottom <= saved.top {
        return;
    }
    let placement = NativePlacement {
        show: if saved.maximized {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOWNORMAL
        },
        normal: RECT {
            left: saved.left,
            top: saved.top,
            right: saved.right,
            bottom: saved.bottom,
        },
        ..NativePlacement::default()
    };
    let _ = unsafe { SetWindowPlacement(hwnd, &placement) };
}
