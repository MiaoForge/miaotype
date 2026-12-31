use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use miaotype_core::{BlockedReason, Notice, SessionId, SessionPhase, StatusSnapshot};
use miaotype_ipc::{
    EXIT_BLOCKED, EXIT_DAEMON_OFFLINE, EXIT_OK, EXIT_USAGE, IpcRequest, IpcResponse,
};

fn unique_sock_path(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "miaotype-cli-it-{label}-{}-{nanos}.sock",
        std::process::id()
    ))
}

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_miaotype")
}

#[test]
fn cli_roundtrips_all_commands_and_exit_codes_against_mock_server() {
    let sock = unique_sock_path("all");
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).expect("bind mock unix socket");

    let seen: Arc<Mutex<Vec<IpcRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_srv = Arc::clone(&seen);

    let expected_requests = vec![
        IpcRequest::Start,
        IpcRequest::Stop,
        IpcRequest::Toggle,
        IpcRequest::CommandToggle,
        IpcRequest::Cancel,
        IpcRequest::Status,
        IpcRequest::Status,
        IpcRequest::Show,
        IpcRequest::Paste,
        IpcRequest::Discard,
        IpcRequest::OpenSettings,
        IpcRequest::Start, // returns EXIT_BLOCKED
    ];
    let count = expected_requests.len();

    let server = thread::spawn(move || {
        for idx in 0..count {
            let (stream, _) = listener.accept().expect("accept client");
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).expect("read request");
            let req: IpcRequest = serde_json::from_str(line.trim()).expect("parse request");
            seen_srv.lock().unwrap().push(req);

            let resp = if idx == count - 1 {
                IpcResponse::blocked(
                    Notice::Blocked(BlockedReason::Busy),
                    "busy: processing active session",
                    None,
                )
            } else if req == IpcRequest::Status {
                IpcResponse::ok_status(StatusSnapshot {
                    phase: SessionPhase::Idle,
                    active_session_id: Some(SessionId(3)),
                    recording_elapsed_ms: None,
                    draft_remaining_ttl_ms: None,
                    draft_editing: false,
                    draft_risk_flagged: false,
                    delivery_attempts: 0,
                })
            } else {
                IpcResponse::ok_notice(Notice::Cancelled, None)
            };

            let mut writer = &stream;
            writer
                .write_all(serde_json::to_string(&resp).unwrap().as_bytes())
                .unwrap();
            writer.write_all(b"\n").unwrap();
        }
    });

    for args in [
        vec!["start"],
        vec!["stop"],
        vec!["toggle"],
        vec!["command"],
        vec!["cancel"],
        vec!["status"],
        vec!["status", "--json"],
        vec!["show"],
        vec!["paste"],
        vec!["discard"],
        vec!["settings"],
    ] {
        let out = Command::new(bin_path())
            .env("MIAOTYPE_SOCKET", &sock)
            .args(&args)
            .output()
            .expect("run miaotype");
        assert_eq!(
            out.status.code(),
            Some(EXIT_OK),
            "command {args:?} failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        if args == vec!["status", "--json"] {
            let v: serde_json::Value =
                serde_json::from_slice(&out.stdout).expect("valid status json");
            assert_eq!(v["status"]["phase"], "Idle");
        }
    }

    let blocked_out = Command::new(bin_path())
        .env("MIAOTYPE_SOCKET", &sock)
        .arg("start")
        .output()
        .expect("run blocked start");
    assert_eq!(blocked_out.status.code(), Some(EXIT_BLOCKED));

    server.join().expect("mock server join");
    assert_eq!(*seen.lock().unwrap(), expected_requests);
    let _ = std::fs::remove_file(&sock);
}

#[test]
fn cli_reports_offline_and_usage_exit_codes() {
    let missing_sock = unique_sock_path("offline");
    let out = Command::new(bin_path())
        .env("MIAOTYPE_SOCKET", &missing_sock)
        .arg("status")
        .output()
        .expect("run offline status");
    assert_eq!(out.status.code(), Some(EXIT_DAEMON_OFFLINE));

    let bad = Command::new(bin_path())
        .arg("no-such-cmd")
        .output()
        .expect("run invalid cmd");
    assert_eq!(bad.status.code(), Some(EXIT_USAGE));
}

#[test]
fn cli_doctor_json_never_opens_mic_or_uses_network() {
    let missing_sock = unique_sock_path("doctor-offline");
    let out = Command::new(bin_path())
        .env("MIAOTYPE_SOCKET", &missing_sock)
        .args(["doctor", "--json"])
        .output()
        .expect("run doctor --json");
    assert_eq!(out.status.code(), Some(EXIT_OK));

    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid doctor json");
    assert_eq!(v["mic_opened"], false);
    assert_eq!(v["network_used"], false);
    let checks = v["checks"].as_array().expect("checks array");
    assert!(checks.iter().any(|c| c["name"] == "audio_capture_path"));
    assert!(checks.iter().any(|c| c["name"] == "asr_model_dir"));
    assert!(checks.iter().any(|c| c["name"] == "asr_runtime"));
    assert!(checks.iter().any(|c| c["name"] == "layer_shell"));
    assert!(
        checks
            .iter()
            .any(|c| c["name"] == "daemon_ipc" && c["status"] == "unavailable")
    );
}

#[test]
fn cli_glossary_add_alias_list_updates_config_and_handles_offline_daemon() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "miaotype-cli-glossary-{}-{nanos}",
        std::process::id()
    ));
    let cfg_path = dir.join("config.toml");
    let missing_sock = unique_sock_path("glossary-offline");

    let add_out = Command::new(bin_path())
        .args([
            "glossary",
            "add",
            "SystemVerilog",
            "--config",
            cfg_path.to_str().unwrap(),
            "--socket",
            missing_sock.to_str().unwrap(),
        ])
        .output()
        .expect("run glossary add");
    assert_eq!(add_out.status.code(), Some(EXIT_OK));

    let alias_out = Command::new(bin_path())
        .args([
            "glossary",
            "alias",
            "Typelise",
            "Typeless",
            "--config",
            cfg_path.to_str().unwrap(),
            "--socket",
            missing_sock.to_str().unwrap(),
        ])
        .output()
        .expect("run glossary alias");
    assert_eq!(alias_out.status.code(), Some(EXIT_OK));

    let list_out = Command::new(bin_path())
        .args(["glossary", "list", "--config", cfg_path.to_str().unwrap()])
        .output()
        .expect("run glossary list");
    assert_eq!(list_out.status.code(), Some(EXIT_OK));
    let stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(stdout.contains("SystemVerilog"));
    assert!(stdout.contains("Typeless"));
    assert!(stdout.contains("Typelise -> Typeless"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_models_list_prints_builtin_catalog_and_status() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "miaotype-cli-models-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("Qwen3-1.7B-Q4_K_M.gguf"), b"stub").unwrap();

    let out = Command::new(bin_path())
        .args(["models", "list", "--models-dir", dir.to_str().unwrap()])
        .output()
        .expect("run models list");
    assert_eq!(out.status.code(), Some(EXIT_OK));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("qwen3-asr-0.6b-int8"));
    assert!(stdout.contains("qwen3-4b-instruct-2507-q4_k_m"));
    assert!(stdout.contains("qwen3-1.7b-q4_k_m"));
    assert!(stdout.contains("INSTALLED"));
    assert!(stdout.contains("MISSING"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_settings_supports_socket_override_and_reports_offline() {
    let missing_sock = unique_sock_path("settings-offline");
    let out = Command::new(bin_path())
        .args(["settings", "--socket", missing_sock.to_str().unwrap()])
        .output()
        .expect("run settings offline");
    assert_eq!(out.status.code(), Some(EXIT_DAEMON_OFFLINE));
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("offline"),
        "expected clear offline hint, got: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn cli_capabilities_json_reports_four_states_without_opening_mic_or_clipboard() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("miaotype-cli-caps-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_path = dir.join("config.toml");
    std::fs::write(&cfg_path, "quick_paste_enabled = false\n").unwrap();

    let out = Command::new(bin_path())
        .args([
            "capabilities",
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .expect("run miaotype capabilities --json");
    assert_eq!(out.status.code(), Some(EXIT_OK));

    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("valid capabilities json");
    assert_eq!(v["mic_opened"], false);
    assert_eq!(v["clipboard_touched"], false);
    assert_eq!(v["auto_paste_safe"], false);

    let caps = v["capabilities"].as_array().expect("capabilities array");
    for id in [
        "non_activating_overlay",
        "audio_capture",
        "focus_tracking",
        "primary_selection",
        "clipboard_safety",
        "quick_paste_trigger",
        "global_shortcuts",
        "session_lock_monitor",
        "media_pause",
    ] {
        assert!(
            caps.iter().any(|c| c["id"] == id),
            "missing capability entry `{id}`"
        );
    }

    // Static probes MUST NEVER claim verified audio capture or paste delivery.
    let audio = caps.iter().find(|c| c["id"] == "audio_capture").unwrap();
    assert_eq!(audio["verified"], false);
    let paste = caps
        .iter()
        .find(|c| c["id"] == "quick_paste_trigger")
        .unwrap();
    assert_eq!(paste["verified"], false);
    let overlay = caps
        .iter()
        .find(|c| c["id"] == "non_activating_overlay")
        .unwrap();
    assert_eq!(overlay["verified"], false);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn capabilities_bounds_stalled_bus_handshake_and_ignores_headless_tools() {
    let dir = unique_sock_path("stall");
    std::fs::create_dir(&dir).unwrap();
    let addr = dir.join("bus");
    let _listener = UnixListener::bind(&addr).unwrap();
    let bus = format!("unix:path={}", addr.display());
    for name in ["wl-paste", "wl-copy", "wtype", "hyprctl"] {
        std::os::unix::fs::symlink("/bin/false", dir.join(name)).unwrap();
    }
    let mut child = Command::new(bin_path())
        .env_clear()
        .env("HOME", &dir)
        .env("PATH", &dir)
        .env("DBUS_SESSION_BUS_ADDRESS", &bus)
        .env("DBUS_SYSTEM_BUS_ADDRESS", &bus)
        .args(["capabilities", "--json"])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("capability probe hung on D-Bus authentication");
        }
        thread::sleep(std::time::Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert!(out.status.success());
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["auto_paste_safe"], false);
    for id in ["focus_tracking", "clipboard_safety", "quick_paste_trigger"] {
        let entry = report["capabilities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap();
        assert_eq!(entry["status"], "unsupported");
    }
}
