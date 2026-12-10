use druid::{
    widget::Controller, Env, Event, EventCtx, ExtEventSink, Selector, Target, UpdateCtx, Widget,
};
use raw_window_handle::{HasRawWindowHandle, RawWindowHandle};
use windows::{
    core::w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        },
        UI::{
            Shell::{
                DefSubclassProc, ITaskbarList3, RemoveWindowSubclass, SetWindowSubclass,
                TaskbarList, THBF_DISABLED, THBF_ENABLED, THBN_CLICKED, THB_FLAGS, THB_ICON,
                THB_TOOLTIP, THUMBBUTTON,
            },
            WindowsAndMessaging::{
                CreateIcon, DestroyIcon, RegisterWindowMessageW, HICON, WM_COMMAND, WM_NCDESTROY,
            },
        },
    },
};

use crate::{
    cmd,
    data::{AppState, PlaybackState},
};

use super::{library, track_remove};

const REFRESH: Selector = Selector::new("taskbar.refresh");
const CLICK: Selector<u32> = Selector::new("taskbar.click");
const SUBCLASS: usize = 1;
const SAVE: u32 = 1;
const PREVIOUS: u32 = 2;
const PLAY_PAUSE: u32 = 3;
const NEXT: u32 = 4;
const DJ: u32 = 5;

#[derive(Default)]
pub(super) struct TaskbarControls {
    native: Option<NativeTaskbar>,
}

impl<W: Widget<AppState>> Controller<AppState, W> for TaskbarControls {
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut AppState,
        env: &Env,
    ) {
        match event {
            Event::WindowConnected => {
                if let RawWindowHandle::Win32(window) = ctx.window().raw_window_handle() {
                    self.native = NativeTaskbar::new(HWND(window.hwnd), ctx.get_external_handle());
                    self.refresh(data, false);
                }
            }
            Event::WindowDisconnected => self.native = None,
            Event::Command(command) if command.is(REFRESH) => {
                self.refresh(data, true);
                ctx.set_handled();
                return;
            }
            Event::Command(command) if command.is(CLICK) => {
                match *command.get_unchecked(CLICK) {
                    SAVE if !data.playback.dj_speaking
                        && data.library.saved_tracks.is_resolved() =>
                    {
                        if let Some(track) = data
                            .playback
                            .now_playing
                            .as_ref()
                            .and_then(|item| item.item.track())
                        {
                            if data.library.contains_track(track) {
                                ctx.submit_command(
                                    track_remove::ASK
                                        .with(track_remove::TrackRemoval::Library(track.clone())),
                                );
                            } else {
                                ctx.submit_command(library::SAVE_TRACK.with(track.clone()));
                            }
                        }
                    }
                    PREVIOUS => ctx.submit_command(cmd::PLAY_PREVIOUS.to(cmd::WIDGET_PLAYBACK)),
                    PLAY_PAUSE => {
                        let selector = if data.playback.state == PlaybackState::Playing {
                            cmd::PLAY_PAUSE
                        } else {
                            cmd::PLAY_RESUME
                        };
                        ctx.submit_command(selector.to(cmd::WIDGET_PLAYBACK));
                    }
                    NEXT => ctx.submit_command(cmd::PLAY_NEXT.to(cmd::WIDGET_PLAYBACK)),
                    DJ if !data.starting_dj && !data.changing_dj_mix => {
                        let selector = if data.spotify_dj_active {
                            cmd::CHANGE_SPOTIFY_DJ_MIX
                        } else {
                            cmd::PLAY_SPOTIFY_DJ
                        };
                        ctx.submit_command(selector.to(cmd::WIDGET_PLAYBACK));
                    }
                    _ => {}
                }
                ctx.set_handled();
                return;
            }
            _ => {}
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
        self.refresh(data, false);
        child.update(ctx, old, data, env);
    }
}

impl TaskbarControls {
    fn refresh(&mut self, data: &AppState, taskbar_recreated: bool) {
        let Some(native) = &mut self.native else {
            return;
        };
        let item = data.playback.now_playing.as_ref();
        let track = item
            .and_then(|item| item.item.track())
            .filter(|_| !data.playback.dj_speaking);
        let status = ButtonStatus {
            transport: item.is_some() || data.playback.dj_speaking,
            playing: data.playback.state == PlaybackState::Playing,
            save: track.is_some() && data.library.saved_tracks.is_resolved(),
            saved: track.is_some_and(|track| data.library.contains_track(track)),
            dj_active: data.spotify_dj_active,
            dj_enabled: !data.starting_dj && !data.changing_dj_mix,
        };
        native.sync(status, taskbar_recreated);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ButtonStatus {
    transport: bool,
    playing: bool,
    save: bool,
    saved: bool,
    dj_active: bool,
    dj_enabled: bool,
}

struct NativeTaskbar {
    hwnd: HWND,
    client: ITaskbarList3,
    _apartment: ComApartment,
    _callback: Box<Callback>,
    applied: Option<ButtonStatus>,
}

struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct Callback {
    sink: ExtEventSink,
    taskbar_created: u32,
}

impl NativeTaskbar {
    fn new(hwnd: HWND, sink: ExtEventSink) -> Option<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().ok()?;
            let apartment = ComApartment;
            let client: ITaskbarList3 =
                CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok()?;
            client.HrInit().ok()?;
            let callback = Box::new(Callback {
                sink,
                taskbar_created: RegisterWindowMessageW(w!("TaskbarButtonCreated")),
            });
            if !SetWindowSubclass(
                hwnd,
                Some(subclass),
                SUBCLASS,
                &*callback as *const Callback as usize,
            )
            .as_bool()
            {
                return None;
            }
            Some(Self {
                hwnd,
                client,
                _apartment: apartment,
                _callback: callback,
                applied: None,
            })
        }
    }

    fn sync(&mut self, status: ButtonStatus, taskbar_recreated: bool) {
        if self.applied == Some(status) && !taskbar_recreated {
            return;
        }
        let save_tip = if status.saved {
            "Удалить из любимых"
        } else {
            "В любимые"
        };
        let play_tip = if status.playing {
            "Пауза"
        } else {
            "Воспроизвести"
        };
        let dj_tip = if status.dj_active {
            "Сменить подборку DJ"
        } else {
            "Запустить Spotify DJ"
        };
        let buttons = [
            button(
                SAVE,
                save_tip,
                status.save,
                icon(if status.saved {
                    Mark::Check
                } else {
                    Mark::Plus
                }),
            ),
            button(
                PREVIOUS,
                "Предыдущий трек",
                status.transport,
                icon(Mark::Previous),
            ),
            button(
                PLAY_PAUSE,
                play_tip,
                status.transport,
                icon(if status.playing {
                    Mark::Pause
                } else {
                    Mark::Play
                }),
            ),
            button(NEXT, "Следующий трек", status.transport, icon(Mark::Next)),
            button(DJ, dj_tip, status.dj_enabled, icon(Mark::Dj)),
        ];
        let result = unsafe {
            let result = if self.applied.is_none() || taskbar_recreated {
                self.client
                    .ThumbBarAddButtons(self.hwnd, &buttons)
                    .or_else(|_| self.client.ThumbBarUpdateButtons(self.hwnd, &buttons))
            } else {
                self.client.ThumbBarUpdateButtons(self.hwnd, &buttons)
            };
            for entry in buttons {
                if !entry.hIcon.is_invalid() {
                    let _ = DestroyIcon(entry.hIcon);
                }
            }
            result
        };
        self.applied = result.ok().map(|_| status);
    }
}

impl Drop for NativeTaskbar {
    fn drop(&mut self) {
        unsafe {
            let _ = RemoveWindowSubclass(self.hwnd, Some(subclass), SUBCLASS);
        }
    }
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    let callback = unsafe { &*(data as *const Callback) };
    if msg == callback.taskbar_created && msg != 0 {
        let _ = callback.sink.submit_command(REFRESH, (), Target::Global);
    } else if msg == WM_COMMAND && ((wparam.0 >> 16) & 0xffff) as u32 == THBN_CLICKED {
        let _ = callback
            .sink
            .submit_command(CLICK, (wparam.0 & 0xffff) as u32, Target::Global);
        return LRESULT(0);
    } else if msg == WM_NCDESTROY {
        let _ = unsafe { RemoveWindowSubclass(hwnd, Some(subclass), id) };
    }
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

fn button(id: u32, tip: &str, enabled: bool, icon: HICON) -> THUMBBUTTON {
    let mut button = THUMBBUTTON {
        dwMask: THB_ICON | THB_FLAGS | THB_TOOLTIP,
        iId: id,
        hIcon: icon,
        dwFlags: if enabled { THBF_ENABLED } else { THBF_DISABLED },
        ..Default::default()
    };
    for (out, ch) in button.szTip.iter_mut().zip(tip.encode_utf16()) {
        *out = ch;
    }
    button
}

#[derive(Clone, Copy)]
enum Mark {
    Plus,
    Check,
    Previous,
    Next,
    Play,
    Pause,
    Dj,
}

fn icon(mark: Mark) -> HICON {
    // A one-bit AND mask and an opaque BGRA glyph make a small native icon.
    let mut mask = [0xffu8; 32];
    let mut pixels = [0u8; 16 * 16 * 4];
    for y in 0i32..16 {
        for x in 0i32..16 {
            let triangle = |x: i32| (4..=12).contains(&x) && (y - 7).abs() <= (12 - x) / 2;
            let pair = |x: i32| triangle(x) || ((12..=13).contains(&x) && (3..=11).contains(&y));
            let visible = match mark {
                Mark::Plus => {
                    ((7..=8).contains(&x) && (3..=12).contains(&y))
                        || ((7..=8).contains(&y) && (3..=12).contains(&x))
                }
                Mark::Check => {
                    ((3..=7).contains(&x) && (y - x - 4).abs() <= 1)
                        || ((7..=13).contains(&x) && (y + x - 18).abs() <= 1)
                }
                Mark::Previous => pair(15 - x),
                Mark::Next => pair(x),
                Mark::Play => triangle(x),
                Mark::Pause => {
                    ((4..=6).contains(&x) || (9..=11).contains(&x)) && (3..=12).contains(&y)
                }
                Mark::Dj => {
                    let radius_squared = (2 * x - 15).pow(2) + (2 * y - 15).pow(2);
                    (120..=188).contains(&radius_squared)
                        || ((5..=6).contains(&x) && (7..=8).contains(&y))
                        || ((7..=8).contains(&x) && (5..=10).contains(&y))
                        || ((9..=10).contains(&x) && (6..=9).contains(&y))
                }
            };
            if visible {
                let (x, row) = (x as usize, (15 - y) as usize);
                mask[row * 2 + x / 8] &= !(0x80 >> (x % 8));
                let offset = (row * 16 + x) * 4;
                pixels[offset..offset + 4].copy_from_slice(&[0xff, 0xee, 0xf6, 0xff]);
            }
        }
    }
    unsafe { CreateIcon(None, 16, 16, 1, 32, mask.as_ptr(), pixels.as_ptr()).unwrap_or_default() }
}
