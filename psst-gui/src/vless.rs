use std::{
    io::{Read, Seek, Write},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
};

use crate::{data::Config, ui::preferences::VlessAction};

const SOCKS: &str = "socks5://127.0.0.1:31367";

pub(crate) fn webview_arguments() -> Option<String> {
    std::env::var_os("PSST_VLESS_ACTIVE").map(|_| {
        format!("--proxy-server={SOCKS} --disable-quic --force-webrtc-ip-handling-policy=disable_non_proxied_udp")
    })
}

fn helper(mode: &str) -> Result<Command, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let script = exe.with_file_name("PsstFast-Vless.ps1");
    if !script.is_file() {
        return Err("PsstFast-Vless.ps1 is missing beside SpotiShit.".into());
    }
    let mut command = Command::new("powershell.exe");
    command
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(script)
        .args(["-Mode", mode])
        .arg("-PlayerPath")
        .arg(&exe)
        .creation_flags(0x0800_0000);
    Ok(command)
}

// On Windows PowerShell, a long-lived Xray child can inherit the helper's
// stderr handle. A file lets us wait for the helper without waiting for EOF.
fn capture_errors(command: &mut Command) -> std::io::Result<std::fs::File> {
    let diagnostics = tempfile::tempfile()?;
    command
        .stdout(Stdio::null())
        .stderr(diagnostics.try_clone()?);
    Ok(diagnostics)
}

fn read_errors(mut diagnostics: std::fs::File) -> String {
    let mut buffer = Vec::new();
    if diagnostics.rewind().is_ok() {
        let _ = diagnostics.take(8192).read_to_end(&mut buffer);
    }
    String::from_utf8_lossy(&buffer).trim().to_owned()
}

pub fn open_editor() -> Result<(), String> {
    helper("Edit")?
        .status()
        .map(|_| ())
        .map_err(|error| error.to_string())
}

pub fn change_profile(action: VlessAction) -> Result<String, String> {
    let (mode, link, message) = match action {
        VlessAction::Enable(link) => ("Enable", Some(link), "VLESS включён"),
        VlessAction::Disable => ("Disable", None, "VLESS отключён"),
        VlessAction::Reapply => ("Reapply", None, "Маршрут VLESS восстановлен"),
    };
    let mut command = helper(mode)?;
    let diagnostics = capture_errors(&mut command).map_err(|error| error.to_string())?;
    let mut process = command
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|error| error.to_string())?;
    let written = if let Some(link) = link {
        if let Some(mut input) = process.stdin.take() {
            input.write_all(link.trim().as_bytes())
        } else {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
    } else {
        Ok(())
    };
    let status = process.wait().map_err(|error| error.to_string())?;
    if !status.success() {
        return Err(format!(
            "Не удалось настроить VLESS. {}",
            read_errors(diagnostics)
        ));
    }
    written.map_err(|error| error.to_string())?;
    Ok(format!("{message}. Перезапустите SpotiShit."))
}

pub fn enabled() -> bool {
    Config::cache_dir().is_some_and(|cache| cache.join("vless").join("profile.dpapi").is_file())
}

fn start_proxy(mut command: Command) -> Result<u32, String> {
    let diagnostics = capture_errors(&mut command).map_err(|error| error.to_string())?;
    let status = command
        .stdin(Stdio::null())
        .status()
        .map_err(|error| error.to_string())?;
    if !status.success() {
        let detail = read_errors(diagnostics);
        return Err(if detail.is_empty() {
            "The VLESS proxy did not start.".into()
        } else {
            detail
        });
    }

    let cache = Config::cache_dir().ok_or("Не найдена папка с настройками VLESS.")?;
    std::fs::read_to_string(cache.join("vless").join("xray.pid"))
        .map_err(|error| error.to_string())?
        .trim()
        .parse::<u32>()
        .map_err(|error| error.to_string())
}

pub fn prepare() -> Result<(), String> {
    if !enabled() {
        return Ok(());
    }

    crate::soloist::process_job_name().map_err(|error| error.to_string())?;
    let pid = start_proxy(helper("Start")?)?;
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let xray = exe.with_file_name("xray").join("xray.exe");
    if let Err(error) = crate::soloist::adopt_local_process(pid, &xray) {
        log::warn!("{error}. Restarting the previous VLESS process.");
        let mut restart = helper("Restart")?;
        restart.args(["-PreviousPid", &pid.to_string()]);
        let pid = start_proxy(restart)?;
        crate::soloist::adopt_local_process(pid, &xray).map_err(|error| error.to_string())?;
    }

    std::env::set_var("SOCKS_PROXY", SOCKS);
    std::env::set_var("PSST_VLESS_ACTIVE", "1");
    Ok(())
}

pub fn show_startup_error(error: &str) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(window: isize, text: *const u16, caption: *const u16, style: u32) -> i32;
    }
    let text: Vec<u16> = format!("{error}\n\nОткрыть настройки VLESS?")
        .encode_utf16()
        .chain([0])
        .collect();
    let title: Vec<u16> = "SpotiShit · VLESS".encode_utf16().chain([0]).collect();
    let response = unsafe { MessageBoxW(0, text.as_ptr(), title.as_ptr(), 0x34) };
    if response == 6 {
        if let Err(error) = open_editor() {
            log::error!("{error}");
        }
    }
}
