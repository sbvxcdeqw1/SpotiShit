use std::{
    cell::Cell,
    collections::HashSet,
    fs,
    io::{self, BufRead, BufReader, Read},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use crossbeam_channel::{
    at, bounded, select_biased, unbounded, Receiver, RecvTimeoutError, Sender,
};
use druid::{ExtEventSink, Selector, WidgetId};
use psst_core::item_id::{ItemId, ItemIdType};
use serde::Deserialize;

use crate::{
    data::{AlbumLink, ArtistLink, Config, Image, Track, TrackId},
    error::Error,
    webapi::WebApi,
    widget::remote_image,
};

#[cfg(windows)]
mod websocket;

pub const STATE: Selector<Option<Snapshot>> = Selector::new("soloist.state");
pub const ERROR: Selector<String> = Selector::new("soloist.error");
pub const DJ_MIX_FINISHED: Selector = Selector::new("soloist.dj-mix-finished");
const POLL: Duration = Duration::from_secs(1);
const SWITCH_POLL: Duration = Duration::from_millis(50);
const DJ_SKIP_CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(3);
const START_TIMEOUT: Duration = Duration::from_secs(12);
const NO_VOLUME_UPDATE: u8 = u8::MAX;
const DJ_CONTEXT: &str = "spotify:playlist:37i9dQZF1EYkqdzj48dyYq";

pub enum Request {
    Play {
        uri: String,
        context: Option<String>,
        sequence: Vec<String>,
        position_ms: Option<u64>,
        volume: u8,
    },
    PlayDj {
        volume: u8,
    },
    NextDjMix,
    Control(Vec<String>),
    SetVolume,
    Disable,
}

#[derive(Deserialize)]
pub struct Snapshot {
    pub status: String,
    pub is_active: bool,
    item: Option<Entity>,
    context: Option<Entity>,
    position: Option<Position>,
    volume: Option<u8>,
    available_actions: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct Position {
    position_ms: u64,
    timestamp_ms: u64,
    speed: f64,
}

#[derive(Deserialize)]
struct Entity {
    uri: Option<String>,
    #[serde(default)]
    decorations: Decorations,
}

#[derive(Default, Deserialize)]
struct Decorations {
    identity: Option<Identity>,
    visual_identity: Option<VisualIdentity>,
    parent: Option<Box<Related>>,
    #[serde(default)]
    creators: Vec<Related>,
    playback: Option<DurationInfo>,
}

#[derive(Deserialize)]
struct Identity {
    name: Option<String>,
}
#[derive(Deserialize)]
struct Related {
    entity: Entity,
}
#[derive(Deserialize)]
struct DurationInfo {
    duration_ms: Option<u64>,
}
#[derive(Deserialize)]
struct VisualIdentity {
    #[serde(default)]
    cover: Vec<Cover>,
}
#[derive(Deserialize)]
struct Cover {
    url: String,
    size: Option<String>,
}

impl Snapshot {
    pub fn matches_play(&self, id: ItemId, context: Option<&str>) -> bool {
        self.is_active
            && self.status == "playing"
            && (self.track_id() == Some(id)
                || context.is_some_and(|uri| {
                    self.track_id().is_some() && self.context_uri() == Some(uri)
                }))
    }

    fn context_uri(&self) -> Option<&str> {
        self.context.as_ref()?.uri.as_deref()
    }

    fn item_uri(&self) -> Option<&str> {
        self.item.as_ref()?.uri.as_deref()
    }

    fn can_skip_next(&self) -> bool {
        self.available_actions
            .as_ref()
            .is_some_and(|actions| actions.get("skip_next").is_some())
    }

    pub fn speed(&self) -> f64 {
        self.position
            .as_ref()
            .map_or(0.0, |position| position.speed.max(0.0))
    }

    pub fn track_id(&self) -> Option<ItemId> {
        let uri = self
            .item
            .as_ref()?
            .uri
            .as_deref()?
            .strip_prefix("spotify:track:")?;
        ItemId::from_base62(uri, ItemIdType::Track)
    }

    pub fn is_dj_speaking(&self) -> bool {
        self.is_dj_active()
            && self
                .item_uri()
                .is_some_and(|uri| uri.starts_with("spotify:media:"))
            && matches!(self.status.as_str(), "playing" | "paused")
    }

    pub fn is_dj_active(&self) -> bool {
        self.is_active && self.context_uri() == Some(DJ_CONTEXT)
    }

    pub fn volume(&self) -> Option<u8> {
        self.volume.filter(|volume| *volume <= 100)
    }

    pub fn duration(&self) -> Option<Duration> {
        self.item
            .as_ref()?
            .decorations
            .playback
            .as_ref()?
            .duration_ms
            .filter(|duration| *duration > 0)
            .map(Duration::from_millis)
    }

    pub fn position(&self) -> Duration {
        let Some(position) = &self.position else {
            return Duration::ZERO;
        };
        let live_ms = if self.status == "playing" {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            (now.saturating_sub(u128::from(position.timestamp_ms)) as f64 * position.speed.max(0.0))
                as u64
        } else {
            0
        };
        Duration::from_millis(position.position_ms.saturating_add(live_ms))
    }

    pub fn track(&self, id: ItemId) -> Option<Track> {
        let item = &self.item.as_ref()?.decorations;
        let name = item.identity.as_ref()?.name.as_deref()?;
        let album = item.parent.as_ref().and_then(|parent| {
            let id = parent
                .entity
                .uri
                .as_deref()?
                .strip_prefix("spotify:album:")?;
            let name = parent
                .entity
                .decorations
                .identity
                .as_ref()?
                .name
                .as_deref()?;
            Some(AlbumLink {
                id: id.into(),
                name: name.into(),
                images: images(item),
            })
        });
        let artists = item
            .creators
            .iter()
            .filter_map(|creator| {
                let id = creator
                    .entity
                    .uri
                    .as_deref()?
                    .strip_prefix("spotify:artist:")?;
                let name = creator
                    .entity
                    .decorations
                    .identity
                    .as_ref()?
                    .name
                    .as_deref()?;
                Some(ArtistLink::new(id.into(), name.into()))
            })
            .collect();
        Some(Track {
            id: TrackId(id),
            name: name.into(),
            album,
            artists,
            duration: Duration::from_millis(
                item.playback
                    .as_ref()
                    .and_then(|p| p.duration_ms)
                    .unwrap_or(0),
            ),
            disc_number: 0,
            track_number: 0,
            explicit: false,
            is_local: false,
            local_path: None,
            is_playable: Some(true),
            popularity: None,
            play_count: None,
            track_pos: 0,
            lyrics: None,
        })
    }
}

fn images(item: &Decorations) -> druid::im::Vector<Image> {
    let mut covers: Vec<_> = item
        .visual_identity
        .iter()
        .flat_map(|visual| &visual.cover)
        .filter(|cover| cover.url.starts_with("https://"))
        .map(|cover| {
            let side = match cover.size.as_deref() {
                Some("small") => 64,
                Some("large") => 480,
                Some("xlarge") => 640,
                _ => 300,
            };
            Image {
                url: cover.url.as_str().into(),
                width: Some(side),
                height: Some(side),
            }
        })
        .collect();
    covers.sort_by_key(|image| std::cmp::Reverse(image.width));
    covers.into_iter().collect()
}

#[derive(Clone)]
struct Installation {
    binary: PathBuf,
    script: PathBuf,
    data: PathBuf,
    managed_endpoint: Cell<Option<(u32, u16)>>,
}

impl Installation {
    fn find() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        let root = exe.parent()?;
        let binary = root.join("soloist").join("soloist.exe");
        let script = root.join("Start-Psst-Soloist.ps1");
        let data = Config::cache_dir()?.join("soloist");
        (binary.is_file()
            && (data.join("ws.port").is_file()
                || (script.is_file() && data.join("key.dpapi").is_file())))
        .then_some(Self {
            binary,
            script,
            data,
            managed_endpoint: Cell::new(None),
        })
    }

    fn endpoint(&self) -> Option<u16> {
        let port = fs::read_to_string(self.data.join("ws.port"))
            .ok()?
            .trim()
            .parse::<u16>()
            .ok()?;
        (port != 0).then_some(port)
    }

    fn ensure_started(&self) -> Result<u16, Error> {
        if let Some((pid, port)) = self.ready_endpoint() {
            if self.managed_endpoint.get() == Some((pid, port)) {
                return Ok(port);
            }
        }
        let mut command = hidden("powershell.exe");
        command
            .args(["-NoProfile", "-NonInteractive", "-File"])
            .arg(&self.script)
            .arg("-Background");
        #[cfg(windows)]
        command.arg("-OwnerJob").arg(process_job_name()?);
        execute(command, Duration::from_secs(12), false).map_err(|error| {
            Error::WebApi(format!("Could not start Spotify Soloist: {error}"))
        })?;
        let endpoint = self.ready_endpoint().ok_or_else(|| {
            Error::WebApi("Spotify Soloist did not open its local control port.".into())
        })?;
        self.managed_endpoint.set(Some(endpoint));
        Ok(endpoint.1)
    }

    fn ready_endpoint(&self) -> Option<(u32, u16)> {
        let port = self.endpoint()?;
        let pid = fs::read_to_string(self.data.join("soloist.pid"))
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()?;
        std::net::TcpStream::connect_timeout(
            &([127, 0, 0, 1], port).into(),
            Duration::from_millis(150),
        )
        .ok()?;
        Some((pid, port))
    }

    fn control(&self, port: u16, args: &[String], capture: bool) -> Result<Vec<u8>, Error> {
        let mut command = hidden(&self.binary);
        command
            .args(["ctl", "--ws", &format!("127.0.0.1:{port}")])
            .args(args);
        execute(command, Duration::from_secs(4), capture)
    }

    fn snapshot(&self, port: u16) -> Result<Snapshot, Error> {
        let bytes = self.control(port, &["now".into(), "--json".into()], true)?;
        Ok(serde_json::from_slice(&bytes)?)
    }
}

#[cfg(windows)]
pub(crate) fn process_job_name() -> Result<&'static str, Error> {
    windows_job::name()
}

#[cfg(windows)]
pub(crate) fn managed_process_ids() -> Vec<u32> {
    windows_job::process_ids()
}

#[cfg(windows)]
pub(crate) fn adopt_local_process(pid: u32, executable: &std::path::Path) -> Result<(), Error> {
    windows_job::adopt(pid, executable)
}

#[cfg(windows)]
mod windows_job {
    use std::{
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        path::Path,
        sync::OnceLock,
    };

    use windows::{
        core::{BOOL, HSTRING, PWSTR},
        Win32::{
            Foundation::HANDLE,
            System::{
                JobObjects::{
                    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
                    JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
                    QueryInformationJobObject, SetInformationJobObject,
                    JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                    JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                },
                Threading::{
                    GetCurrentProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
                    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
                },
            },
        },
    };

    use crate::error::Error;

    struct Job {
        name: String,
        // The lifetime of this handle is the lifetime of the GUI process.
        _handle: OwnedHandle,
    }

    pub fn name() -> Result<&'static str, Error> {
        Ok(&job()?.name)
    }

    pub fn process_ids() -> Vec<u32> {
        let Ok(job) = job() else { return Vec::new() };
        let handle = HANDLE(job._handle.as_raw_handle());
        let header_words = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList)
            / std::mem::size_of::<usize>();
        let mut capacity = 32;
        loop {
            let mut buffer = vec![0_usize; header_words + capacity];
            let result = unsafe {
                QueryInformationJobObject(
                    Some(handle),
                    JobObjectBasicProcessIdList,
                    buffer.as_mut_ptr().cast(),
                    std::mem::size_of_val(buffer.as_slice()) as u32,
                    None,
                )
            };
            let header = unsafe { &*buffer.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
            if result.is_ok() {
                let count = (header.NumberOfProcessIdsInList as usize).min(capacity);
                return buffer[header_words..header_words + count]
                    .iter()
                    .map(|&pid| pid as u32)
                    .collect();
            }
            let assigned = header.NumberOfAssignedProcesses as usize;
            if assigned <= capacity {
                return Vec::new();
            }
            capacity = assigned.next_power_of_two();
        }
    }

    fn job() -> Result<&'static Job, Error> {
        static OWNER: OnceLock<Result<Job, String>> = OnceLock::new();
        match OWNER.get_or_init(|| Job::create().map_err(|error| error.to_string())) {
            Ok(job) => Ok(job),
            Err(error) => Err(Error::WebApi(format!(
                "Could not manage Psst's background processes: {error}"
            ))),
        }
    }

    pub fn adopt(pid: u32, executable: &Path) -> Result<(), Error> {
        let job = HANDLE(job()?._handle.as_raw_handle());
        let attach = || -> windows::core::Result<()> {
            unsafe {
                let process = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA | PROCESS_TERMINATE,
                    false,
                    pid,
                )?;
                let _guard = OwnedHandle::from_raw_handle(process.0);
                let mut path = vec![0_u16; 32768];
                let mut size = path.len() as u32;
                QueryFullProcessImageNameW(
                    process,
                    PROCESS_NAME_WIN32,
                    PWSTR(path.as_mut_ptr()),
                    &mut size,
                )?;
                if !String::from_utf16_lossy(&path[..size as usize])
                    .eq_ignore_ascii_case(&executable.to_string_lossy())
                {
                    return Err(windows::core::Error::new(
                        windows::Win32::Foundation::E_INVALIDARG,
                        "Unexpected executable for Psst's proxy.",
                    ));
                }
                let mut member = BOOL(0);
                IsProcessInJob(process, Some(job), &mut member)?;
                if !member.as_bool() {
                    AssignProcessToJobObject(job, process)?;
                }
            }
            Ok(())
        };
        attach().map_err(|error| {
            Error::WebApi(format!(
                "Не удалось привязать процесс VLESS к Psst: {error}"
            ))
        })
    }

    impl Job {
        fn create() -> windows::core::Result<Self> {
            let name = format!(
                "Local\\PsstFast-{}-{:016x}",
                std::process::id(),
                rand::random::<u64>(),
            );
            let job = unsafe { CreateJobObjectW(None, &HSTRING::from(&name))? };
            let handle = unsafe { OwnedHandle::from_raw_handle(job.0) };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags =
                JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
            unsafe {
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    std::mem::size_of_val(&limits) as u32,
                )?;
                // Helpers inherit this job. The updater explicitly launches the
                // installer outside it so installation can continue after quit.
                AssignProcessToJobObject(job, GetCurrentProcess())?;
            }
            Ok(Self {
                name,
                _handle: handle,
            })
        }
    }
}

fn hidden(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command.stdin(Stdio::null()).stderr(Stdio::null());
    command
}

fn execute(mut command: Command, timeout: Duration, capture: bool) -> Result<Vec<u8>, Error> {
    command.stdout(if capture {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = command.spawn().map_err(Error::from)?;
    let reader = child.stdout.take().map(|stdout| {
        thread::spawn(move || {
            let mut bytes = Vec::new();
            stdout
                .take(1024 * 1024)
                .read_to_end(&mut bytes)
                .map(|_| bytes)
        })
    });
    #[cfg(windows)]
    let result: io::Result<_> = {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{
            Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::WaitForSingleObject,
        };
        match unsafe {
            WaitForSingleObject(
                HANDLE(child.as_raw_handle()),
                timeout.as_millis().min(u32::MAX as u128 - 1) as u32,
            )
        } {
            WAIT_OBJECT_0 => child.try_wait(),
            WAIT_TIMEOUT => Ok(None),
            _ => Err(io::Error::last_os_error()),
        }
    };
    #[cfg(not(windows))]
    let deadline = Instant::now() + timeout;
    #[cfg(not(windows))]
    let result: io::Result<_> = loop {
        match child.try_wait() {
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(25)),
            result => break result,
        }
    };
    match result {
        Ok(Some(status)) if status.success() => match reader {
            Some(reader) => reader
                .join()
                .map_err(|_| Error::WebApi("Could not read Soloist status.".into()))?
                .map_err(Error::from),
            None => Ok(Vec::new()),
        },
        Ok(Some(status)) => Err(Error::WebApi(format!(
            "Spotify Soloist exited with code {}.",
            status.code().unwrap_or(-1)
        ))),
        other => {
            let _ = child.kill();
            let _ = child.wait();
            match other {
                Err(error) => Err(Error::from(error)),
                _ => Err(Error::WebApi(
                    "Spotify Soloist did not respond.".into(),
                )),
            }
        }
    }
}

pub struct Client {
    send: Sender<Request>,
    volume: Arc<AtomicU8>,
    changing_mix: Arc<AtomicBool>,
}

impl Client {
    pub fn send(&self, request: Request) -> Result<(), crossbeam_channel::SendError<Request>> {
        self.send.send(request)
    }

    pub fn set_volume(&self, volume: u8) {
        if self.volume.swap(volume, Ordering::Relaxed) == NO_VOLUME_UPDATE {
            let _ = self.send(Request::SetVolume);
        }
    }

    pub fn next_dj_mix(&self) -> bool {
        if self.changing_mix.swap(true, Ordering::Relaxed) {
            return true;
        }
        if self.send(Request::NextDjMix).is_ok() {
            return true;
        }
        self.changing_mix.store(false, Ordering::Relaxed);
        false
    }
}

pub fn start(sink: ExtEventSink, target: WidgetId) -> Option<Client> {
    let installation = Installation::find()?;
    let (send, receive) = unbounded();
    let volume = Arc::new(AtomicU8::new(NO_VOLUME_UPDATE));
    let pending_volume = volume.clone();
    let changing_mix = Arc::new(AtomicBool::new(false));
    let worker_mix = changing_mix.clone();
    thread::spawn(move || {
        run(
            installation,
            receive,
            pending_volume,
            worker_mix,
            sink,
            target,
        )
    });
    Some(Client {
        send,
        volume,
        changing_mix,
    })
}

struct PlaybackEvents {
    port: u16,
    child: Child,
}

impl PlaybackEvents {
    fn start(installation: &Installation, port: u16, refresh: Sender<()>) -> io::Result<Self> {
        let mut child = hidden(&installation.binary)
            .args(["ctl", "--ws", &format!("127.0.0.1:{port}"), "trace"])
            .stdout(Stdio::piped())
            .spawn()?;
        if let Some(output) = child.stdout.take() {
            thread::spawn(move || {
                for line in BufReader::new(output).lines().map_while(Result::ok) {
                    let Some((_, event)) = line.split_once(' ') else {
                        continue;
                    };
                    let Ok(event) = serde_json::from_str::<serde_json::Value>(event) else {
                        continue;
                    };
                    if matches!(
                        event["type"].as_str(),
                        Some(
                            "auth_state"
                                | "playback_state"
                                | "playback_changed"
                                | "track_changed"
                                | "device_changed"
                                | "volume_changed"
                        )
                    ) {
                        let _ = refresh.try_send(());
                    }
                }
            });
        }
        Ok(Self { port, child })
    }
}

impl Drop for PlaybackEvents {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Deserialize)]
struct Upcoming {
    upcoming: Vec<QueueItem>,
}

#[derive(Deserialize)]
struct QueueItem {
    item: Entity,
    #[serde(default)]
    source: String,
}

struct DjConnection {
    #[cfg(windows)]
    socket: websocket::Connection,
    #[cfg(not(windows))]
    port: u16,
}

impl DjConnection {
    fn connect(port: u16) -> Result<Self, Error> {
        Ok(Self {
            #[cfg(windows)]
            socket: websocket::Connection::connect(port)?,
            #[cfg(not(windows))]
            port,
        })
    }

    fn snapshot(
        &mut self,
        _installation: &Installation,
        _deadline: Instant,
    ) -> Result<Snapshot, Error> {
        #[cfg(windows)]
        return self
            .socket
            .request("get_state", None, "playback_state", _deadline);
        #[cfg(not(windows))]
        _installation.snapshot(self.port)
    }

    fn initial_state(
        &mut self,
        _installation: &Installation,
        deadline: Instant,
    ) -> Result<Snapshot, Error> {
        #[cfg(windows)]
        return self.socket.initial_state(deadline);
        #[cfg(not(windows))]
        self.snapshot(_installation, deadline)
    }

    fn queue(
        &mut self,
        _installation: &Installation,
        _deadline: Instant,
    ) -> Result<Upcoming, Error> {
        #[cfg(windows)]
        return self
            .socket
            .request("get_queue", Some(("limit", 80)), "queue_changed", _deadline);
        #[cfg(not(windows))]
        {
            let bytes = _installation.control(
                self.port,
                &["queue".into(), "80".into(), "--json".into()],
                true,
            )?;
            Ok(serde_json::from_slice(&bytes)?)
        }
    }

    fn skip(&mut self, _installation: &Installation, _deadline: Instant) -> Result<(), Error> {
        #[cfg(windows)]
        {
            let _: serde_json::Value =
                self.socket
                    .request("skip_next", None, "command_result", _deadline)?;
            Ok(())
        }
        #[cfg(not(windows))]
        _installation
            .control(self.port, &["next".into()], false)
            .map(|_| ())
    }

    fn volume(
        &mut self,
        _installation: &Installation,
        volume: u8,
        _deadline: Instant,
    ) -> Result<(), Error> {
        #[cfg(windows)]
        {
            let _: serde_json::Value = self.socket.request(
                "set_volume",
                Some(("volume", volume)),
                "command_result",
                _deadline,
            )?;
            Ok(())
        }
        #[cfg(not(windows))]
        _installation
            .control(self.port, &["volume".into(), volume.to_string()], false)
            .map(|_| ())
    }
}

fn advance_dj_mix(installation: &Installation, port: u16) -> Result<Snapshot, Error> {
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut connection = DjConnection::connect(port)?;
    let mut state = connection.initial_state(installation, deadline)?;
    if !state.is_active || state.context_uri() != Some(DJ_CONTEXT) {
        return Err(Error::WebApi("Сначала запустите Spotify DJ.".into()));
    }
    let queue = connection.queue(installation, deadline)?;
    if queue.upcoming.iter().any(|entry| entry.source == "queue") {
        return Err(Error::WebApi(
            "В очереди есть треки, добавленные вручную. Смена подборки пропустила бы их.".into(),
        ));
    }
    let remaining = queue.upcoming.len();
    let original: HashSet<_> = queue
        .upcoming
        .iter()
        .filter_map(|entry| entry.item.uri.as_deref())
        .chain(state.item_uri())
        .map(str::to_owned)
        .collect();
    let restore_volume = state.volume.filter(|volume| *volume != 0);
    let result = (|| {
        if restore_volume.is_some() {
            let mute_deadline = Instant::now() + Duration::from_millis(650);
            connection.volume(installation, 0, mute_deadline)?;
            while state.volume != Some(0) {
                if Instant::now() >= mute_deadline {
                    return Err(Error::WebApi(
                        "Не удалось приглушить переход DJ.".into(),
                    ));
                }
                state = connection.snapshot(installation, mute_deadline)?;
                if state.volume != Some(0) {
                    thread::sleep(Duration::from_millis(15));
                }
            }
        }
        skip_to_dj_boundary(
            &mut connection,
            installation,
            port,
            state,
            remaining,
            &original,
            deadline,
        )
    })();
    if let Some(volume) = restore_volume {
        let restore_deadline = Instant::now() + Duration::from_secs(1);
        connection
            .volume(installation, volume, restore_deadline)
            .or_else(|_| {
                installation
                    .control(port, &["volume".into(), volume.to_string()], false)
                    .map(|_| ())
            })?;
    }
    result.map(|mut state| {
        if restore_volume.is_some() {
            state.volume = restore_volume;
        }
        state
    })
}

fn skip_to_dj_boundary(
    connection: &mut DjConnection,
    installation: &Installation,
    port: u16,
    mut state: Snapshot,
    remaining: usize,
    original: &HashSet<String>,
    deadline: Instant,
) -> Result<Snapshot, Error> {
    let new_track = |uri: &str| uri.starts_with("spotify:track:") && !original.contains(uri);
    for _ in 0..remaining + 2 {
        let previous = state.item_uri().map(str::to_owned);
        let step_deadline = deadline.min(Instant::now() + DJ_SKIP_CONFIRMATION_TIMEOUT);
        if Instant::now() >= step_deadline {
            break;
        }
        // The skip can take effect even if its acknowledgement never arrives.
        // Only a changed playback item authorizes sending another skip.
        let ack_deadline = step_deadline.min(Instant::now() + Duration::from_millis(850));
        let mut reconnect = connection.skip(installation, ack_deadline).is_err();
        loop {
            if Instant::now() >= step_deadline {
                return Err(Error::WebApi(
                    "Spotify не подтвердил переход. Дальнейшие пропуски остановлены.".into(),
                ));
            }
            if reconnect {
                if let Ok(fresh) = DjConnection::connect(port) {
                    *connection = fresh;
                }
            }
            state = match connection.snapshot(installation, step_deadline) {
                Ok(state) => {
                    reconnect = false;
                    state
                }
                Err(_) => {
                    reconnect = true;
                    thread::sleep(SWITCH_POLL);
                    continue;
                }
            };
            if !state.is_active || state.context_uri().is_some_and(|uri| uri != DJ_CONTEXT) {
                return Err(Error::WebApi(
                    "Spotify DJ переключился на другое устройство.".into(),
                ));
            }
            if state.context_uri().is_none() {
                thread::sleep(SWITCH_POLL);
                continue;
            }
            if let Some(uri) = state
                .item_uri()
                .filter(|uri| Some(*uri) != previous.as_deref())
            {
                if new_track(uri) {
                    return Ok(state);
                }
                if uri.starts_with("spotify:media:") {
                    let Ok(queue) = connection.queue(installation, step_deadline) else {
                        reconnect = true;
                        thread::sleep(SWITCH_POLL);
                        continue;
                    };
                    if queue
                        .upcoming
                        .iter()
                        .filter_map(|entry| entry.item.uri.as_deref())
                        .find(|uri| uri.starts_with("spotify:track:"))
                        .is_some_and(new_track)
                    {
                        return Ok(state);
                    }
                    if state.status != "buffering" {
                        break;
                    }
                } else if state.status != "buffering" || state.can_skip_next() {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
    Err(Error::WebApi(
        "Spotify не вернул следующую подборку вовремя.".into(),
    ))
}

fn prefetch_next_cover(
    installation: &Installation,
    port: u16,
    sink: &ExtEventSink,
) -> Result<(), Error> {
    let bytes = installation.control(port, &["queue".into(), "2".into(), "--json".into()], true)?;
    let queue: Upcoming = serde_json::from_slice(&bytes)?;
    for next in &queue.upcoming {
        let covers = images(&next.item.decorations);
        let player = Image::at_least_of_size(&covers, 56.0, 56.0);
        let lyrics = Image::at_least_of_size(&covers, 480.0, 480.0);
        for image in player
            .into_iter()
            .chain(lyrics.filter(|image| player.is_none_or(|cover| cover.url != image.url)))
        {
            let _ = sink.submit_command(
                remote_image::PREFETCH_DATA,
                image.url.clone(),
                druid::Target::Global,
            );
        }
    }
    Ok(())
}

enum PlayTarget {
    Track(ItemId, Option<String>),
    Dj,
}

struct Pending {
    target: PlayTarget,
    position_ms: Option<u64>,
    volume: u8,
    deadline: Instant,
}

impl PlayTarget {
    fn matches(&self, snapshot: &Snapshot) -> bool {
        match self {
            Self::Track(track, context) => snapshot.matches_play(*track, context.as_deref()),
            Self::Dj => {
                snapshot.is_active
                    && snapshot.status == "playing"
                    && snapshot.context_uri() == Some(DJ_CONTEXT)
            }
        }
    }

    fn timeout_message(&self) -> &'static str {
        match self {
            Self::Track(..) => "Soloist did not start the selected track in time.",
            Self::Dj => "Spotify DJ did not return a playable mix for Soloist.",
        }
    }
}

fn run(
    installation: Installation,
    receive: Receiver<Request>,
    pending_volume: Arc<AtomicU8>,
    changing_mix: Arc<AtomicBool>,
    sink: ExtEventSink,
    target: WidgetId,
) {
    let (prefetch, next_cover) = bounded(1);
    let cover_installation = installation.clone();
    let cover_sink = sink.clone();
    thread::spawn(move || {
        while let Ok(port) = next_cover.recv() {
            let _ = prefetch_next_cover(&cover_installation, port, &cover_sink);
        }
    });
    let mut port = installation.ensure_started().ok();
    let mut pending: Option<Pending> = None;
    let mut monitor = true;
    let mut next_poll = Instant::now();
    let mut last_track = None;
    let mut switch_until = None;
    let mut last_snapshot = None;
    let (refresh, events) = bounded(1);
    let mut trace: Option<PlaybackEvents> = None;
    loop {
        let timeout = at(next_poll);
        let request = select_biased! {
            recv(receive) -> request => request.map_err(|_| RecvTimeoutError::Disconnected),
            recv(events) -> _ => Err(RecvTimeoutError::Timeout),
            recv(timeout) -> _ => Err(RecvTimeoutError::Timeout),
        };
        let result = match request {
            Ok(Request::Play {
                uri,
                context,
                sequence,
                position_ms,
                volume,
            }) => {
                monitor = true;
                next_poll = Instant::now();
                pending = None;
                switch_until = None;
                installation.ensure_started().and_then(|current_port| {
                    port = Some(current_port);
                    let track = ItemId::from_base62(
                        uri.trim_start_matches("spotify:track:"),
                        ItemIdType::Track,
                    )
                    .ok_or_else(|| Error::WebApi("Invalid Spotify track URI.".into()))?;
                    // Send the selection to the already active local device so it
                    // can buffer its own next track. Restricted devices can still
                    // use the local single-track command.
                    let mut position_ms = position_ms;
                    let started_sequence = sequence.len() > 1
                        && installation
                            .snapshot(current_port)
                            .is_ok_and(|state| state.is_active)
                        && WebApi::global()
                            .play_soloist_sequence(&sequence, position_ms)
                            .unwrap_or_else(|error| {
                                log::debug!("Could not start the Soloist sequence: {error}");
                                false
                            });
                    if started_sequence {
                        position_ms = None;
                    } else {
                        installation.control(
                            current_port,
                            &["play".into(), context.as_ref().unwrap_or(&uri).clone()],
                            false,
                        )?;
                    }
                    pending = Some(Pending {
                        target: PlayTarget::Track(track, context),
                        position_ms,
                        volume,
                        deadline: Instant::now() + START_TIMEOUT,
                    });
                    Ok(())
                })
            }
            Ok(Request::SetVolume) => {
                let volume = pending_volume.swap(NO_VOLUME_UPDATE, Ordering::Relaxed);
                if let Some(start) = pending.as_mut() {
                    start.volume = volume;
                }
                if let Some(port) = port {
                    // A subsequent slider update replaces the pending value instead of queuing
                    // every intermediate position behind a slow device command.
                    let _ =
                        installation.control(port, &["volume".into(), volume.to_string()], false);
                }
                Ok(())
            }
            Ok(Request::PlayDj { volume }) => {
                monitor = true;
                next_poll = Instant::now();
                pending = None;
                switch_until = None;
                installation.ensure_started().and_then(|current_port| {
                    port = Some(current_port);
                    if !installation.snapshot(current_port)?.is_active {
                        installation.control(current_port, &["activate".into()], false)?;
                        let deadline = Instant::now() + Duration::from_secs(3);
                        while !installation.snapshot(current_port)?.is_active {
                            if Instant::now() >= deadline {
                                return Err(Error::WebApi(
                                    "Could not switch DJ playback to Soloist.".into(),
                                ));
                            }
                            thread::sleep(SWITCH_POLL);
                        }
                    }
                    installation.control(
                        current_port,
                        &["play".into(), DJ_CONTEXT.into()],
                        false,
                    )?;
                    pending = Some(Pending {
                        target: PlayTarget::Dj,
                        position_ms: None,
                        volume,
                        deadline: Instant::now() + START_TIMEOUT,
                    });
                    Ok(())
                })
            }
            Ok(Request::NextDjMix) => {
                let result = port
                    .ok_or_else(|| Error::WebApi("Сначала запустите Spotify DJ.".into()))
                    .and_then(|current_port| advance_dj_mix(&installation, current_port));
                let result = match result {
                    Ok(state) => {
                        last_snapshot = Some(Instant::now());
                        let _ = sink.submit_command(STATE, Some(state), target);
                        Ok(())
                    }
                    Err(error) => {
                        if let Some(state) = port.and_then(|port| installation.snapshot(port).ok()) {
                            last_snapshot = Some(Instant::now());
                            let _ = sink.submit_command(STATE, Some(state), target);
                        }
                        Err(error)
                    }
                };
                changing_mix.store(false, Ordering::Relaxed);
                let _ = sink.submit_command(DJ_MIX_FINISHED, (), target);
                next_poll = Instant::now();
                result
            }
            Ok(Request::Control(args)) => {
                if args
                    .first()
                    .is_some_and(|arg| matches!(arg.as_str(), "next" | "prev"))
                {
                    switch_until = Some(Instant::now() + Duration::from_secs(2));
                }
                if args
                    .first()
                    .is_some_and(|arg| matches!(arg.as_str(), "pause" | "next" | "prev"))
                {
                    pending = None;
                }
                next_poll = Instant::now();
                port.ok_or_else(|| Error::WebApi("Spotify Soloist is not running.".into()))
                    .and_then(|port| installation.control(port, &args, false).map(|_| ()))
            }
            Ok(Request::Disable) => {
                pending = None;
                monitor = false;
                last_snapshot = None;
                trace = None;
                let _ = sink.submit_command(STATE, None, target);
                if let Some(port) = port {
                    let _ = installation.control(port, &["pause".into()], false);
                }
                Ok(())
            }
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                next_poll = Instant::now()
                    + if pending.is_some() || switch_until.is_some_and(|end| Instant::now() < end) {
                        SWITCH_POLL
                    } else {
                        POLL
                    };
                if !monitor {
                    continue;
                }
                if let Some(port) = port {
                    if trace.as_mut().is_none_or(|trace| {
                        trace.port != port || !matches!(trace.child.try_wait(), Ok(None))
                    }) {
                        trace = PlaybackEvents::start(&installation, port, refresh.clone()).ok();
                    }
                    if let Ok(state) = installation.snapshot(port) {
                        let mut apply_volume = None;
                        if let Some(start) = pending.as_ref() {
                            if start.target.matches(&state) {
                                apply_volume = Some(start.volume)
                                    .filter(|volume| state.volume != Some(*volume));
                                if let Some(ms) = start.position_ms {
                                    let _ = installation.control(
                                        port,
                                        &["seek".into(), ms.to_string()],
                                        false,
                                    );
                                    if let Some(start) = pending.as_mut() {
                                        start.position_ms = None;
                                    }
                                    continue;
                                }
                                pending = None;
                            } else if Instant::now() < start.deadline {
                                if state.is_dj_speaking() {
                                    let _ = sink.submit_command(STATE, Some(state), target);
                                }
                                continue;
                            } else {
                                let message = start.target.timeout_message();
                                pending = None;
                                let _ = sink.submit_command(ERROR, message.to_string(), target);
                            }
                        }
                        let new_track = state.is_active.then(|| state.track_id()).flatten();
                        if let Some(id) = new_track.filter(|id| last_track != Some(*id)) {
                            last_track = Some(id);
                            switch_until = None;
                            let _ = prefetch.try_send(port);
                        }
                        last_snapshot = Some(Instant::now());
                        if sink.submit_command(STATE, Some(state), target).is_err() {
                            return;
                        }
                        if let Some(volume) = apply_volume {
                            let _ = installation.control(
                                port,
                                &["volume".into(), volume.to_string()],
                                false,
                            );
                        }
                        continue;
                    }
                }
                if last_snapshot.is_some_and(|since| since.elapsed() >= 3 * POLL) {
                    last_snapshot = None;
                    let _ = sink.submit_command(STATE, None, target);
                }
                if pending
                    .as_ref()
                    .is_some_and(|start| Instant::now() >= start.deadline)
                {
                    pending = None;
                    let _ = sink.submit_command(
                        ERROR,
                        String::from("Spotify Soloist stopped responding."),
                        target,
                    );
                }
                Ok(())
            }
        };
        if let Err(error) = result {
            if sink
                .submit_command(ERROR, error.to_string(), target)
                .is_err()
            {
                return;
            }
        }
    }
}
