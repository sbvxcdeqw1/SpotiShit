use std::{
    collections::{BTreeSet, HashMap},
    mem::size_of,
    os::windows::io::{FromRawHandle, OwnedHandle},
    time::{Duration, Instant},
};

use druid::{
    im::Vector,
    widget::{Controller, CrossAxisAlignment, Flex, Label, List, Scope, ScopeTransfer},
    Data, Env, Event, EventCtx, LifeCycle, LifeCycleCtx, TimerToken, Widget, WidgetExt,
};
use windows::{
    core::PWSTR,
    Win32::{
        Foundation::FILETIME,
        System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{
                GetActiveProcessorCount, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
                PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            },
        },
    },
};

use crate::{data::AppState, widget::Border};

use super::{theme, video};

const COMPONENTS: [&str; 5] = ["SpotiShit", "Soloist", "VLESS / Xray", "WebView2", "Прочие"];

#[derive(Clone, Data, Default)]
struct ResourceRow {
    name: &'static str,
    processes: usize,
    cpu: Option<f64>,
    working_set: Option<usize>,
}

type Rows = Vector<ResourceRow>;

struct LocalRows;

impl ScopeTransfer for LocalRows {
    type In = AppState;
    type State = Rows;

    fn read_input(&self, _: &mut Rows, _: &AppState) {}

    fn write_back_input(&self, _: &Rows, _: &mut AppState) {}
}

pub(super) fn widget() -> impl Widget<AppState> {
    let heading = table_row(
        Label::new("Компонент"),
        Label::new("Процессы"),
        Label::new("ЦП"),
        Label::new("ОЗУ"),
    )
    .background(theme::HERO_SURFACE)
    .rounded(8.0);
    let body = List::new(|| {
        table_row(
            Label::dynamic(|row: &ResourceRow, _| row.name.to_owned())
                .with_font(theme::UI_FONT_MEDIUM),
            Label::dynamic(|row: &ResourceRow, _| row.processes.to_string()),
            Label::dynamic(|row: &ResourceRow, _| {
                row.cpu
                    .map_or_else(|| "—".into(), |cpu| format!("{cpu:.1}%"))
            }),
            Label::dynamic(|row: &ResourceRow, _| {
                row.working_set.map_or_else(
                    || "—".into(),
                    |bytes| format!("{:.1} МиБ", bytes as f64 / (1024.0 * 1024.0)),
                )
            }),
        )
        .background(Border::Bottom.with_color(theme::GREY_500))
    });
    Scope::from_function(
        |_| Rows::new(),
        LocalRows,
        Flex::column()
            .cross_axis_alignment(CrossAxisAlignment::Fill)
            .with_child(heading)
            .with_child(body)
            .with_spacer(10.0)
            .with_child(
                Label::new("ОЗУ — рабочий набор. Обновляется раз в секунду.")
                    .with_text_color(theme::PLACEHOLDER_COLOR),
            )
            .controller(Sampler::default()),
    )
}

fn table_row<T: Data>(
    component: impl Widget<T> + 'static,
    processes: impl Widget<T> + 'static,
    cpu: impl Widget<T> + 'static,
    ram: impl Widget<T> + 'static,
) -> impl Widget<T> {
    Flex::row()
        .with_flex_child(component.align_left(), 1.0)
        .with_child(processes.align_right().fix_width(66.0))
        .with_child(cpu.align_right().fix_width(60.0))
        .with_child(ram.align_right().fix_width(88.0))
        .padding((8.0, 10.0))
}

#[derive(Default)]
struct Sampler {
    timer: Option<TimerToken>,
    previous: HashMap<u32, (u64, u64)>,
    sampled_at: Option<Instant>,
}

impl<W: Widget<Rows>> Controller<Rows, W> for Sampler {
    fn lifecycle(
        &mut self,
        child: &mut W,
        ctx: &mut LifeCycleCtx,
        event: &LifeCycle,
        data: &Rows,
        env: &Env,
    ) {
        if matches!(event, LifeCycle::WidgetAdded) {
            self.timer = Some(ctx.request_timer(Duration::ZERO));
        }
        child.lifecycle(ctx, event, data, env);
    }

    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut Rows,
        env: &Env,
    ) {
        if matches!(event, Event::Timer(timer) if Some(*timer) == self.timer) {
            *data = self.sample();
            self.timer = Some(ctx.request_timer(Duration::from_secs(1)));
            ctx.set_handled();
        }
        child.event(ctx, event, data, env);
    }
}

impl Sampler {
    fn sample(&mut self) -> Rows {
        let now = Instant::now();
        let elapsed = self
            .sampled_at
            .replace(now)
            .map(|then| (now - then).as_secs_f64());
        let cpu_count = unsafe { GetActiveProcessorCount(u16::MAX) }.max(1) as f64;
        let webview = video::process_ids();
        let own_pid = std::process::id();
        let pids: BTreeSet<_> = crate::soloist::managed_process_ids()
            .into_iter()
            .chain(webview.iter().copied())
            .chain([own_pid])
            .collect();
        let mut current = HashMap::with_capacity(pids.len());
        let mut rows = COMPONENTS.map(|name| ResourceRow {
            name,
            ..ResourceRow::default()
        });

        for pid in pids {
            let Ok(process) =
                (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
            else {
                continue;
            };
            let _guard = unsafe { OwnedHandle::from_raw_handle(process.0) };
            let mut path = [0_u16; 512];
            let mut len = path.len() as u32;
            let named = unsafe {
                QueryFullProcessImageNameW(
                    process,
                    PROCESS_NAME_WIN32,
                    PWSTR(path.as_mut_ptr()),
                    &mut len,
                )
            };
            let image = String::from_utf16_lossy(&path[..(len as usize).min(path.len())]);
            let name = std::path::Path::new(&image)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            let slot = if pid == own_pid {
                0
            } else if webview.contains(&pid) {
                3
            } else if named.is_err() {
                4
            } else {
                match name.to_ascii_lowercase().as_str() {
                    "soloist.exe" => 1,
                    "xray.exe" => 2,
                    "msedgewebview2.exe" => 3,
                    _ => 4,
                }
            };
            let row = &mut rows[slot];
            row.processes += 1;
            let memory_size = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let mut memory = PROCESS_MEMORY_COUNTERS {
                cb: memory_size,
                ..Default::default()
            };
            if unsafe { GetProcessMemoryInfo(process, &mut memory, memory_size) }.is_ok() {
                *row.working_set.get_or_insert(0) += memory.WorkingSetSize;
            }

            let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
            if unsafe {
                GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user)
            }
            .is_ok()
            {
                let identity = ticks(created);
                let total = ticks(kernel) + ticks(user);
                current.insert(pid, (identity, total));
                if let (Some(seconds), Some(&(previous_identity, previous_total))) =
                    (elapsed, self.previous.get(&pid))
                {
                    if previous_identity == identity && seconds > 0.0 {
                        *row.cpu.get_or_insert(0.0) += total.saturating_sub(previous_total) as f64
                            / (seconds * cpu_count * 100_000.0);
                    }
                }
            }
        }
        self.previous = current;
        rows.into_iter()
            .filter(|row| row.name != "Прочие" || row.processes > 0)
            .collect()
    }
}

fn ticks(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}
