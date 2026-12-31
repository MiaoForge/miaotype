//! Local Unix Domain Socket IPC protocol shared by `miaotyped` and `miaotype`.
//!
//! Responses strictly omit transcript text, clipboard contents, credentials, and
//! window titles.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use miaotype_core::{Notice, StatusSnapshot};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const DEFAULT_IPC_TIMEOUT_MS: u64 = 2_000;

/// Exit codes shared between the daemon response and `miaotype` CLI.
pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_DAEMON_OFFLINE: i32 = 3;
pub const EXIT_BLOCKED: i32 = 4;
pub const EXIT_ERROR: i32 = 1;

/// Commands sent from `miaotype` CLI to `miaotyped`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpcRequest {
    Start,
    Stop,
    Toggle,
    CommandToggle,
    Cancel,
    Status,
    Show,
    Paste,
    Discard,
    ReloadGlossary,
    ReloadConfig,
    OpenSettings,
    Ping,
}

/// Non-sensitive response returned by `miaotyped`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcResponse {
    pub ok: bool,
    pub exit_code: i32,
    #[serde(default)]
    pub notice: Option<Notice>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub status: Option<StatusSnapshot>,
}

impl IpcResponse {
    pub fn ok_status(status: StatusSnapshot) -> Self {
        Self {
            ok: true,
            exit_code: EXIT_OK,
            notice: None,
            message: None,
            status: Some(status),
        }
    }

    pub fn ok_notice(notice: Notice, status: Option<StatusSnapshot>) -> Self {
        Self {
            ok: true,
            exit_code: EXIT_OK,
            notice: Some(notice),
            message: None,
            status,
        }
    }

    pub fn blocked(
        notice: Notice,
        message: impl Into<String>,
        status: Option<StatusSnapshot>,
    ) -> Self {
        Self {
            ok: false,
            exit_code: EXIT_BLOCKED,
            notice: Some(notice),
            message: Some(message.into()),
            status,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            ok: false,
            exit_code: EXIT_ERROR,
            notice: None,
            message: Some(message.into()),
            status: None,
        }
    }
}

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("daemon socket is offline or unreachable")]
    Offline,
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC serialization error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Resolve the Unix socket path (`MIAOTYPE_SOCKET` override or `$XDG_RUNTIME_DIR/miaotype/miaotyped.sock`).
pub fn default_socket_path() -> PathBuf {
    if let Some(override_path) = std::env::var_os("MIAOTYPE_SOCKET")
        && !override_path.is_empty()
    {
        return PathBuf::from(override_path);
    }
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR")
        && !runtime_dir.is_empty()
    {
        return PathBuf::from(runtime_dir)
            .join("miaotype")
            .join("miaotyped.sock");
    }
    let uid = std::env::var("UID").unwrap_or_else(|_| "unknown".to_owned());
    PathBuf::from(format!("/tmp/miaotype-{uid}/miaotyped.sock"))
}

/// Send a single newline-delimited JSON request over a local Unix socket.
pub fn send_request(socket_path: &Path, request: IpcRequest) -> Result<IpcResponse, IpcError> {
    send_request_with_timeout(
        socket_path,
        request,
        Duration::from_millis(DEFAULT_IPC_TIMEOUT_MS),
    )
}

pub fn send_request_with_timeout(
    socket_path: &Path,
    request: IpcRequest,
    timeout: Duration,
) -> Result<IpcResponse, IpcError> {
    let mut stream = UnixStream::connect(socket_path).map_err(|err| match err.kind() {
        std::io::ErrorKind::NotFound
        | std::io::ErrorKind::ConnectionRefused
        | std::io::ErrorKind::ConnectionReset => IpcError::Offline,
        _ => IpcError::Io(err),
    })?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;

    let mut payload = serde_json::to_vec(&request)?;
    payload.push(b'\n');
    stream.write_all(&payload)?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader.read_line(&mut line)?;
    if n == 0 {
        return Err(IpcError::Offline);
    }
    let response: IpcResponse = serde_json::from_str(line.trim_end())?;
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use miaotype_core::{SessionId, SessionPhase};
    use std::os::unix::net::UnixListener;
    use std::thread;

    #[test]
    fn roundtrips_request_and_response_over_unix_socket() {
        let dir = std::env::temp_dir().join(format!("miaotype-ipc-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let sock = dir.join("test.sock");
        let _ = std::fs::remove_file(&sock);

        let listener = UnixListener::bind(&sock).unwrap();
        let handle = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req: IpcRequest = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(req, IpcRequest::Status);

            let resp = IpcResponse::ok_status(StatusSnapshot {
                phase: SessionPhase::Recording,
                active_session_id: Some(SessionId(7)),
                recording_elapsed_ms: Some(1200),
                draft_remaining_ttl_ms: None,
                draft_editing: false,
                draft_risk_flagged: false,
                delivery_attempts: 0,
            });
            let mut writer = &stream;
            writer
                .write_all(serde_json::to_string(&resp).unwrap().as_bytes())
                .unwrap();
            writer.write_all(b"\n").unwrap();
        });

        let resp = send_request(&sock, IpcRequest::Status).unwrap();
        assert!(resp.ok);
        assert_eq!(resp.exit_code, EXIT_OK);
        assert_eq!(resp.status.unwrap().phase, SessionPhase::Recording);

        handle.join().unwrap();
        let _ = std::fs::remove_file(&sock);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn missing_socket_reports_offline() {
        let missing = Path::new("/tmp/miaotype-definitely-missing-socket-9999.sock");
        assert!(matches!(
            send_request(missing, IpcRequest::Ping),
            Err(IpcError::Offline)
        ));
    }
}
