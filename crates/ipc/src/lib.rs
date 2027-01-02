//! Local Unix Domain Socket IPC protocol shared by `miaotyped` and `miaotype`.
//!
//! Responses strictly omit transcript text, clipboard contents, credentials, and
//! window titles.

#[cfg(unix)]
use std::io::{BufRead, BufReader, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
#[cfg(unix)]
use std::time::Duration;

use miaotype_core::{Notice, SessionPhase, StatusSnapshot};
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
    ReloadLearning,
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
    /// Ping only. Older daemons do not report model readiness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asr_ready: Option<bool>,
}

impl IpcResponse {
    pub fn ok_status(status: StatusSnapshot) -> Self {
        Self {
            asr_ready: None,
            ok: true,
            exit_code: EXIT_OK,
            notice: None,
            message: None,
            status: Some(status),
        }
    }

    pub fn ok_notice(notice: Notice, status: Option<StatusSnapshot>) -> Self {
        Self {
            asr_ready: None,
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
            asr_ready: None,
            ok: false,
            exit_code: EXIT_BLOCKED,
            notice: Some(notice),
            message: Some(message.into()),
            status,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            asr_ready: None,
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

/// Non-sensitive status JSON payload formatted for Waybar `custom/*` modules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaybarStatus {
    pub text: String,
    pub alt: String,
    pub class: Vec<String>,
    pub tooltip: String,
}

/// Map an optional [`StatusSnapshot`] into a privacy-safe [`WaybarStatus`].
///
/// Never includes transcript text, clipboard contents, credentials, or window titles.
pub fn format_waybar_status(status: Option<&StatusSnapshot>) -> WaybarStatus {
    match status {
        None => WaybarStatus {
            text: "○".to_owned(),
            alt: "offline".to_owned(),
            class: vec!["miaotype-offline".to_owned()],
            tooltip: "MiaoType · 离线".to_owned(),
        },
        Some(snap) => match snap.phase {
            SessionPhase::Idle => WaybarStatus {
                text: "◈".to_owned(),
                alt: "idle".to_owned(),
                class: vec!["miaotype-idle".to_owned()],
                tooltip: "MiaoType · 就绪".to_owned(),
            },
            SessionPhase::Preparing | SessionPhase::Recording => WaybarStatus {
                text: "●".to_owned(),
                alt: "recording".to_owned(),
                class: vec!["miaotype-recording".to_owned()],
                tooltip: "MiaoType · 录音中…".to_owned(),
            },
            SessionPhase::Processing => WaybarStatus {
                text: "◌".to_owned(),
                alt: "processing".to_owned(),
                class: vec!["miaotype-processing".to_owned()],
                tooltip: "MiaoType · 整理中…".to_owned(),
            },
            SessionPhase::Delivering => WaybarStatus {
                text: "◌".to_owned(),
                alt: "processing".to_owned(),
                class: vec!["miaotype-processing".to_owned()],
                tooltip: "MiaoType · 投递中…".to_owned(),
            },
            SessionPhase::PendingDraft if snap.draft_risk_flagged => WaybarStatus {
                text: "⚠".to_owned(),
                alt: "risk".to_owned(),
                class: vec!["miaotype-risk".to_owned()],
                tooltip: "MiaoType · 草稿待核对".to_owned(),
            },
            SessionPhase::PendingDraft => WaybarStatus {
                text: "▤".to_owned(),
                alt: "pending".to_owned(),
                class: vec!["miaotype-pending".to_owned()],
                tooltip: "MiaoType · 草稿待取".to_owned(),
            },
        },
    }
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
#[cfg(unix)]
pub fn send_request(socket_path: &Path, request: IpcRequest) -> Result<IpcResponse, IpcError> {
    send_request_with_timeout(
        socket_path,
        request,
        Duration::from_millis(DEFAULT_IPC_TIMEOUT_MS),
    )
}

#[cfg(unix)]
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
    #[cfg(unix)]
    use std::os::unix::net::UnixListener;
    #[cfg(unix)]
    use std::thread;

    #[cfg(unix)]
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

    #[cfg(unix)]
    #[test]
    fn missing_socket_reports_offline() {
        let missing = Path::new("/tmp/miaotype-definitely-missing-socket-9999.sock");
        assert!(matches!(
            send_request(missing, IpcRequest::Ping),
            Err(IpcError::Offline)
        ));
    }

    #[test]
    fn format_waybar_status_maps_all_phases_without_leaking_content() {
        let make = |phase: SessionPhase, risk: bool| StatusSnapshot {
            phase,
            active_session_id: Some(SessionId(42)),
            recording_elapsed_ms: Some(1_000),
            draft_remaining_ttl_ms: Some(30_000),
            draft_editing: false,
            draft_risk_flagged: risk,
            delivery_attempts: 0,
        };

        let cases = [
            (None, "offline", "miaotype-offline"),
            (
                Some(make(SessionPhase::Idle, false)),
                "idle",
                "miaotype-idle",
            ),
            (
                Some(make(SessionPhase::Preparing, false)),
                "recording",
                "miaotype-recording",
            ),
            (
                Some(make(SessionPhase::Recording, false)),
                "recording",
                "miaotype-recording",
            ),
            (
                Some(make(SessionPhase::Processing, false)),
                "processing",
                "miaotype-processing",
            ),
            (
                Some(make(SessionPhase::PendingDraft, false)),
                "pending",
                "miaotype-pending",
            ),
            (
                Some(make(SessionPhase::PendingDraft, true)),
                "risk",
                "miaotype-risk",
            ),
        ];

        for (snap, expected_alt, expected_class) in cases {
            let wb = format_waybar_status(snap.as_ref());
            assert_eq!(wb.alt, expected_alt);
            assert_eq!(wb.class, vec![expected_class.to_owned()]);
            let json = serde_json::to_string(&wb).unwrap();
            assert!(!json.contains("session_id"));
            assert!(wb.tooltip.starts_with("MiaoType"));
        }
    }
}
