use std::{
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crossbeam_channel::Sender;
use druid::{
    im::Vector,
    widget::{prelude::*, Controller},
    Code, ExtEventSink, KbKey, Selector, Target, TimerToken, WindowHandle,
};
use psst_core::{
    audio::{normalize::NormalizationLevel, output::DefaultAudioOutput},
    cache::Cache,
    cdn::Cdn,
    error::Error,
    item_id::{ItemId, ItemIdType},
    lastfm::LastFmClient,
    player::{item::PlaybackItem, PlaybackConfig, Player, PlayerCommand, PlayerEvent},
    session::SessionService,
};
use rustfm_scrobble::Scrobbler;
use souvlaki::{
    MediaControlEvent, MediaControls, MediaMetadata, MediaPlayback, MediaPosition, PlatformConfig,
};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{
    cmd,
    data::{
        AppState, Config, Playable, Playback, PlaybackOrigin, PlaybackState, QueueBehavior,
        QueueEntry, TrackId,
    },
    soloist::{self, Request, Snapshot},
    widget::remote_image,
};

const LOCAL_PLAYER_READY: Selector<Result<Sender<PlayerEvent>, String>> =
    Selector::new("app.local-player-ready");
const SOLOIST_SEQUENCE_SIZE: usize = 50;

fn soloist_sequence(data: &AppState, from: usize, first: ItemId) -> Vec<String> {
    let mut tracks = data
        .playback
        .queue
        .iter()
        .skip(from)
        .filter(|entry| !data.common_ctx.is_unplayable(&entry.item))
        .map(|entry| entry.item.track().filter(|track| !track.is_local));
    if tracks.next().flatten().map(|track| track.id.0) != Some(first) {
        return Vec::new();
    }
    first
        .to_uri()
        .into_iter()
        .chain(tracks.map_while(|track| track?.id.0.to_uri()))
        .take(SOLOIST_SEQUENCE_SIZE)
        .collect()
}

pub struct PlaybackController {
    sender: Option<Sender<PlayerEvent>>,
    thread: Option<JoinHandle<()>>,
    pending_local_play: Option<usize>,
    media_controls: Option<MediaControls>,
    has_scrobbled: bool,
    scrobbler: Option<Scrobbler>,
    startup: bool,
    restored: bool,
    resume_at: Option<(ItemId, Duration)>,
    soloist: Option<soloist::Client>,
    soloist_selected: bool,
    observe_soloist: bool,
    awaiting_soloist: Option<(ItemId, Option<String>)>,
    soloist_clock: Option<(Instant, Duration, f64)>,
    pending_seek: Option<(ItemId, Duration, Instant)>,
    pending_soloist_volume: Option<(u8, Instant)>,
    received_soloist_volume: Option<f64>,
    progress_timer: Option<TimerToken>,
    dj_mix_settle_timer: Option<TimerToken>,
    ordered_position: Option<usize>,
}
fn init_scrobbler_instance(data: &AppState) -> Option<Scrobbler> {
    if data.config.lastfm_enable {
        if let (Some(api_key), Some(api_secret), Some(session_key)) = (
            data.config.lastfm_api_key.as_deref(),
            data.config.lastfm_api_secret.as_deref(),
            data.config.lastfm_session_key.as_deref(),
        ) {
            match LastFmClient::create_scrobbler(Some(api_key), Some(api_secret), Some(session_key))
            {
                Ok(scr) => {
                    log::info!("Last.fm Scrobbler instance created/updated.");
                    return Some(scr);
                }
                Err(e) => {
                    log::warn!("Failed to create/update Last.fm Scrobbler instance: {e}");
                }
            }
        } else {
            log::info!("Last.fm credentials incomplete or removed, clearing Scrobbler instance.");
        }
    } else {
        log::info!("Last.fm scrobbling is disabled, clearing Scrobbler instance.");
    }
    None
}

impl PlaybackController {
    pub fn new() -> Self {
        Self {
            sender: None,
            thread: None,
            pending_local_play: None,
            media_controls: None,
            has_scrobbled: false,
            scrobbler: None,
            startup: true,
            restored: false,
            resume_at: None,
            soloist: None,
            soloist_selected: false,
            observe_soloist: true,
            awaiting_soloist: None,
            soloist_clock: None,
            pending_seek: None,
            pending_soloist_volume: None,
            received_soloist_volume: None,
            progress_timer: None,
            dj_mix_settle_timer: None,
            ordered_position: None,
        }
    }

    fn open_audio_output_and_start_threads(
        &mut self,
        session: SessionService,
        config: PlaybackConfig,
        event_sink: ExtEventSink,
        widget_id: WidgetId,
    ) {
        self.thread = Some(thread::spawn(move || {
            let result = (|| {
                let output = DefaultAudioOutput::open().map_err(|error| error.to_string())?;
                let cache_dir = Config::cache_dir().ok_or("Недоступен каталог кэша.")?;
                let cache = Cache::new(cache_dir).map_err(|error| error.to_string())?;
                let cdn = Cdn::new(session.clone(), Config::proxy().as_deref())
                    .map_err(|error| error.to_string())?;
                let player = Player::new(session, cdn, cache, config, &output);
                Ok::<_, String>((output, player))
            })();
            match result {
                Ok((_output, player)) => {
                    if event_sink
                        .submit_command(LOCAL_PLAYER_READY, Ok(player.sender()), widget_id)
                        .is_ok()
                    {
                        Self::service_events(player, event_sink, widget_id);
                    }
                }
                Err(error) => {
                    let _ = event_sink.submit_command(LOCAL_PLAYER_READY, Err(error), widget_id);
                }
            }
        }));
    }

    fn service_events(mut player: Player, event_sink: ExtEventSink, widget_id: WidgetId) {
        while let Some(event) = player.next_event() {
            // Forward events that affect the UI state to the UI thread.
            match &event {
                PlayerEvent::Loading { item } => {
                    event_sink
                        .submit_command(cmd::PLAYBACK_LOADING, item.item_id, widget_id)
                        .unwrap();
                }
                PlayerEvent::Playing { path, position } => {
                    let progress = position.to_owned();
                    event_sink
                        .submit_command(cmd::PLAYBACK_PLAYING, (path.item_id, progress), widget_id)
                        .unwrap();
                }
                PlayerEvent::Pausing { .. } => {
                    event_sink
                        .submit_command(cmd::PLAYBACK_PAUSING, (), widget_id)
                        .unwrap();
                }
                PlayerEvent::Resuming { .. } => {
                    event_sink
                        .submit_command(cmd::PLAYBACK_RESUMING, (), widget_id)
                        .unwrap();
                }
                PlayerEvent::Position { position, .. } => {
                    let progress = position.to_owned();
                    event_sink
                        .submit_command(cmd::PLAYBACK_PROGRESS, progress, widget_id)
                        .unwrap();
                }
                PlayerEvent::Blocked { .. } => {
                    event_sink
                        .submit_command(cmd::PLAYBACK_BLOCKED, (), widget_id)
                        .unwrap();
                }
                PlayerEvent::Stopped => {
                    event_sink
                        .submit_command(cmd::PLAYBACK_STOPPED, (), widget_id)
                        .unwrap();
                }
                PlayerEvent::LoadFailed { item, error: err } => {
                    // No audio file, retrying will not help.
                    if matches!(err, Error::MediaFileNotFound) {
                        event_sink
                            .submit_command(cmd::PLAYBACK_UNPLAYABLE, item.item_id, widget_id)
                            .unwrap();
                    }
                    if matches!(err, Error::AudioKeyRejected) {
                        let _ = event_sink.submit_command(
                            cmd::SPOTIFY_KEY_REJECTED,
                            item.item_id,
                            widget_id,
                        );
                    } else {
                        let message = if matches!(err, Error::PlaybackLoadTimeout) {
                            "Loading timed out. Select another track or try again.".to_string()
                        } else {
                            format!("Could not start playback: {err}")
                        };
                        let _ = event_sink.submit_command(
                            cmd::PLAYBACK_LOAD_FAILED,
                            message,
                            widget_id,
                        );
                    }
                }
                _ => {}
            }

            // Let the player react to its internal events.
            player.handle(event);
        }
    }

    fn create_media_controls(
        sender: Sender<PlayerEvent>,
        #[allow(unused_variables)] window: &WindowHandle,
    ) -> Result<MediaControls, souvlaki::Error> {
        let hwnd = {
            #[cfg(target_os = "windows")]
            {
                use raw_window_handle::{HasRawWindowHandle, RawWindowHandle};
                let handle = match window.raw_window_handle() {
                    RawWindowHandle::Win32(h) => h,
                    _ => unreachable!(),
                };
                Some(handle.hwnd)
            }
            #[cfg(not(target_os = "windows"))]
            None
        };

        let mut media_controls = MediaControls::new(PlatformConfig {
            dbus_name: format!("com.jpochyla.psst.{}", random_lowercase_string(8)).as_str(),
            display_name: "Psst",
            hwnd,
        })?;

        media_controls.attach(move |event| {
            Self::handle_media_control_event(event, &sender);
        })?;

        Ok(media_controls)
    }

    fn handle_media_control_event(event: MediaControlEvent, sender: &Sender<PlayerEvent>) {
        let cmd = match event {
            MediaControlEvent::Play => PlayerEvent::Command(PlayerCommand::Resume),
            MediaControlEvent::Pause => PlayerEvent::Command(PlayerCommand::Pause),
            MediaControlEvent::Toggle => PlayerEvent::Command(PlayerCommand::PauseOrResume),
            MediaControlEvent::Next => PlayerEvent::Command(PlayerCommand::Next),
            MediaControlEvent::Previous => PlayerEvent::Command(PlayerCommand::Previous),
            MediaControlEvent::SetPosition(MediaPosition(duration)) => {
                PlayerEvent::Command(PlayerCommand::Seek { position: duration })
            }
            _ => {
                return;
            }
        };
        sender.send(cmd).unwrap();
    }

    fn update_media_control_playback(&mut self, playback: &Playback) {
        if let Some(media_controls) = self.media_controls.as_mut() {
            let progress = playback
                .now_playing
                .as_ref()
                .map(|now_playing| MediaPosition(now_playing.progress));
            media_controls
                .set_playback(match playback.state {
                    PlaybackState::Loading | PlaybackState::Stopped => MediaPlayback::Stopped,
                    PlaybackState::Playing => MediaPlayback::Playing { progress },
                    PlaybackState::Paused => MediaPlayback::Paused { progress },
                })
                .unwrap_or_default();
        }
    }

    fn update_media_control_metadata(&mut self, playback: &Playback) {
        if let Some(media_controls) = self.media_controls.as_mut() {
            let title = playback.now_playing.as_ref().map(|p| p.item.name().clone());
            let album = playback
                .now_playing
                .as_ref()
                .and_then(|p| p.item.track())
                .map(|t| t.album_name());
            let artist = playback
                .now_playing
                .as_ref()
                .and_then(|p| p.item.track())
                .map(|t| t.artist_name());
            let duration = playback.now_playing.as_ref().map(|p| p.item.duration());
            let cover_url = playback
                .now_playing
                .as_ref()
                .and_then(|p| p.cover_image_url(512.0, 512.0));
            media_controls
                .set_metadata(MediaMetadata {
                    title: title.as_deref(),
                    album: album.as_deref(),
                    artist: artist.as_deref(),
                    duration,
                    cover_url,
                })
                .unwrap();
        }
    }

    fn send(&mut self, event: PlayerEvent) {
        if let Some(s) = &self.sender {
            s.send(event)
                .map_err(|e| log::error!("error sending message: {e:?}"))
                .ok();
        }
    }

    fn report_now_playing(&mut self, playback: &Playback) {
        if let Some(now_playing) = playback.now_playing.as_ref() {
            if let Playable::Track(track) = &now_playing.item {
                if let Some(scrobbler) = &self.scrobbler {
                    let artist = track.artist_name();
                    let title = track.name.clone();
                    let album = track.album.clone();

                    if let Err(e) = LastFmClient::now_playing_song(
                        scrobbler,
                        artist.as_ref(),
                        title.as_ref(),
                        album.as_ref().map(|a| a.name.as_ref()),
                    ) {
                        log::warn!("failed to report 'Now Playing' to Last.fm: {e}");
                    } else {
                        log::info!("reported 'Now Playing' to Last.fm: {artist} - {title}");
                    }
                } else {
                    log::debug!("Last.fm not configured, skipping now_playing report.");
                }
            }
        }
    }

    fn report_scrobble(&mut self, playback: &Playback) {
        if let Some(now_playing) = playback.now_playing.as_ref() {
            if let Playable::Track(track) = &now_playing.item {
                if now_playing.progress >= track.duration / 2 && !self.has_scrobbled {
                    if let Some(scrobbler) = &self.scrobbler {
                        let artist = track.artist_name();
                        let title = track.name.clone();
                        let album = track.album.clone();

                        if let Err(e) = LastFmClient::scrobble_song(
                            scrobbler,
                            artist.as_ref(),
                            title.as_ref(),
                            album.as_ref().map(|a| a.name.as_ref()),
                        ) {
                            log::warn!("failed to scrobble track to Last.fm: {e}");
                        } else {
                            log::info!("scrobbled track to Last.fm: {artist} - {title}");
                            self.has_scrobbled = true;
                        }
                    } else {
                        log::debug!("Last.fm not configured, skipping scrobble.");
                    }
                }
            }
        }
    }

    fn play(&mut self, items: &Vector<QueueEntry>, position: usize) -> bool {
        if self.sender.is_none()
            && self
                .thread
                .as_ref()
                .is_some_and(|thread| !thread.is_finished())
        {
            self.pending_local_play = Some(position);
            return true;
        }
        let playback_items = items.iter().map(|queued| PlaybackItem {
            item_id: queued.item.id(),
            norm_level: match queued.origin {
                PlaybackOrigin::Album(_) => NormalizationLevel::Album,
                _ => NormalizationLevel::Track,
            },
        });
        let playback_items_vec: Vec<PlaybackItem> = playback_items.collect();

        // Make sure position is within bounds
        let position = if position >= playback_items_vec.len() {
            0
        } else {
            position
        };

        self.sender.as_ref().is_some_and(|sender| {
            sender
                .send(PlayerEvent::Command(PlayerCommand::LoadQueue {
                    items: playback_items_vec,
                    position,
                }))
                .is_ok()
        })
    }

    fn control_soloist(&self, args: &[&str]) {
        if let Some(soloist) = &self.soloist {
            let _ = soloist.send(Request::Control(
                args.iter().map(|arg| (*arg).into()).collect(),
            ));
        }
    }

    fn start_soloist_track(
        &mut self,
        data: &mut AppState,
        entry: QueueEntry,
        position: Option<Duration>,
        context: Option<String>,
        ordered_from: Option<usize>,
    ) -> bool {
        let id = entry.item.id();
        let (Some(worker), ItemIdType::Track, Some(uri)) = (&self.soloist, id.id_type, id.to_uri())
        else {
            return false;
        };
        let volume = (data.playback.volume.clamp(0.0, 1.0) * 100.0).round() as u8;
        let sequence = ordered_from
            .filter(|_| context.is_none())
            .map(|from| soloist_sequence(data, from, id))
            .unwrap_or_default();
        if worker
            .send(Request::Play {
                uri,
                context: context.clone(),
                sequence,
                position_ms: position.map(|pos| pos.as_millis() as u64),
                volume,
            })
            .is_err()
        {
            return false;
        }
        if !self.soloist_selected && data.playback.state != PlaybackState::Stopped {
            self.send(PlayerEvent::Command(PlayerCommand::Stop));
        }
        self.observe_soloist = true;
        self.pending_local_play = None;
        self.soloist_selected = true;
        self.awaiting_soloist = Some((id, context));
        self.pending_soloist_volume = Some((volume, Instant::now() + Duration::from_secs(2)));
        self.soloist_clock = None;
        self.pending_seek = None;
        self.restored = false;
        data.loading_playback(entry.item, entry.origin);
        true
    }

    fn update_soloist(&mut self, ctx: &mut EventCtx, data: &mut AppState, state: &Snapshot) {
        if !self.observe_soloist {
            return;
        }
        data.playback.dj_speaking = state.is_dj_speaking();
        if data.playback.dj_speaking {
            self.soloist_selected = true;
            self.soloist_clock = None;
            data.playback.state = if state.status == "paused" {
                PlaybackState::Paused
            } else {
                PlaybackState::Playing
            };
            return;
        }
        if let Some((id, context)) = &self.awaiting_soloist {
            if !state.matches_play(*id, context.as_deref()) {
                return;
            }
            self.awaiting_soloist = None;
        }
        if let Some((id, position, requested)) = self.pending_seek {
            let age = requested.elapsed();
            if age < Duration::from_secs(2)
                && state.is_active
                && (state.track_id() != Some(id)
                    || state.position().abs_diff(position) > age + Duration::from_millis(450))
            {
                return;
            }
            self.pending_seek = None;
        }
        if self.ordered_position.is_some() && self.soloist_selected && state.is_active {
            if let Some(playing) = &data.playback.now_playing {
                let reported_id = state.track_id();
                let changed = reported_id.is_some_and(|id| id != playing.item.id());
                let ended = matches!(state.status.as_str(), "stopped" | "idle");
                if changed || ended {
                    let duration = data.playback.duration();
                    let end_window = Duration::from_secs(3).min(duration / 3);
                    let near_end = !duration.is_zero()
                        && duration.saturating_sub(playing.progress) <= end_window;
                    let expected = self.next_ordered_position(data).filter(|&index| {
                        changed
                            && !ended
                            && matches!(state.status.as_str(), "playing" | "buffering")
                            && data.playback.queue.get(index).map(|entry| entry.item.id())
                                == reported_id
                    });
                    if let Some(next) = expected {
                        // Soloist already started the intended next track.
                        self.ordered_position = Some(next);
                    } else if data.playback.state == PlaybackState::Playing && near_end {
                        self.advance_ordered(data);
                        return;
                    } else if changed && state.status == "buffering" {
                        return;
                    } else if changed {
                        // An early engine change is not the end of our ordered queue.
                        self.ordered_position = None;
                    }
                }
            }
        }
        if !state.is_active || matches!(state.status.as_str(), "stopped" | "idle") {
            self.soloist_clock = None;
            if self.soloist_selected && data.playback.state == PlaybackState::Playing {
                data.save_playback();
                data.pause_playback();
                self.restored = true;
                self.update_media_control_playback(&data.playback);
            }
            return;
        }
        if !matches!(state.status.as_str(), "playing" | "paused" | "buffering") {
            self.soloist_clock = None;
            return;
        }
        let Some(id) = state.track_id() else {
            return;
        };
        self.soloist_selected = true;
        self.restored = false;
        let selected = data
            .playback
            .now_playing
            .as_ref()
            .is_some_and(|item| item.item.id() == id);
        let position = state.position();
        if !selected || data.playback.state == PlaybackState::Loading {
            let entry = data
                .queued_entry(id)
                .or_else(|| {
                    data.playback
                        .now_playing
                        .as_ref()
                        .filter(|item| item.item.id() == id)
                        .map(|item| QueueEntry {
                            item: item.item.clone(),
                            origin: item.origin.clone(),
                        })
                })
                .or_else(|| {
                    state.track(id).map(|track| QueueEntry {
                        origin: track
                            .album
                            .clone()
                            .map_or(PlaybackOrigin::Home, PlaybackOrigin::Album),
                        item: Playable::Track(Arc::new(track)),
                    })
                });
            let Some(entry) = entry else {
                return;
            };
            if state.status == "buffering" {
                self.soloist_clock = None;
                if !selected {
                    data.loading_playback(entry.item, entry.origin);
                    self.update_media_control_metadata(&data.playback);
                }
                return;
            }
            let position = position.min(state.duration().unwrap_or_else(|| entry.item.duration()));
            data.start_playback(entry.item, entry.origin, position);
            self.has_scrobbled = false;
            self.update_media_control_metadata(&data.playback);
        } else if state.status == "buffering" {
            self.soloist_clock = None;
            return;
        } else if let Some(item) = &data.playback.now_playing {
            let duration = state.duration().unwrap_or_else(|| item.item.duration());
            data.progress_playback(position.min(duration));
        }
        data.playback.engine_duration = state.duration().or(data.playback.engine_duration);
        if state.status == "paused" {
            self.soloist_clock = None;
            if data.playback.state != PlaybackState::Paused {
                data.pause_playback();
                data.save_playback();
            }
        } else {
            data.resume_playback();
            self.soloist_clock = Some((Instant::now(), position, state.speed()));
            if self.progress_timer.is_none() {
                self.progress_timer = Some(ctx.request_timer(Duration::from_millis(100)));
            }
            self.report_scrobble(&data.playback);
        }
        self.update_media_control_playback(&data.playback);
    }

    fn pause(&mut self) {
        if self.soloist_selected {
            self.awaiting_soloist = None;
            self.soloist_clock = None;
            self.control_soloist(&["pause"]);
            return;
        }
        self.send(PlayerEvent::Command(PlayerCommand::Pause));
    }

    fn play_ordered_at(&mut self, data: &mut AppState, position: usize) -> bool {
        let Some(entry) = data.playback.queue.get(position).cloned() else {
            return false;
        };
        if self.start_soloist_track(data, entry, None, None, Some(position)) {
            self.ordered_position = Some(position);
            return true;
        }
        false
    }

    fn next_ordered_position(&self, data: &AppState) -> Option<usize> {
        let position = self.ordered_position?;
        data.playback
            .queue
            .iter()
            .enumerate()
            .skip(position + 1)
            .find(|(_, entry)| !data.common_ctx.is_unplayable(&entry.item))
            .map(|(index, _)| index)
    }

    fn advance_ordered(&mut self, data: &mut AppState) {
        let next = self.next_ordered_position(data);
        if !next.is_some_and(|index| self.play_ordered_at(data, index)) {
            // End of the selected list. Stop the engine's autoplay suggestions.
            self.pause();
            data.pause_playback();
            self.restored = true;
            data.save_playback();
        }
    }

    // On startup only the paused track is persisted. Rebuild the queue from
    // the matching loaded album before the first transport command.
    fn restore_album_queue(&mut self, data: &mut AppState) {
        if !self.restored || self.ordered_position.is_some() || data.playback.queue.len() != 1 {
            return;
        }
        let Some(playing) = &data.playback.now_playing else {
            return;
        };
        let PlaybackOrigin::Album(link) = &playing.origin else {
            return;
        };
        let Some(album) = data.album_detail.album.resolved() else {
            return;
        };
        if album.data.id != link.id {
            return;
        }
        let queue: Vector<_> = album
            .data
            .clone()
            .into_tracks_with_context()
            .into_iter()
            .filter(|track| !data.common_ctx.is_unplayable_track(track))
            .map(|track| QueueEntry {
                item: Playable::Track(track),
                origin: playing.origin.clone(),
            })
            .collect();
        if let Some(position) = queue
            .iter()
            .position(|entry| entry.item.id() == playing.item.id())
        {
            self.ordered_position = Some(position);
            data.playback.queue = queue;
        }
    }

    fn skip_next(&mut self, data: &mut AppState) {
        self.restore_album_queue(data);
        if self.ordered_position.is_some() {
            self.advance_ordered(data);
        } else {
            self.next();
        }
    }

    fn skip_previous(&mut self, data: &mut AppState) {
        self.restore_album_queue(data);
        if let Some(position) = self.ordered_position {
            if position == 0 || !self.play_ordered_at(data, position - 1) {
                self.seek(Duration::ZERO);
            }
        } else {
            self.previous();
        }
    }

    fn resume(&mut self) {
        if self.soloist_selected {
            self.control_soloist(&["play"]);
            return;
        }
        self.send(PlayerEvent::Command(PlayerCommand::Resume));
    }

    fn pause_or_resume(&mut self) {
        self.send(PlayerEvent::Command(PlayerCommand::PauseOrResume));
    }

    fn play_restored(&mut self, data: &mut AppState) -> bool {
        self.restore_album_queue(data);
        let restored = std::mem::take(&mut self.restored);
        if restored {
            if let Some(playing) = &data.playback.now_playing {
                let entry = QueueEntry {
                    item: playing.item.clone(),
                    origin: playing.origin.clone(),
                };
                let progress = if playing.item.duration().saturating_sub(playing.progress)
                    <= Duration::from_secs(1)
                {
                    Duration::ZERO
                } else {
                    playing.progress
                };
                if self.start_soloist_track(
                    data,
                    entry,
                    (!progress.is_zero()).then_some(progress),
                    None,
                    self.ordered_position,
                ) {
                    return true;
                }
            }
            self.resume_at = data
                .playback
                .now_playing
                .as_ref()
                .filter(|now_playing| !now_playing.progress.is_zero())
                .map(|now_playing| (now_playing.item.id(), now_playing.progress));
            self.ordered_position = None;
            let position = data
                .playback
                .now_playing
                .as_ref()
                .and_then(|playing| {
                    if playing.origin.is_ordered_list() {
                        self.set_queue_behavior(QueueBehavior::Sequential);
                    }
                    data.playback
                        .queue
                        .iter()
                        .position(|entry| entry.item.id() == playing.item.id())
                })
                .unwrap_or_default();
            self.play(&data.playback.queue, position);
        }
        restored
    }

    fn previous(&mut self) {
        self.pending_seek = None;
        if self.soloist_selected {
            self.awaiting_soloist = None;
            self.control_soloist(&["prev"]);
            return;
        }
        self.send(PlayerEvent::Command(PlayerCommand::Previous));
    }

    fn next(&mut self) {
        self.pending_seek = None;
        if self.soloist_selected {
            self.awaiting_soloist = None;
            self.control_soloist(&["next"]);
            return;
        }
        self.send(PlayerEvent::Command(PlayerCommand::Next));
    }

    fn stop(&mut self) {
        self.pending_local_play = None;
        self.pending_seek = None;
        if self.soloist_selected {
            self.awaiting_soloist = None;
            self.control_soloist(&["pause"]);
            return;
        }
        self.send(PlayerEvent::Command(PlayerCommand::Stop));
    }

    fn seek(&mut self, position: Duration) {
        if self.soloist_selected {
            self.control_soloist(&["seek", &position.as_millis().to_string()]);
            return;
        }
        self.send(PlayerEvent::Command(PlayerCommand::Seek { position }));
    }

    fn seek_to(&mut self, data: &mut AppState, position: Duration) {
        let Some(playing) = &data.playback.now_playing else {
            return;
        };
        let duration = data.playback.duration();
        let last_playable = duration.saturating_sub(Duration::from_secs(1).min(duration / 4));
        let position = position.min(last_playable);
        if self.soloist_selected && !self.restored {
            self.pending_seek = Some((playing.item.id(), position, Instant::now()));
            self.soloist_clock = None;
        }
        if !self.restored {
            self.seek(position);
        }
        data.progress_playback(position);
    }

    fn seek_relative(&mut self, data: &mut AppState, forward: bool) {
        if let Some(now_playing) = &data.playback.now_playing {
            let seek_duration = Duration::from_secs(data.config.seek_duration as u64);

            // Calculate new position, ensuring it does not exceed duration for forward seeks.
            let seek_position = if forward {
                now_playing.progress + seek_duration
            } else {
                now_playing.progress.saturating_sub(seek_duration)
            };
            self.seek_to(data, seek_position);
        }
    }

    fn set_volume(&mut self, volume: f64) {
        if self.soloist_selected {
            let volume = (volume.clamp(0.0, 1.0) * 100.0).round() as u8;
            if let Some(worker) = &self.soloist {
                worker.set_volume(volume);
                self.pending_soloist_volume =
                    Some((volume, Instant::now() + Duration::from_secs(2)));
            }
            return;
        }
        self.send(PlayerEvent::Command(PlayerCommand::SetVolume { volume }));
    }

    fn sync_soloist_volume(&mut self, data: &mut AppState, state: &Snapshot) {
        if !self.observe_soloist
            || !self.soloist_selected
            || !state.is_active
            || self.awaiting_soloist.is_some()
            || data.starting_dj
            || data.changing_dj_mix
        {
            return;
        }
        let Some(volume) = state.volume() else {
            return;
        };
        if let Some((expected, deadline)) = self.pending_soloist_volume {
            if expected != volume && Instant::now() < deadline {
                return;
            }
            self.pending_soloist_volume = None;
        }
        let volume = f64::from(volume) / 100.0;
        if data.playback.volume != volume {
            self.received_soloist_volume = Some(volume);
            data.playback.volume = volume;
        }
    }

    fn add_to_queue(&mut self, item: &PlaybackItem) {
        if self.soloist_selected {
            if let Some(uri) = item.item_id.to_uri() {
                self.control_soloist(&["add-to-queue", &uri]);
            }
            return;
        }
        self.send(PlayerEvent::Command(PlayerCommand::AddToQueue {
            item: *item,
        }));
    }

    fn set_queue_behavior(&mut self, behavior: QueueBehavior) {
        if self.soloist_selected {
            self.control_soloist(&[
                "shuffle",
                if behavior == QueueBehavior::Random {
                    "on"
                } else {
                    "off"
                },
            ]);
            self.control_soloist(&[
                "repeat",
                match behavior {
                    QueueBehavior::LoopTrack => "track",
                    QueueBehavior::LoopAll => "context",
                    _ => "off",
                },
            ]);
            return;
        }
        self.send(PlayerEvent::Command(PlayerCommand::SetQueueBehavior {
            behavior: match behavior {
                QueueBehavior::Sequential => psst_core::player::queue::QueueBehavior::Sequential,
                QueueBehavior::Random => psst_core::player::queue::QueueBehavior::Random,
                QueueBehavior::LoopTrack => psst_core::player::queue::QueueBehavior::LoopTrack,
                QueueBehavior::LoopAll => psst_core::player::queue::QueueBehavior::LoopAll,
            },
        }));
    }
}

impl<W> Controller<AppState, W> for PlaybackController
where
    W: Widget<AppState>,
{
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut AppState,
        env: &Env,
    ) {
        match event {
            Event::Command(cmd) if cmd.is(LOCAL_PLAYER_READY) => {
                let pending = self.pending_local_play.take();
                match cmd.get_unchecked(LOCAL_PLAYER_READY) {
                    Ok(sender) => {
                        self.sender = Some(sender.clone());
                        self.media_controls =
                            Self::create_media_controls(sender.clone(), ctx.window())
                                .map_err(|error| {
                                    log::warn!("Could not connect media controls: {error:?}")
                                })
                                .ok();
                        self.update_media_control_metadata(&data.playback);
                        self.update_media_control_playback(&data.playback);
                        self.send(PlayerEvent::Command(PlayerCommand::SetVolume {
                            volume: data.playback.volume,
                        }));
                        if !self.soloist_selected {
                            let behavior = if data
                                .playback
                                .now_playing
                                .as_ref()
                                .is_some_and(|track| track.origin.is_ordered_list())
                            {
                                QueueBehavior::Sequential
                            } else {
                                data.playback.queue_behavior
                            };
                            self.set_queue_behavior(behavior);
                            if let Some(position) = pending {
                                self.play(&data.playback.queue, position);
                            }
                        }
                    }
                    Err(error) => {
                        log::warn!("Could not open local audio output: {error}");
                        if pending.is_some() {
                            data.pause_playback();
                            data.error_alert(format!(
                                "Не удалось открыть аудиоустройство. {error}"
                            ));
                        }
                    }
                }
                ctx.set_handled();
            }
            Event::Timer(token) if Some(*token) == self.progress_timer => {
                self.progress_timer = None;
                if let Some((start, position, speed)) = self.soloist_clock {
                    if data.playback.now_playing.is_some() {
                        let elapsed = position + start.elapsed().mul_f64(speed);
                        let duration = data.playback.duration();
                        data.progress_playback(elapsed.min(duration));
                        self.progress_timer = Some(ctx.request_timer(Duration::from_millis(100)));
                    }
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::SET_FOCUS) => {
                ctx.request_focus();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAY_SPOTIFY_DJ) => {
                if data.starting_dj {
                    ctx.set_handled();
                    return;
                }
                if self.soloist.is_none() {
                    self.soloist = soloist::start(ctx.get_external_handle(), ctx.widget_id());
                }
                let volume = (data.playback.volume.clamp(0.0, 1.0) * 100.0).round() as u8;
                if self
                    .soloist
                    .as_ref()
                    .is_some_and(|worker| worker.send(Request::PlayDj { volume }).is_ok())
                {
                    data.starting_dj = true;
                    self.pending_soloist_volume =
                        Some((volume, Instant::now() + Duration::from_secs(2)));
                    if !self.soloist_selected && data.playback.state != PlaybackState::Stopped {
                        self.send(PlayerEvent::Command(PlayerCommand::Stop));
                    }
                    self.ordered_position = None;
                    self.awaiting_soloist = None;
                    self.soloist_clock = None;
                    self.observe_soloist = true;
                    self.soloist_selected = true;
                    self.restored = false;
                    data.playback.queue.clear();
                } else {
                    data.error_alert("Откройте «Настроить Spotify Soloist» в меню «Пуск», выберите soloist.exe и завершите привязку.");
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::CHANGE_SPOTIFY_DJ_MIX) => {
                if data.changing_dj_mix || data.starting_dj {
                    ctx.set_handled();
                    return;
                }
                if data.spotify_dj_active
                    && self
                        .soloist
                        .as_ref()
                        .is_some_and(soloist::Client::next_dj_mix)
                {
                    self.dj_mix_settle_timer = None;
                    data.changing_dj_mix = true;
                } else {
                    data.error_alert("Сначала запустите Spotify DJ.");
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(soloist::DJ_MIX_FINISHED) => {
                if data.changing_dj_mix {
                    self.dj_mix_settle_timer = Some(ctx.request_timer(Duration::from_millis(650)));
                }
                ctx.set_handled();
            }
            Event::Timer(token) if Some(*token) == self.dj_mix_settle_timer => {
                self.dj_mix_settle_timer = None;
                data.changing_dj_mix = false;
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(soloist::STATE) => {
                let snapshot = cmd.get_unchecked(soloist::STATE).as_ref();
                if snapshot.is_some_and(Snapshot::is_dj_active)
                    && (!self.observe_soloist || self.awaiting_soloist.is_some())
                {
                    // A DJ update can arrive while a regular track is loading.
                    ctx.set_handled();
                    return;
                }
                data.soloist_active = snapshot.is_some_and(|state| state.is_active);
                data.spotify_dj_active = snapshot.is_some_and(Snapshot::is_dj_active);
                if let Some(snapshot) = snapshot {
                    self.sync_soloist_volume(data, snapshot);
                } else {
                    self.pending_soloist_volume = None;
                }
                if data.spotify_dj_active || snapshot.is_none() {
                    data.starting_dj = false;
                }
                if !data.spotify_dj_active {
                    data.changing_dj_mix = false;
                }
                if let Some(snapshot) = snapshot {
                    self.update_soloist(ctx, data, snapshot);
                } else {
                    data.playback.dj_speaking = false;
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(soloist::ERROR) => {
                data.starting_dj = false;
                if self.observe_soloist {
                    self.awaiting_soloist = None;
                    if data.playback.state == PlaybackState::Loading {
                        data.pause_playback();
                        self.restored = true;
                    }
                    data.error_alert(cmd.get_unchecked(soloist::ERROR));
                }
                ctx.set_handled();
            }
            Event::Command(cmd)
                if self.soloist_selected
                    && (cmd.is(cmd::PLAYBACK_LOADING)
                        || cmd.is(cmd::PLAYBACK_PLAYING)
                        || cmd.is(cmd::PLAYBACK_PROGRESS)
                        || cmd.is(cmd::PLAYBACK_PAUSING)
                        || cmd.is(cmd::PLAYBACK_RESUMING)
                        || cmd.is(cmd::PLAYBACK_BLOCKED)
                        || cmd.is(cmd::PLAYBACK_STOPPED)
                        || cmd.is(cmd::SPOTIFY_KEY_REJECTED)) =>
            {
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAYBACK_LOADING) => {
                let item = cmd.get_unchecked(cmd::PLAYBACK_LOADING);
                self.restored = false;

                if let Some(queued) = data.queued_entry(*item) {
                    data.loading_playback(queued.item, queued.origin);
                    self.update_media_control_playback(&data.playback);
                    self.update_media_control_metadata(&data.playback);
                } else {
                    log::warn!("loaded item not found in playback queue");
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAYBACK_PLAYING) => {
                let (item, progress) = cmd.get_unchecked(cmd::PLAYBACK_PLAYING);

                // The player always starts at the beginning, so a restored
                // item is moved to where it was left once it plays.
                let progress = match self.resume_at.take() {
                    Some((resumed, position)) if resumed == *item => {
                        self.seek(position);
                        position
                    }
                    _ => progress.to_owned(),
                };

                // Song has changed, so we reset the has_scrobbled value
                self.has_scrobbled = false;
                self.report_now_playing(&data.playback);

                if let Some(queued) = data.queued_entry(*item) {
                    data.start_playback(queued.item, queued.origin, progress);
                    self.update_media_control_playback(&data.playback);
                    self.update_media_control_metadata(&data.playback);
                } else {
                    log::warn!("played item not found in playback queue");
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAYBACK_PROGRESS) => {
                let progress = cmd.get_unchecked(cmd::PLAYBACK_PROGRESS);
                data.progress_playback(progress.to_owned());

                self.report_scrobble(&data.playback);
                self.update_media_control_playback(&data.playback);
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAYBACK_PAUSING) => {
                data.pause_playback();
                data.save_playback();
                self.update_media_control_playback(&data.playback);
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAYBACK_RESUMING) => {
                data.resume_playback();
                self.update_media_control_playback(&data.playback);
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAYBACK_BLOCKED) => {
                data.block_playback();
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAYBACK_LOAD_FAILED) => {
                data.error_alert(cmd.get_unchecked(cmd::PLAYBACK_LOAD_FAILED));
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::SPOTIFY_KEY_REJECTED) => {
                let id = cmd.get_unchecked(cmd::SPOTIFY_KEY_REJECTED);
                if self.soloist.is_none() {
                    self.soloist = soloist::start(ctx.get_external_handle(), ctx.widget_id());
                }
                if !data
                    .queued_entry(*id)
                    .is_some_and(|entry| self.start_soloist_track(data, entry, None, None, None))
                {
                    data.error_alert("Spotify refused the audio key. Configure Spotify Soloist to play this track.");
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAYBACK_UNPLAYABLE) => {
                let item_id = *cmd.get_unchecked(cmd::PLAYBACK_UNPLAYABLE);
                if item_id.id_type == ItemIdType::Track {
                    data.mark_unplayable(TrackId(item_id));
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAYBACK_STOPPED) => {
                self.restored = false;
                data.save_playback();
                data.stop_playback();
                self.update_media_control_playback(&data.playback);
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAYBACK_RESTORED) => {
                // Whatever was started in the meantime wins.
                if data.playback.now_playing.is_none() {
                    let item = cmd.get_unchecked(cmd::PLAYBACK_RESTORED);
                    data.restore_playback(item.clone(), data.config.last_position);
                    self.restored = true;
                    self.update_media_control_playback(&data.playback);
                    self.update_media_control_metadata(&data.playback);
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAY_TRACKS) => {
                let payload = cmd.get_unchecked(cmd::PLAY_TRACKS);
                let Some(item) = payload.items.get(payload.position) else {
                    ctx.set_handled();
                    return;
                };
                let leaving_dj = data.spotify_dj_active || data.starting_dj;
                data.spotify_dj_active = false;
                data.starting_dj = false;
                data.changing_dj_mix = false;
                data.playback.dj_speaking = false;
                let same_track = !leaving_dj
                    && data.playback.state != PlaybackState::Stopped
                    && data
                        .playback
                        .now_playing
                        .as_ref()
                        .is_some_and(|playing| playing.item.id() == item.id());
                let origin = payload.origin.for_list(&data.nav);
                let ordered = origin.is_ordered_list()
                    || (matches!(&origin, PlaybackOrigin::Playlist(_))
                        && data.playback.queue_behavior == QueueBehavior::Sequential);
                let select_ordered_context = ordered
                    && (self.ordered_position != Some(payload.position)
                        || self.restored
                        || data
                            .playback
                            .now_playing
                            .as_ref()
                            .is_some_and(|playing| playing.origin.to_nav() != origin.to_nav())
                        || data.playback.queue.len() != payload.items.len()
                        || !data
                            .playback
                            .queue
                            .iter()
                            .zip(&payload.items)
                            .all(|(entry, item)| entry.item.id() == item.id()));
                if !same_track || select_ordered_context {
                    data.playback.queue = payload
                        .items
                        .iter()
                        .map(|item| QueueEntry {
                            origin: origin.clone(),
                            item: item.to_owned(),
                        })
                        .collect();
                }
                if same_track {
                    if select_ordered_context && !self.soloist_selected && !self.restored {
                        self.set_queue_behavior(QueueBehavior::Sequential);
                        self.play(&data.playback.queue, payload.position);
                        ctx.set_handled();
                        return;
                    }
                    if select_ordered_context {
                        if let Some(playing) = &mut data.playback.now_playing {
                            playing.origin = origin.clone();
                        }
                        self.ordered_position = Some(payload.position);
                    }
                    match data.playback.state {
                        PlaybackState::Playing => self.pause(),
                        PlaybackState::Paused => {
                            if !self.play_restored(data) {
                                self.resume();
                            }
                        }
                        PlaybackState::Loading | PlaybackState::Stopped => {}
                    }
                    ctx.set_handled();
                    return;
                }
                self.ordered_position = None;
                for item in payload.items.iter().skip(payload.position).take(3) {
                    if let Some(album) = item.track().and_then(|track| track.album.as_ref()) {
                        for size in [56.0, 480.0] {
                            if let Some(cover) = album.image(size, size) {
                                ctx.submit_command(
                                    remote_image::PREFETCH_DATA
                                        .with(cover.url.clone())
                                        .to(Target::Global),
                                );
                            }
                        }
                    }
                }

                if self.soloist.is_none() {
                    self.soloist = soloist::start(ctx.get_external_handle(), ctx.widget_id());
                }
                let context = if payload.position == 0 && payload.items.len() > 1 {
                    match &payload.origin {
                        PlaybackOrigin::Playlist(playlist) => {
                            Some(format!("spotify:playlist:{}", playlist.id))
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if data
                    .playback
                    .queue
                    .get(payload.position)
                    .cloned()
                    .is_some_and(|entry| {
                        self.start_soloist_track(
                            data,
                            entry,
                            None,
                            context,
                            ordered.then_some(payload.position),
                        )
                    })
                {
                    if ordered {
                        self.ordered_position = Some(payload.position);
                    }
                    ctx.set_handled();
                    return;
                }
                self.observe_soloist = false;
                self.awaiting_soloist = None;
                self.soloist_clock = None;
                if std::mem::take(&mut self.soloist_selected) {
                    if let Some(worker) = &self.soloist {
                        let _ = worker.send(Request::Disable);
                    }
                }
                let behavior = if ordered {
                    QueueBehavior::Sequential
                } else {
                    data.playback.queue_behavior
                };
                self.set_queue_behavior(behavior);
                if self.play(&data.playback.queue, payload.position) {
                    if let Some(entry) = data.playback.queue.get(payload.position).cloned() {
                        data.loading_playback(entry.item, entry.origin);
                    }
                } else {
                    data.error_alert("Не удалось запустить плеер. Перезапустите SpotiShit и проверьте устройство вывода звука.");
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAY_PAUSE) => {
                self.pause();
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAY_RESUME) => {
                if !self.play_restored(data) {
                    self.resume();
                }
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAY_PREVIOUS) => {
                self.skip_previous(data);
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAY_NEXT) => {
                self.skip_next(data);
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAY_STOP) => {
                self.ordered_position = None;
                self.stop();
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::ADD_TO_QUEUE) => {
                log::info!("adding to queue");
                let (entry, item) = cmd.get_unchecked(cmd::ADD_TO_QUEUE);

                self.add_to_queue(item);
                data.add_queued_entry(entry.clone());
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAY_QUEUE_BEHAVIOR) => {
                let behavior = cmd.get_unchecked(cmd::PLAY_QUEUE_BEHAVIOR);
                data.set_queue_behavior(behavior.to_owned());
                self.set_queue_behavior(behavior.to_owned());
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::PLAY_SEEK) => {
                let fraction = *cmd.get_unchecked(cmd::PLAY_SEEK);
                let position = data.playback.duration().mul_f64(fraction);
                self.seek_to(data, position);
                ctx.set_handled();
            }
            Event::Command(cmd) if cmd.is(cmd::SKIP_TO_POSITION) => {
                let location = cmd.get_unchecked(cmd::SKIP_TO_POSITION);
                self.seek_to(data, Duration::from_millis(*location));
                ctx.set_handled();
            }
            // Keyboard shortcuts.
            Event::KeyDown(key) if key.code == Code::Space => {
                if self.play_restored(data) {
                    // A stopped Connect session needs the track to be started again.
                } else if self.soloist_selected {
                    if data.playback.state == PlaybackState::Playing {
                        self.pause();
                    } else {
                        self.resume();
                    }
                } else {
                    self.pause_or_resume();
                }
                ctx.set_handled();
            }
            Event::KeyDown(key) if key.code == Code::ArrowRight => {
                if key.mods.shift() {
                    self.skip_next(data);
                } else {
                    self.seek_relative(data, true);
                }
                ctx.set_handled();
            }
            Event::KeyDown(key) if key.code == Code::ArrowLeft => {
                if key.mods.shift() {
                    self.skip_previous(data);
                } else {
                    self.seek_relative(data, false);
                }
                ctx.set_handled();
            }
            Event::KeyDown(key) if key.key == KbKey::Character("+".to_string()) => {
                data.playback.volume = (data.playback.volume + 0.1).min(1.0);
                ctx.set_handled();
            }
            Event::KeyDown(key) if key.key == KbKey::Character("-".to_string()) => {
                data.playback.volume = (data.playback.volume - 0.1).max(0.0);
                ctx.set_handled();
            }
            _ => child.event(ctx, event, data, env),
        }
    }

    fn lifecycle(
        &mut self,
        child: &mut W,
        ctx: &mut LifeCycleCtx,
        event: &LifeCycle,
        data: &AppState,
        env: &Env,
    ) {
        if let LifeCycle::WidgetAdded = event {
            self.soloist = soloist::start(ctx.get_external_handle(), ctx.widget_id());
            self.open_audio_output_and_start_threads(
                data.session.clone(),
                data.config.playback(),
                ctx.get_external_handle(),
                ctx.widget_id(),
            );

            // Initialize values loaded from the config.
            self.set_volume(data.playback.volume);
            self.set_queue_behavior(data.playback.queue_behavior);

            if let Some(track_id) = data.config.last_track {
                if let Some(saved) = &data.config.last_track_details {
                    if let Some(track) = saved.restore(track_id) {
                        ctx.submit_command(cmd::PLAYBACK_RESTORED.with(Playable::Track(track)));
                    }
                } else {
                    ctx.submit_command(cmd::RESTORE_LAST_TRACK.with(track_id));
                }
            } else if let Some(episode) = data.config.last_episode.clone() {
                let item = Playable::Episode(Arc::new(episode.into()));
                ctx.submit_command(cmd::PLAYBACK_RESTORED.with(item));
            }

            // Request focus so we can receive keyboard events.
            ctx.submit_command(cmd::SET_FOCUS.to(ctx.widget_id()));
        }
        if self.startup {
            self.startup = false;
            self.scrobbler = init_scrobbler_instance(data);
        }
        child.lifecycle(ctx, event, data, env);
    }

    fn update(
        &mut self,
        child: &mut W,
        ctx: &mut UpdateCtx,
        old_data: &AppState,
        data: &AppState,
        env: &Env,
    ) {
        let received_volume = self.received_soloist_volume.take();
        if !old_data.playback.volume.same(&data.playback.volume)
            && received_volume != Some(data.playback.volume)
        {
            self.set_volume(data.playback.volume);
        }

        let lastfm_changed = old_data.config.lastfm_api_key != data.config.lastfm_api_key
            || old_data.config.lastfm_api_secret != data.config.lastfm_api_secret
            || old_data.config.lastfm_session_key != data.config.lastfm_session_key
            || old_data.config.lastfm_enable != data.config.lastfm_enable;

        if lastfm_changed {
            self.scrobbler = init_scrobbler_instance(data);
        }

        child.update(ctx, old_data, data, env);
    }
}

// This uses the current system time to generate a random lowercase string of a given length.
fn random_lowercase_string(len: usize) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let mut n = now;
    let mut chars = Vec::new();
    while n > 0 && chars.len() < len {
        let c = ((n % 26) as u8 + b'a') as char;
        chars.push(c);
        n /= 26;
    }
    while chars.len() < len {
        chars.push('a');
    }
    chars.into_iter().rev().collect()
}

#[test]
fn next_song_uses_the_selected_list_even_after_navigation() {
    use crate::data::{ArtistLink, Nav, Track};
    let mut data = AppState::default_with_config(Config::default());
    let mut controller = PlaybackController::new();
    let artist = ArtistLink::new("artist".into(), "Rae Sremmurd".into());
    for origin in [PlaybackOrigin::ArtistTop(artist), PlaybackOrigin::Home] {
        data.playback.queue = ["Black Beatles", "Swang", "This Could Be Us"]
            .into_iter()
            .enumerate()
            .map(|(index, name)| {
                let mut track: Track = serde_json::from_value(serde_json::json!({
                    "name": name, "artists": [], "duration_ms": 180000,
                    "disc_number": 1, "track_number": index + 1,
                    "explicit": false, "is_local": false, "is_playable": true
                }))
                .unwrap();
                track.id = TrackId(ItemId::new(index as u128 + 1, ItemIdType::Track));
                QueueEntry {
                    origin: origin.clone(),
                    item: Playable::Track(Arc::new(track)),
                }
            })
            .collect();
        data.nav = Nav::Preferences;
        let first = data.playback.queue[1].item.id();
        let last = data.playback.queue[2].item.id();
        assert_eq!(
            soloist_sequence(&data, 1, first),
            vec![first.to_uri().unwrap(), last.to_uri().unwrap()]
        );
        assert!(soloist_sequence(&data, 0, first).is_empty());
        controller.ordered_position = Some(0);
        assert_eq!(controller.next_ordered_position(&data), Some(1));
        controller.ordered_position = Some(1);
        assert_eq!(controller.next_ordered_position(&data), Some(2));
        controller.ordered_position = Some(2);
        assert_eq!(controller.next_ordered_position(&data), None);
    }
}

#[test]
fn paused_mid_album_keeps_the_album_order() {
    use crate::data::{Album, Cached, Track};
    let mut album: Album = serde_json::from_value(serde_json::json!({
        "name": "SremmLife 2 (Deluxe)", "id": "album", "album_type": "album",
        "release_date": null
    }))
    .unwrap();
    let origin = PlaybackOrigin::Album(album.link());
    assert!(origin.is_ordered_list());
    for (index, name) in ["Look Alive", "Black Beatles", "Shake It Fast"]
        .into_iter()
        .enumerate()
    {
        let mut track: Track = serde_json::from_value(serde_json::json!({
            "name": name, "artists": [], "duration_ms": 180000, "disc_number": 1,
            "track_number": index + 1, "explicit": false, "is_local": false, "is_playable": true
        }))
        .unwrap();
        track.id = TrackId(ItemId::new(index as u128 + 1, ItemIdType::Track));
        album.tracks.push_back(Arc::new(track));
    }
    let album = Arc::new(album);
    let mut data = AppState::default_with_config(Config::default());
    let mut controller = PlaybackController::new();
    let tracks = album.clone().into_tracks_with_context();
    data.restore_playback(Playable::Track(tracks[1].clone()), Duration::from_secs(8));
    controller.restored = true;
    data.album_detail
        .album
        .resolve(album.link(), Cached::fresh(album));
    controller.restore_album_queue(&mut data);
    assert_eq!(controller.ordered_position, Some(1));
    let next = controller.next_ordered_position(&data).unwrap();
    assert_eq!(
        data.playback.queue[next].item.name().as_ref(),
        "Shake It Fast"
    );
}
