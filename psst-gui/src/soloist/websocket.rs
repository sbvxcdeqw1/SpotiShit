use std::{ffi::c_void, io, ptr::NonNull, time::Instant};

use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use windows::{
    core::{w, PCWSTR},
    Win32::Networking::WinHttp::{
        WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
        WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
        WinHttpWebSocketCompleteUpgrade, WinHttpWebSocketReceive, WinHttpWebSocketSend,
        WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
        WINHTTP_WEB_SOCKET_BUFFER_TYPE, WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE,
        WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
    },
};

use crate::error::Error;

struct Handle(NonNull<c_void>);

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self, Error> {
        NonNull::new(raw).map(Self).ok_or_else(|| {
            Error::WebApiError(format!(
                "Не удалось подключиться к Soloist: {}",
                io::Error::last_os_error()
            ))
        })
    }

    fn raw(&self) -> *mut c_void {
        self.0.as_ptr()
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.raw()) };
    }
}

pub(super) struct Connection {
    socket: Handle,
    _host: Handle,
    _session: Handle,
}

impl Connection {
    pub(super) fn connect(port: u16) -> Result<Self, Error> {
        unsafe {
            let session = Handle::new(WinHttpOpen(
                w!("SpotiShit"),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ))?;
            WinHttpSetTimeouts(session.raw(), 1000, 1000, 1000, 1000).map_err(windows_error)?;
            let host = Handle::new(WinHttpConnect(session.raw(), w!("127.0.0.1"), port, 0))?;
            let request = Handle::new(WinHttpOpenRequest(
                host.raw(),
                w!("GET"),
                w!("/"),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                Default::default(),
            ))?;
            WinHttpSetOption(
                Some(request.raw()),
                WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET,
                None,
            )
            .map_err(windows_error)?;
            WinHttpSendRequest(request.raw(), None, None, 0, 0, 0).map_err(windows_error)?;
            WinHttpReceiveResponse(request.raw(), std::ptr::null_mut()).map_err(windows_error)?;
            let socket = Handle::new(WinHttpWebSocketCompleteUpgrade(request.raw(), None))?;
            Ok(Self {
                socket,
                _host: host,
                _session: session,
            })
        }
    }

    pub(super) fn request<T: DeserializeOwned>(
        &mut self,
        name: &str,
        argument: Option<(&str, u8)>,
        event: &str,
        deadline: Instant,
    ) -> Result<T, Error> {
        let mut command = json!({"type": "command", "command": name});
        if let Some((field, value)) = argument {
            command[field] = value.into();
        }
        let bytes = serde_json::to_vec(&command)?;
        check(unsafe {
            WinHttpWebSocketSend(
                self.socket.raw(),
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                Some(&bytes),
            )
        })?;

        self.wait_for(Some(name), event, deadline)
    }

    pub(super) fn initial_state<T: DeserializeOwned>(
        &mut self,
        deadline: Instant,
    ) -> Result<T, Error> {
        self.wait_for(None, "playback_state", deadline)
    }

    fn wait_for<T: DeserializeOwned>(
        &mut self,
        command: Option<&str>,
        event: &str,
        deadline: Instant,
    ) -> Result<T, Error> {
        loop {
            let value = self.receive(deadline)?;
            let kind = value["type"].as_str();
            if kind == Some(event)
                && (event != "command_result" || value["command"].as_str() == command)
            {
                return Ok(serde_json::from_value(value)?);
            }
            if kind == Some("error") {
                return Err(Error::WebApiError(
                    value["message"]
                        .as_str()
                        .unwrap_or("Ошибка Soloist.")
                        .to_owned(),
                ));
            }
            if command.is_none()
                && kind == Some("auth_state")
                && value["logged_in"].as_bool() == Some(false)
            {
                return Err(Error::WebApiError(
                    "Сначала подключите Soloist к Spotify.".into(),
                ));
            }
        }
    }

    fn receive(&mut self, deadline: Instant) -> Result<Value, Error> {
        let mut message = Vec::new();
        let mut buffer = [0u8; 8192];
        while Instant::now() < deadline {
            let mut size = 0;
            let mut kind = WINHTTP_WEB_SOCKET_BUFFER_TYPE::default();
            check(unsafe {
                WinHttpWebSocketReceive(
                    self.socket.raw(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    &mut size,
                    &mut kind,
                )
            })?;
            message.extend_from_slice(&buffer[..size as usize]);
            if kind == WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE {
                return Ok(serde_json::from_slice(&message)?);
            }
            if kind != WINHTTP_WEB_SOCKET_UTF8_FRAGMENT_BUFFER_TYPE || message.len() > 1024 * 1024 {
                return Err(Error::WebApiError(
                    "Не удалось прочитать ответ Soloist.".into(),
                ));
            }
        }
        Err(Error::WebApiError("Soloist не ответил вовремя.".into()))
    }
}

fn check(code: u32) -> Result<(), Error> {
    if code == 0 {
        Ok(())
    } else {
        Err(Error::WebApiError(format!(
            "Ошибка связи с Soloist ({code})."
        )))
    }
}

fn windows_error(error: windows::core::Error) -> Error {
    Error::WebApiError(format!("Ошибка связи с Soloist: {error}"))
}
