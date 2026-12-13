#![cfg(target_os = "ios")]

use crossbeam_channel::Sender;
use psst_core::{
    audio::{normalize::NormalizationLevel, output::DefaultAudioOutput},
    cache::Cache,
    cdn::{Cdn, CdnHandle},
    connection::Credentials,
    error::Error,
    item_id::{ItemId, ItemIdType},
    player::{item::PlaybackItem, PlaybackConfig, Player, PlayerCommand, PlayerEvent},
    session::{SessionConfig, SessionService},
};
use serde_json::{json, Value};
use std::{
    ffi::{c_char, CStr, CString},
    path::PathBuf,
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

struct AudioEngine {
    session: SessionService,
    access_token: String,
    cdn: CdnHandle,
    sender: Sender<PlayerEvent>,
    snapshot: Arc<Mutex<Value>>,
    disconnected: Arc<AtomicBool>,
}

static ENGINE: Mutex<Option<AudioEngine>> = Mutex::new(None);

fn c_string(text: String) -> *mut c_char {
    CString::new(text).map_or(ptr::null_mut(), CString::into_raw)
}

fn session_config(token: &str) -> SessionConfig {
    SessionConfig {
        login_creds: Credentials::from_access_token(token.to_owned()),
        proxy_url: None,
    }
}

fn start_engine(token: &str, cache_path: PathBuf) -> Result<AudioEngine, String> {
    let session = SessionService::with_config(session_config(token));
    let snapshot = Arc::new(Mutex::new(json!({ "status": "stopped" })));
    let (ready, result) = crossbeam_channel::bounded(1);
    let worker_session = session.clone();
    let cdn = Cdn::new(session.clone(), None).map_err(|error| error.to_string())?;
    let worker_cdn = cdn.clone();
    let worker_snapshot = snapshot.clone();
    let disconnected = Arc::new(AtomicBool::new(false));
    let worker_disconnected = disconnected.clone();
    thread::Builder::new()
        .name("ios-spotify-player".into())
        .spawn(move || {
            let setup = (|| {
                let cache = Cache::new(cache_path)?;
                let output = DefaultAudioOutput::open()?;
                let player = Player::new(
                    worker_session,
                    worker_cdn,
                    cache,
                    PlaybackConfig::default(),
                    &output,
                );
                Ok::<_, Error>((output, player))
            })();
            let (_output, mut player) = match setup {
                Ok(pair) => pair,
                Err(error) => {
                    let _ = ready.send(Err(error.to_string()));
                    return;
                }
            };
            if ready.send(Ok(player.sender())).is_err() {
                return;
            }
            while let Some(event) = player.next_event() {
                let mut state = worker_snapshot.lock().unwrap();
                update_snapshot(&mut state, &event);
                drop(state);
                player.handle(event);
                if worker_disconnected.load(Ordering::Acquire) {
                    break;
                }
            }
        })
        .map_err(|error| error.to_string())?;
    let sender = result
        .recv_timeout(Duration::from_secs(8))
        .map_err(|error| error.to_string())??;
    Ok(AudioEngine {
        session,
        access_token: token.to_owned(),
        cdn,
        sender,
        snapshot,
        disconnected,
    })
}

fn update_snapshot(snapshot: &mut Value, event: &PlayerEvent) {
    use PlayerEvent::*;
    match event {
        Loading { item } => {
            *snapshot = json!({ "status": "loading", "track": item.item_id.to_base62() });
        }
        Playing { path, position }
        | Resuming { path, position }
        | Pausing { path, position }
        | Position { path, position, .. }
        | Blocked { path, position } => {
            let status = match event {
                Playing { .. } | Resuming { .. } => "playing",
                Pausing { .. } => "paused",
                Blocked { .. } => "loading",
                _ => snapshot["status"].as_str().unwrap_or("playing"),
            };
            *snapshot = json!({
                "status": status, "track": path.item_id.to_base62(),
                "position": position.as_secs_f64(), "duration": path.duration.as_secs_f64()
            });
        }
        LoadFailed { item, error } => {
            *snapshot = json!({
                "status": "error", "track": item.item_id.to_base62(),
                "error": error.to_string()
            });
        }
        Stopped if snapshot["status"] != "error" => *snapshot = json!({ "status": "stopped" }),
        _ => {}
    }
}

fn play(token: &str, tracks: &str, cache: &str) -> Result<(), String> {
    if token.is_empty() {
        return Err("Missing Spotify access token.".into());
    }
    let ids: Vec<String> = serde_json::from_str(tracks).map_err(|error| error.to_string())?;
    if ids.is_empty() || ids.len() > 1000 {
        return Err("Invalid playback queue.".into());
    }
    let items = ids
        .iter()
        .map(|id| {
            let item_id =
                ItemId::from_base62(id, ItemIdType::Track).ok_or("Invalid Spotify track ID.")?;
            Ok(PlaybackItem {
                item_id,
                norm_level: NormalizationLevel::Track,
            })
        })
        .collect::<Result<Vec<_>, &str>>()?;
    let mut slot = ENGINE.lock().unwrap();
    if slot.is_none() {
        *slot = Some(start_engine(token, PathBuf::from(cache))?);
    }
    let engine = slot.as_mut().unwrap();
    if engine.access_token != token {
        engine.session.update_config(session_config(token));
        engine.access_token = token.to_owned();
    }
    *engine.snapshot.lock().unwrap() = json!({ "status": "loading", "track": ids[0] });
    engine
        .sender
        .send(PlayerEvent::Command(PlayerCommand::LoadQueue {
            items,
            position: 0,
        }))
        .map_err(|_| "The Spotify player stopped responding.".into())
}

/// # Safety
/// The three arguments must be valid null-terminated UTF-8 strings for this call.
#[no_mangle]
pub unsafe extern "C" fn spotishit_ios_play(
    token: *const c_char,
    tracks_json: *const c_char,
    cache_directory: *const c_char,
) -> *mut c_char {
    if token.is_null() || tracks_json.is_null() || cache_directory.is_null() {
        return c_string("Missing playback parameters.".into());
    }
    let result = (|| {
        let token = unsafe { CStr::from_ptr(token) }
            .to_str()
            .map_err(|error| error.to_string())?;
        let tracks = unsafe { CStr::from_ptr(tracks_json) }
            .to_str()
            .map_err(|error| error.to_string())?;
        let cache = unsafe { CStr::from_ptr(cache_directory) }
            .to_str()
            .map_err(|error| error.to_string())?;
        play(token, tracks, cache)
    })();
    result.err().map_or(ptr::null_mut(), c_string)
}

#[no_mangle]
pub extern "C" fn spotishit_ios_control(action: i32, position_ms: u64) {
    let command = match action {
        0 => PlayerCommand::Pause,
        1 => PlayerCommand::Resume,
        2 => PlayerCommand::Next,
        3 => PlayerCommand::Previous,
        4 => PlayerCommand::Stop,
        5 => PlayerCommand::Seek {
            position: Duration::from_millis(position_ms),
        },
        _ => return,
    };
    if let Some(engine) = ENGINE.lock().unwrap().as_ref() {
        let _ = engine.sender.send(PlayerEvent::Command(command));
    }
}

#[no_mangle]
pub extern "C" fn spotishit_ios_state() -> *mut c_char {
    let slot = ENGINE.lock().unwrap();
    let state = slot
        .as_ref()
        .map(|engine| engine.snapshot.lock().unwrap().to_string());
    state.map_or(ptr::null_mut(), c_string)
}

/// # Safety
/// The track must be a valid null-terminated string for this call.
#[no_mangle]
pub unsafe extern "C" fn spotishit_ios_canvas_url(track: *const c_char) -> *mut c_char {
    if track.is_null() {
        return ptr::null_mut();
    }
    let Ok(track) = (unsafe { CStr::from_ptr(track) }).to_str() else {
        return ptr::null_mut();
    };
    let Some(id) = ItemId::from_base62(track, ItemIdType::Track) else {
        return ptr::null_mut();
    };
    let cdn = ENGINE
        .lock()
        .unwrap()
        .as_ref()
        .map(|engine| engine.cdn.clone());
    cdn.and_then(|cdn| cdn.canvas_preview_url(id).ok().flatten())
        .map_or(ptr::null_mut(), |url| c_string(url.to_string()))
}

#[no_mangle]
pub extern "C" fn spotishit_ios_disconnect() {
    let engine = ENGINE.lock().unwrap().take();
    if let Some(engine) = engine {
        engine.disconnected.store(true, Ordering::Release);
        let _ = engine
            .sender
            .send(PlayerEvent::Command(PlayerCommand::Stop));
        engine.session.shutdown();
    }
}

/// # Safety
/// The pointer must be null or a string returned by this library and still owned by the caller.
#[no_mangle]
pub unsafe extern "C" fn spotishit_ios_free(value: *mut c_char) {
    if !value.is_null() {
        drop(unsafe { CString::from_raw(value) });
    }
}
