use psst_core::{
    audio::{
        normalize::NormalizationLevel,
        output::{AudioOutput, AudioSink, DefaultAudioOutput},
    },
    cache::{Cache, CacheHandle},
    cdn::{Cdn, CdnHandle},
    connection::Credentials,
    error::Error,
    item_id::{ItemId, ItemIdType},
    player::{item::PlaybackItem, PlaybackConfig, Player, PlayerCommand, PlayerEvent},
    session::{SessionConfig, SessionService},
};
use std::{env, io, io::BufRead, path::PathBuf, thread};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::init();
    let track_id = env::args().nth(1).ok_or("Usage: psst-cli <track_id>")?;
    let item_id =
        ItemId::from_base62(&track_id, ItemIdType::Track).ok_or("Invalid Spotify track ID")?;
    let login_creds = Credentials::from_username_and_password(
        env::var("SPOTIFY_USERNAME").map_err(|_| "Missing SPOTIFY_USERNAME")?,
        env::var("SPOTIFY_PASSWORD").map_err(|_| "Missing SPOTIFY_PASSWORD")?,
    );
    let session = SessionService::with_config(SessionConfig {
        login_creds,
        proxy_url: None,
    });

    let cdn = Cdn::new(session.clone(), None)?;
    let cache = Cache::new(PathBuf::from("cache"))?;
    play_item(
        session,
        cdn,
        cache,
        PlaybackItem {
            item_id,
            norm_level: NormalizationLevel::Track,
        },
    )?;
    Ok(())
}

fn play_item(
    session: SessionService,
    cdn: CdnHandle,
    cache: CacheHandle,
    item: PlaybackItem,
) -> Result<(), Error> {
    let output = DefaultAudioOutput::open()?;
    let config = PlaybackConfig::default();

    let mut player = Player::new(session, cdn, cache, config, &output);

    let _ui_thread = thread::spawn({
        let player_sender = player.sender();

        player_sender.send(PlayerEvent::Command(PlayerCommand::LoadQueue {
            items: vec![item, item, item],
            position: 0,
        }))?;

        move || {
            for line in io::stdin().lock().lines().map_while(Result::ok) {
                let command = match line.trim() {
                    "p" => PlayerCommand::Pause,
                    "r" => PlayerCommand::Resume,
                    "s" => PlayerCommand::Stop,
                    "<" => PlayerCommand::Previous,
                    ">" => PlayerCommand::Next,
                    _ => {
                        log::warn!("unknown command");
                        continue;
                    }
                };
                if player_sender.send(PlayerEvent::Command(command)).is_err() {
                    break;
                }
            }
        }
    });

    while let Some(event) = player.next_event() {
        if let PlayerEvent::LoadFailed { error, .. } = &event {
            log::error!("{error}");
        }
        player.handle(event);
    }
    output.sink().close();

    Ok(())
}
