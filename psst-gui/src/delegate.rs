use directories::UserDirs;
use druid::{
    commands, AppDelegate, Application, Command, DelegateCtx, Env, Event, Handled, ImageBuf,
    Selector, Target, WindowDesc, WindowId,
};
use std::{collections::HashMap, fs, sync::Arc};
use threadpool::ThreadPool;

use crate::ui::playlist::{
    RENAME_PLAYLIST, RENAME_PLAYLIST_CONFIRM, UNFOLLOW_PLAYLIST, UNFOLLOW_PLAYLIST_CONFIRM,
};
use crate::ui::theme;
use crate::ui::DOWNLOAD_ARTWORK;
use crate::{
    cmd,
    data::{AppState, Config, Nav},
    ui,
    webapi::WebApi,
    widget::remote_image,
};

const IMAGE_LOADED: Selector<(Arc<str>, Option<ImageBuf>)> = Selector::new("delegate.image-loaded");

pub struct Delegate {
    main_window: Option<WindowId>,
    preferences_window: Option<WindowId>,
    credits_window: Option<WindowId>,
    artwork_window: Option<WindowId>,
    image_pool: Option<ThreadPool>,
    player_images: Option<ThreadPool>,
    pending_images: HashMap<Arc<str>, Vec<Target>>,
    #[cfg(not(windows))]
    size_updated: bool,
}

impl Delegate {
    pub fn new() -> Self {
        Self {
            main_window: None,
            preferences_window: None,
            credits_window: None,
            artwork_window: None,
            image_pool: None,
            player_images: None,
            pending_images: HashMap::new(),
            #[cfg(not(windows))]
            size_updated: false,
        }
    }

    pub fn with_main(main_window: WindowId) -> Self {
        let mut this = Self::new();
        this.main_window.replace(main_window);
        this
    }

    pub fn with_preferences(preferences_window: WindowId) -> Self {
        let mut this = Self::new();
        this.preferences_window.replace(preferences_window);
        this
    }

    fn show_or_create_window<F>(
        window_id_option: &mut Option<WindowId>,
        create_window_fn: F,
        ctx: &mut DelegateCtx,
    ) where
        F: FnOnce() -> WindowDesc<AppState>,
    {
        if let Some(id) = window_id_option {
            ctx.submit_command(commands::SHOW_WINDOW.to(*id));
        } else {
            let window = create_window_fn();
            *window_id_option = Some(window.id);
            ctx.new_window(window);
        }
    }

    fn show_main(&mut self, config: &Config, ctx: &mut DelegateCtx) {
        let config_clone = config.clone();
        Self::show_or_create_window(
            &mut self.main_window,
            || ui::main_window(&config_clone),
            ctx,
        );
    }

    fn show_account_setup(&mut self, ctx: &mut DelegateCtx) {
        Self::show_or_create_window(&mut self.preferences_window, ui::account_setup_window, ctx);
    }

    fn close_all_windows(&mut self, ctx: &mut DelegateCtx) {
        ctx.submit_command(commands::CLOSE_ALL_WINDOWS);
        self.main_window = None;
        self.preferences_window = None;
        self.credits_window = None;
    }

    fn close_preferences(&mut self, ctx: &mut DelegateCtx) {
        if let Some(id) = self.preferences_window.take() {
            ctx.submit_command(commands::CLOSE_WINDOW.to(id));
        }
    }

    fn close_credits(&mut self, ctx: &mut DelegateCtx) {
        if let Some(id) = self.credits_window.take() {
            ctx.submit_command(commands::CLOSE_WINDOW.to(id));
        }
    }

    fn show_credits(&mut self, ctx: &mut DelegateCtx) -> WindowId {
        match self.credits_window {
            Some(id) => {
                ctx.submit_command(commands::SHOW_WINDOW.to(id));
                id
            }
            None => {
                let window = WindowDesc::new(ui::credits::credits_widget())
                    .title("Участники записи")
                    .window_size((theme::grid(50.0), theme::grid(55.0)))
                    .resizable(false);
                let window_id = window.id;
                self.credits_window = Some(window_id);
                ctx.new_window(window);
                window_id
            }
        }
    }

    fn show_artwork(&mut self, ctx: &mut DelegateCtx) {
        Self::show_or_create_window(&mut self.artwork_window, ui::artwork_window, ctx);
    }
}

impl AppDelegate<AppState> for Delegate {
    fn command(
        &mut self,
        ctx: &mut DelegateCtx,
        target: Target,
        cmd: &Command,
        data: &mut AppState,
        _env: &Env,
    ) -> Handled {
        if cmd.is(cmd::SHOW_CREDITS_WINDOW) {
            let _window_id = self.show_credits(ctx);
            if let Some(track) = cmd.get(cmd::SHOW_CREDITS_WINDOW) {
                ctx.submit_command(
                    cmd::LOAD_TRACK_CREDITS
                        .with(track.clone())
                        .to(Target::Global),
                );
            }
            Handled::Yes
        } else if cmd.is(cmd::SHOW_MAIN) {
            self.show_main(&data.config, ctx);
            Handled::Yes
        } else if cmd.is(cmd::SHOW_ACCOUNT_SETUP) {
            self.show_account_setup(ctx);
            Handled::Yes
        } else if cmd.is(commands::SHOW_PREFERENCES) {
            if let Some(window) = self.main_window {
                ctx.submit_command(cmd::NAVIGATE.with(Nav::Preferences).to(window));
            } else {
                self.show_account_setup(ctx);
            }
            Handled::Yes
        } else if cmd.is(cmd::CLOSE_ALL_WINDOWS) {
            self.close_all_windows(ctx);
            Handled::Yes
        } else if cmd.is(commands::CLOSE_WINDOW) {
            if let Some(window_id) = self.preferences_window {
                if target == Target::Window(window_id) {
                    self.close_preferences(ctx);
                    return Handled::Yes;
                }
            } else if let Some(window_id) = self.credits_window {
                if target == Target::Window(window_id) {
                    self.close_credits(ctx);
                    return Handled::Yes;
                }
            }
            Handled::No
        } else if let Some(text) = cmd.get(cmd::COPY) {
            Application::global().clipboard().put_string(text);
            Handled::Yes
        } else if let Some(text) = cmd.get(cmd::GO_TO_URL) {
            let _ = open::that(text);
            Handled::Yes
        } else if let Some(token) = cmd.get(cmd::STORE_WEBAPI_TOKEN) {
            if let Some(token) = token {
                data.config.store_webapi_token(token.clone());
            } else {
                data.config.clear_webapi_token();
                ctx.submit_command(cmd::CLOSE_ALL_WINDOWS);
                ctx.submit_command(cmd::SHOW_ACCOUNT_SETUP);
            }
            data.config.save();
            Handled::Yes
        } else if let Handled::Yes = self.command_image(ctx, target, cmd) {
            Handled::Yes
        } else if let Some(link) = cmd.get(UNFOLLOW_PLAYLIST_CONFIRM) {
            ctx.submit_command(UNFOLLOW_PLAYLIST.with(link.clone()));
            Handled::Yes
        } else if let Some(link) = cmd.get(RENAME_PLAYLIST_CONFIRM) {
            ctx.submit_command(RENAME_PLAYLIST.with(link.clone()));
            Handled::Yes
        } else if cmd.is(cmd::QUIT_APP_WITH_SAVE) {
            data.save_playback();
            ctx.submit_command(commands::QUIT_APP);
            Handled::Yes
        } else if cmd.is(commands::QUIT_APP) {
            Handled::No
        } else if cmd.is(crate::cmd::SHOW_ARTWORK) {
            self.show_artwork(ctx);
            Handled::Yes
        } else if let Some((url, title)) = cmd.get(DOWNLOAD_ARTWORK) {
            let safe_title = title.replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "_");
            let file_name = format!("{safe_title} cover.jpg");

            if let Some(user_dirs) = UserDirs::new() {
                if let Some(download_dir) = user_dirs.download_dir() {
                    let path = download_dir.join(file_name);

                    match ureq::get(url)
                        .call()
                        .and_then(|response| -> Result<(), ureq::Error> {
                            let mut file = fs::File::create(&path)?;
                            let mut reader = response.into_body().into_reader();
                            std::io::copy(&mut reader, &mut file)?;
                            Ok(())
                        }) {
                        Ok(_) => data.info_alert("Cover saved to Downloads folder."),
                        Err(_) => data.error_alert("Failed to download and save artwork"),
                    }
                }
            }
            Handled::Yes
        } else {
            Handled::No
        }
    }

    fn window_removed(
        &mut self,
        id: WindowId,
        data: &mut AppState,
        _env: &Env,
        ctx: &mut DelegateCtx,
    ) {
        if self.credits_window == Some(id) {
            self.credits_window = None;
            data.credits = None;
        }
        if self.preferences_window == Some(id) {
            self.preferences_window.take();
            data.preferences.reset();
            data.preferences.auth.clear();
        }
        if self.main_window == Some(id) {
            data.save_playback();
            ctx.submit_command(commands::CLOSE_ALL_WINDOWS);
            ctx.submit_command(commands::QUIT_APP);
        }
        if self.artwork_window == Some(id) {
            self.artwork_window = None;
        }
    }

    fn event(
        &mut self,
        ctx: &mut DelegateCtx,
        window_id: WindowId,
        event: Event,
        _data: &mut AppState,
        _env: &Env,
    ) -> Option<Event> {
        if self.main_window == Some(window_id) {
            #[cfg(not(windows))]
            if let Event::WindowSize(size) = event {
                if !self.size_updated {
                    self.size_updated = true;
                } else {
                    _data.config.window_size = size;
                }
            }
        } else if [
            self.preferences_window,
            self.artwork_window,
            self.credits_window,
        ]
        .contains(&Some(window_id))
        {
            if let Event::KeyDown(key_event) = &event {
                if key_event.key == druid::KbKey::Escape {
                    ctx.submit_command(commands::CLOSE_WINDOW.to(window_id));
                    return None;
                }
            }
        }
        Some(event)
    }
}

impl Delegate {
    fn command_image(&mut self, ctx: &mut DelegateCtx, target: Target, cmd: &Command) -> Handled {
        if let Some((location, image)) = cmd.get(IMAGE_LOADED) {
            if let Some(targets) = self.pending_images.remove(location) {
                for target in targets {
                    ctx.submit_command(
                        remote_image::PROVIDE_DATA
                            .with(remote_image::ImagePayload {
                                location: location.clone(),
                                image_buf: image.clone(),
                            })
                            .to(target),
                    );
                }
            }
            return Handled::Yes;
        }

        let nearby = cmd.is(remote_image::NEARBY_DATA);
        let is_prefetch = nearby || cmd.is(remote_image::PREFETCH_DATA);
        let priority = cmd.is(remote_image::PLAYER_DATA) || cmd.is(remote_image::PREFETCH_DATA);
        if let Some(location) = cmd
            .get(remote_image::REQUEST_DATA)
            .or_else(|| cmd.get(remote_image::NEARBY_DATA))
            .or_else(|| cmd.get(remote_image::PLAYER_DATA))
            .or_else(|| cmd.get(remote_image::PREFETCH_DATA))
            .cloned()
        {
            if let Some(targets) = self.pending_images.get_mut(&location) {
                if !is_prefetch && !targets.contains(&target) {
                    targets.push(target);
                }
            } else if let Some(image_buf) = WebApi::global().get_cached_image(&location) {
                let payload = remote_image::ImagePayload {
                    location,
                    image_buf: Some(image_buf),
                };
                if !is_prefetch {
                    ctx.submit_command(remote_image::PROVIDE_DATA.with(payload).to(target));
                }
            } else {
                if nearby
                    && self
                        .image_pool
                        .as_ref()
                        .is_some_and(|p| p.queued_count() >= 12)
                {
                    return Handled::Yes;
                }
                let targets = if is_prefetch {
                    Vec::new()
                } else {
                    vec![target]
                };
                self.pending_images.insert(location.clone(), targets);
                let sink = ctx.get_external_handle();
                let pool = if priority {
                    self.player_images
                        .get_or_insert_with(|| ThreadPool::with_name("player_art".into(), 2))
                } else {
                    self.image_pool
                        .get_or_insert_with(|| ThreadPool::with_name("image_loading".into(), 6))
                };
                pool.execute(move || {
                    let image = match WebApi::global().get_image(location.clone()) {
                        Ok(image) => Some(image),
                        Err(err) => {
                            log::warn!("failed to fetch image: {err}");
                            None
                        }
                    };
                    let _ = sink.submit_command(IMAGE_LOADED, (location, image), Target::Global);
                });
            }
            Handled::Yes
        } else {
            Handled::No
        }
    }
}
