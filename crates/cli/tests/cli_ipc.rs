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

#[test]
fn cli_learning_subcommands_manage_isolated_store_and_fail_closed_on_corrupt_json() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "miaotype-cli-learning-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_path = dir.join("config.toml");
    let learn_path = dir.join("learning.json");
    let sock = dir.join("daemon.sock");

    let mut cfg = miaotype_core::Config::default();
    cfg.glossary.terms.push("Vivado".to_owned());
    cfg.glossary
        .aliases
        .insert("维瓦多".to_owned(), "Vivado".to_owned());
    miaotype_core::save_config_to_toml_file(&cfg_path, &cfg).unwrap();

    // Seed an active auto rule with Unix time + a legacy candidate without Unix time.
    let mut store = miaotype_core::LearningStore::default();
    store.record_auto_correction_with_meta(
        &cfg.glossary,
        "海普兰",
        "Hyprland",
        miaotype_core::LearningSource::DraftEdit,
        10,
        1_700_000_001_000,
        2,
    );
    store.record_auto_correction_with_meta(
        &cfg.glossary,
        "海普兰",
        "Hyprland",
        miaotype_core::LearningSource::AtspiWatch,
        20,
        1_700_000_002_000,
        2,
    );
    store.candidates.insert(
        "昆山\u{001f}Qwen3".to_owned(),
        miaotype_core::CandidateEntry {
            from: "昆山".to_owned(),
            to: "Qwen3".to_owned(),
            count: 1,
            last_seen_ms: 42,
        },
    );
    store.save_atomic(&learn_path).unwrap();

    // Mock daemon accepting 5 ReloadLearning requests (pause, resume, revoke, ignore, clear).
    let listener = UnixListener::bind(&sock).unwrap();
    let seen = Arc::new(Mutex::new(Vec::<IpcRequest>::new()));
    let seen_srv = Arc::clone(&seen);
    let srv = thread::spawn(move || {
        for _ in 0..5 {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req: IpcRequest = serde_json::from_str(line.trim()).unwrap();
            seen_srv.lock().unwrap().push(req);
            let resp = IpcResponse::ok_notice(Notice::Cancelled, None);
            let mut w = &stream;
            w.write_all(serde_json::to_string(&resp).unwrap().as_bytes())
                .unwrap();
            w.write_all(b"\n").unwrap();
        }
    });

    // 1. `learning list --json` shows source, state, count, UTC time, and "未知" for legacy.
    let list_out = Command::new(bin_path())
        .args([
            "learning",
            "list",
            "--learning",
            learn_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(list_out.status.code(), Some(EXIT_OK));
    let json: serde_json::Value = serde_json::from_slice(&list_out.stdout).unwrap();
    assert_eq!(json["paused"], false);
    assert_eq!(json["manual_terms_count"], 1);
    assert_eq!(json["manual_aliases_count"], 1);
    let rules = json["rules"].as_array().unwrap();
    assert!(rules.iter().any(|r| r["from"] == "海普兰"
        && r["state"] == "active"
        && r["source"] == "atspi_watch"
        && r["count"] == 2
        && r["last_seen"].as_str().unwrap().contains("UTC")));
    assert!(rules.iter().any(|r| r["from"] == "昆山"
        && r["state"] == "candidate"
        && r["source"] == "legacy_unknown"
        && r["last_seen"] == "未知"));

    // 2. pause -> resume -> revoke -> ignore -> clear all reload daemon and preserve manual config.
    for args in [
        vec!["learning", "pause"],
        vec!["learning", "resume"],
        vec!["learning", "revoke", "海普兰"],
        vec!["learning", "ignore", "昆山", "Qwen3"],
        vec!["learning", "clear"],
    ] {
        let mut full: Vec<&str> = args;
        full.extend([
            "--learning",
            learn_path.to_str().unwrap(),
            "--socket",
            sock.to_str().unwrap(),
        ]);
        let out = Command::new(bin_path()).args(&full).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(EXIT_OK),
            "failed args={full:?}: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    srv.join().unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![IpcRequest::ReloadLearning; 5]);

    // Manual config.toml MUST stay intact after clear.
    let cfg_after = miaotype_core::Config::from_toml_file(&cfg_path).unwrap();
    assert_eq!(
        cfg_after.glossary.aliases.get("维瓦多").map(String::as_str),
        Some("Vivado")
    );
    assert!(cfg_after.glossary.terms.contains(&"Vivado".to_owned()));

    // 3. Corrupted learning.json fails closed with non-zero exit code and does NOT overwrite!
    std::fs::write(&learn_path, "{broken").unwrap();
    let bad_out = Command::new(bin_path())
        .args([
            "learning",
            "pause",
            "--learning",
            learn_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_ne!(bad_out.status.code(), Some(EXIT_OK));
    assert_eq!(std::fs::read_to_string(&learn_path).unwrap(), "{broken");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_learning_list_reconciles_manual_conflict_without_mutating_disk() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "miaotype-cli-learning-conflict-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_path = dir.join("config.toml");
    let learn_path = dir.join("learning.json");

    let manual_toml =
        "[glossary]\nterms=[\"Hyprland\"]\n[glossary.aliases]\n\"海普兰\"=\"Manual\"\n";
    std::fs::write(&cfg_path, manual_toml).unwrap();
    let raw_learning = serde_json::json!({
        "rules": {
            "a": {
                "from": "海普兰",
                "to": "Hyprland",
                "source": "draft_edit",
                "state": "active",
                "count": 2
            }
        }
    })
    .to_string();
    std::fs::write(&learn_path, &raw_learning).unwrap();

    let out = Command::new(bin_path())
        .args([
            "learning",
            "list",
            "--learning",
            learn_path.to_str().unwrap(),
            "--config",
            cfg_path.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(EXIT_OK));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let rules = json["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0]["from"], "海普兰");
    assert_eq!(rules[0]["to"], "Hyprland");
    assert_eq!(rules[0]["state"], "conflict");

    // Read-only `list` must not rewrite `learning.json`.
    assert_eq!(std::fs::read_to_string(&learn_path).unwrap(), raw_learning);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cli_learning_concurrent_ignore_preserves_all_entries() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "miaotype-cli-learning-concurrent-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let learn_path = dir.join("learning.json");
    let sock_path = dir.join("absent.sock");

    let total = 12usize;
    let next_idx = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let mut handles = Vec::new();
    for _ in 0..5 {
        let next_idx = Arc::clone(&next_idx);
        let learn_path = learn_path.clone();
        let sock_path = sock_path.clone();
        handles.push(thread::spawn(move || {
            loop {
                let i = next_idx.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if i >= total {
                    break;
                }
                let word = format!("word{i}");
                let out = Command::new(bin_path())
                    .args([
                        "learning",
                        "ignore",
                        &word,
                        "Term",
                        "--learning",
                        learn_path.to_str().unwrap(),
                        "--socket",
                        sock_path.to_str().unwrap(),
                    ])
                    .output()
                    .unwrap();
                assert_eq!(
                    out.status.code(),
                    Some(EXIT_OK),
                    "ignore {word} failed: stderr={}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    let store = miaotype_core::LearningStore::load_or_error(&learn_path).unwrap();
    assert_eq!(store.rules.len(), total);
    assert_eq!(store.ignored_pairs.len(), total);
    for i in 0..total {
        assert!(store.is_ignored(&format!("word{i}"), "Term"));
    }

    let _ = std::fs::remove_dir_all(&dir);
}
