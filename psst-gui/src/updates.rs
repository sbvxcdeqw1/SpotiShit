use std::{
    fs,
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

use druid::{
    widget::{Button, Controller, Either},
    Data, Env, Event, EventCtx, Selector, TimerToken, Widget, WidgetExt,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use windows::Win32::System::Threading::CREATE_BREAKAWAY_FROM_JOB;

use crate::{
    cmd,
    data::{AppState, Config},
    widget::{Empty, MyWidgetExt},
};

const REPOSITORY: &str = "sbvxcdeqw1/SpotiShit";
const ASSET: &str = "SpotiShit-Setup-x64.msi";
const CHECK_INTERVAL: Duration = Duration::from_secs(3 * 60 * 60);
const MAX_PACKAGE_SIZE: u64 = 256 * 1024 * 1024;
const CHECK: Selector = Selector::new("updates.check");
const DOWNLOAD: Selector<UpdateRelease> = Selector::new("updates.download");

#[derive(Clone, Data)]
pub(crate) struct UpdateRelease {
    version: Arc<str>,
    url: Arc<str>,
    sha256: Arc<str>,
    size: u64,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    state: String,
    size: u64,
    digest: Option<String>,
}

impl GithubRelease {
    fn update_for(self, current: [u16; 3]) -> Option<UpdateRelease> {
        let version = self.tag_name.strip_prefix('v').unwrap_or(&self.tag_name);
        let parsed = windows_installer_version(version)?;
        if self.draft || self.prerelease || parsed <= current {
            return None;
        }
        let asset = self.assets.into_iter().find(|asset| {
            asset.name == ASSET
                && asset.state == "uploaded"
                && (1..=MAX_PACKAGE_SIZE).contains(&asset.size)
        })?;
        let digest = asset.digest.as_deref()?.strip_prefix("sha256:")?;
        if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        Some(UpdateRelease {
            version: version.into(),
            url: format!(
                "https://github.com/{REPOSITORY}/releases/download/{}/{ASSET}",
                self.tag_name
            )
            .into(),
            sha256: digest.to_ascii_lowercase().into(),
            size: asset.size,
        })
    }
}

fn windows_installer_version(version: &str) -> Option<[u16; 3]> {
    let mut parts = version.split('.');
    let mut parsed = [0; 3];
    for (number, max) in parsed.iter_mut().zip([255, 255, 65535]) {
        let part = parts.next()?;
        if !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        *number = part.parse().ok()?;
        if *number > max {
            return None;
        }
    }
    parts.next().is_none().then_some(parsed)
}

fn client(timeout: Duration) -> Result<ureq::Agent, String> {
    let proxy = Config::proxy()
        .as_deref()
        .map(ureq::Proxy::new)
        .transpose()
        .map_err(|error| error.to_string())?;
    Ok(ureq::Agent::config_builder()
        .https_only(true)
        .proxy(proxy)
        .timeout_global(Some(timeout))
        .user_agent("SpotiShit")
        .build()
        .into())
}

fn check() -> Result<Option<UpdateRelease>, String> {
    let current = windows_installer_version(env!("CARGO_PKG_VERSION"))
        .ok_or("Версия SpotiShit не подходит для Windows Installer.")?;
    let agent = client(Duration::from_secs(10))?;
    let response = agent
        .get(format!(
            "https://api.github.com/repos/{REPOSITORY}/releases/latest"
        ))
        .header("Accept", "application/vnd.github+json")
        .call();
    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::StatusCode(404)) => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let release: GithubRelease = response
        .into_body()
        .with_config()
        .limit(1024 * 1024)
        .read_json()
        .map_err(|error| error.to_string())?;
    Ok(release.update_for(current))
}

fn download(release: UpdateRelease) -> Result<Arc<PathBuf>, String> {
    let agent = client(Duration::from_secs(300))?;
    let response = agent
        .get(release.url.as_ref())
        .call()
        .map_err(|error| error.to_string())?;
    let folder = Config::cache_dir()
        .ok_or("Не удалось найти папку SpotiShit.")?
        .join("updates");
    fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let mut package = tempfile::Builder::new()
        .prefix("SpotiShit-Update-")
        .suffix(".msi")
        .tempfile_in(folder)
        .map_err(|error| error.to_string())?;
    verify_package(
        response.into_body().into_reader(),
        &mut package,
        release.size,
        &release.sha256,
    )?;
    package
        .as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    let (_, path) = package.keep().map_err(|error| error.to_string())?;
    Ok(Arc::new(path))
}

fn verify_package(
    input: impl Read,
    mut output: impl Write,
    size: u64,
    sha256: &str,
) -> Result<(), String> {
    let mut input = input.take(size + 1);
    let mut digest = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    let mut received = 0;
    loop {
        let count = input.read(&mut buffer).map_err(|error| error.to_string())?;
        if count == 0 {
            break;
        }
        received += count as u64;
        let bytes = &buffer[..count];
        digest.update(bytes);
        output.write_all(bytes).map_err(|error| error.to_string())?;
    }
    if received != size || format!("{:x}", digest.finalize()) != sha256 {
        return Err("Контрольная сумма установщика не совпала.".into());
    }
    Ok(())
}

fn open_installer(path: &Path) -> std::io::Result<()> {
    let windows = std::env::var_os("SystemRoot")
        .ok_or_else(|| std::io::Error::other("Не найдена системная папка Windows."))?;
    Command::new(PathBuf::from(windows).join("System32").join("msiexec.exe"))
        .creation_flags(CREATE_BREAKAWAY_FROM_JOB.0)
        .arg("/i")
        .arg(path)
        .args(["/norestart", "/L*v"])
        .arg(path.with_extension("log"))
        .spawn()?;
    Ok(())
}

pub(crate) fn button() -> impl Widget<AppState> {
    Either::new(
        |data: &AppState, _| data.update_release.is_some(),
        Button::dynamic(|data: &AppState, _| {
            if data.downloading_update {
                "Скачиваем…".to_owned()
            } else if let Some(release) = data.update_release.as_ref() {
                format!("Обновить до {}", release.version)
            } else {
                "Обновить".to_owned()
            }
        })
        .on_click(|ctx, data, _| {
            if let Some(release) = data.update_release.clone() {
                ctx.submit_command(DOWNLOAD.with(release));
            }
        })
        .disabled_if(|data, _| data.downloading_update)
        .padding((4.0, 0.0)),
        Empty,
    )
}

pub(crate) fn attach(widget: impl Widget<AppState> + 'static) -> impl Widget<AppState> {
    widget
        .controller(CheckTimer::default())
        .on_command_async(
            CHECK,
            |_| check(),
            |_, _, _| {},
            |_, data, (_, result)| match result {
                Ok(release) if !data.downloading_update => data.update_release = release,
                Ok(_) => {}
                Err(error) => log::warn!("SpotiShit update check: {error}"),
            },
        )
        .on_command_async(
            DOWNLOAD,
            download,
            |_, data, _| data.downloading_update = true,
            |ctx, data, (_, result)| {
                data.downloading_update = false;
                let result = result
                    .and_then(|path| open_installer(&path).map_err(|error| error.to_string()));
                match result {
                    Ok(()) => ctx.submit_command(cmd::QUIT_APP_WITH_SAVE),
                    Err(error) => {
                        data.error_alert(format!("Не удалось установить обновление. {error}"))
                    }
                }
            },
        )
}

#[derive(Default)]
struct CheckTimer(Option<TimerToken>);

impl<W: Widget<AppState>> Controller<AppState, W> for CheckTimer {
    fn event(
        &mut self,
        child: &mut W,
        ctx: &mut EventCtx,
        event: &Event,
        data: &mut AppState,
        env: &Env,
    ) {
        if matches!(event, Event::WindowConnected)
            || matches!(event, Event::Timer(timer) if Some(*timer) == self.0)
        {
            ctx.submit_command(CHECK);
            self.0 = Some(ctx.request_timer(CHECK_INTERVAL));
        }
        child.event(ctx, event, data, env);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_version_boundaries() {
        assert_eq!(windows_installer_version("1.0.10"), Some([1, 0, 10]));
        assert_eq!(
            windows_installer_version("255.255.65535"),
            Some([255, 255, 65535])
        );
        for invalid in ["1.0", "1.0.0.1", "1.2.3-beta", "256.0.0", "0.0.65536"] {
            assert!(windows_installer_version(invalid).is_none());
        }
    }

    #[test]
    fn installer_needs_matching_length_and_digest() {
        let hash = format!("{:x}", Sha256::digest(b"abc"));
        let verify = |data: &[u8]| verify_package(data, std::io::sink(), 3, &hash);
        assert!(verify(b"abc").is_ok());
        assert!(verify(b"ab").is_err());
        assert!(verify(b"abcd").is_err());
        assert!(verify(b"abd").is_err());
    }
}
