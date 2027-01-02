//! Headless end-to-end integration tests for `DaemonRuntime` + Unix Socket IPC.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use miaotype_app::runtime::{
    DaemonRuntime, RuntimeDeps, UiCommand, UiSink, UiSnapshot, serve_unix_socket,
};
use miaotype_asr::FakeAsrEngine;
use miaotype_audio::FakeAudioCapture;
use miaotype_core::{Config, FakePolishProvider, SessionPhase};
use miaotype_delivery::FakeDeliveryBackend;
use miaotype_ipc::{EXIT_BLOCKED, EXIT_OK, IpcRequest, send_request};

struct CollectingUiSink {
    events: Mutex<Vec<UiSnapshot>>,
    cv: Condvar,
}

impl CollectingUiSink {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            cv: Condvar::new(),
        })
    }

    fn wait_for<F>(&self, timeout: Duration, predicate: F) -> UiSnapshot
    where
        F: Fn(&UiSnapshot) -> bool,
    {
        let mut guard = self.events.lock().unwrap();
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if let Some(found) = guard.iter().rev().find(|s| predicate(s)) {
                return found.clone();
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                panic!(
                    "timed out waiting for UI snapshot; seen {} events: {:?}",
                    guard.len(),
                    *guard
                );
            }
            let (next, _) = self.cv.wait_timeout(guard, deadline - now).unwrap();
            guard = next;
        }
    }

    fn all(&self) -> Vec<UiSnapshot> {
        self.events.lock().unwrap().clone()
    }
}

impl UiSink for CollectingUiSink {
    fn send(&self, snapshot: UiSnapshot) {
        self.events.lock().unwrap().push(snapshot);
        self.cv.notify_all();
    }
}

fn unique_socket(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "miaotype-app-it-{label}-{}-{nanos}.sock",
        std::process::id()
    ))
}

fn speech_pcm() -> Vec<Vec<f32>> {
    // 0.3s of audible tone at 16kHz so silence trimmer retains it.
    vec![vec![0.25f32; 4_800]]
}

#[test]
fn full_pending_draft_flow_over_unix_socket_with_edit_selection_and_full_copy() {
    let sock = unique_socket("pending-flow");
    let sink = CollectingUiSink::new();
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let asr = FakeAsrEngine::returning("检查一下 xdc 文件");
    let polish = FakePolishProvider::returning("检查一下 XDC 文件。");
    let delivery = FakeDeliveryBackend::new();
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            auto_expand_draft: false, // test strict collapsed capsule privacy mode
            ..Config::default()
        }, // quick_paste_enabled = false
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio.clone()),
        asr: Arc::new(asr),
        polish: Some(Arc::new(polish)),
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: clock_fn,
    });

    let stop = Arc::new(AtomicBool::new(false));
    let srv_rt = rt.clone();
    let srv_sock = sock.clone();
    let srv_stop = Arc::clone(&stop);
    let srv = thread::spawn(move || serve_unix_socket(&srv_rt, &srv_sock, srv_stop).unwrap());

    // Wait for socket creation.
    for _ in 0..40 {
        if sock.exists() {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    // 1. Start -> FirstFrame emits CapsuleRecording.
    let start = send_request(&sock, IpcRequest::Start).unwrap();
    assert_eq!(start.exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsuleRecording { .. })
    });
    assert_eq!(audio.active_streams(), 1);

    // 2. Stop -> Processing -> PendingDraft (text strictly hidden in CapsulePending!).
    let stop_resp = send_request(&sock, IpcRequest::Stop).unwrap();
    assert_eq!(stop_resp.exit_code, EXIT_OK);
    let pending = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::CapsulePending {
                risk_flagged: false,
                ..
            }
        )
    });
    assert!(!format!("{pending:?}").contains("XDC"));
    assert_eq!(audio.active_streams(), 0);
    assert_eq!(delivery.paste_count(), 0);

    // 3. Show -> ExpandedDraftBar with original & polished text.
    let show = send_request(&sock, IpcRequest::Show).unwrap();
    assert_eq!(show.exit_code, EXIT_OK);
    let expanded = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    match expanded {
        UiSnapshot::ExpandedDraftBar {
            text,
            original_text,
            ..
        } => {
            assert_eq!(text, "检查一下 XDC 文件。");
            assert_eq!(original_text, "检查一下 xdc 文件");
        }
        _ => unreachable!(),
    }

    // 4. Inline edit preserves original_text.
    rt.handle_ui_command(UiCommand::UpdateText("手改后的 XDC 草稿".to_owned()));
    sink.wait_for(Duration::from_secs(1), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { text, original_text, .. }
            if text == "手改后的 XDC 草稿" && original_text == "检查一下 xdc 文件")
    });

    // 5. Selection copy retains draft.
    rt.handle_ui_command(UiCommand::CopySelection);
    let status_after_sel = send_request(&sock, IpcRequest::Status).unwrap();
    assert_eq!(
        status_after_sel.status.unwrap().phase,
        SessionPhase::PendingDraft
    );

    // 6. Full copy writes edited text to clipboard and clears draft.
    rt.handle_ui_command(UiCommand::CopyFull);
    assert_eq!(
        delivery.clipboard_text().as_deref(),
        Some("手改后的 XDC 草稿")
    );
    let status_after_full = send_request(&sock, IpcRequest::Status).unwrap();
    assert_eq!(status_after_full.status.unwrap().phase, SessionPhase::Idle);

    stop.store(true, Ordering::Release);
    srv.join().unwrap();
    rt.shutdown();
}

#[test]
fn risk_flagged_entity_value_swap_blocks_quick_paste_and_lands_in_pending_capsule() {
    let sink = CollectingUiSink::new();
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let asr = FakeAsrEngine::returning("staging 15 秒，prod 50 秒");
    let polish = FakePolishProvider::returning("staging 50 秒，prod 15 秒");
    let delivery = FakeDeliveryBackend::new();

    let cfg = Config {
        quick_paste_enabled: true,
        auto_expand_draft: false,
        ..Config::default()
    };

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio),
        asr: Arc::new(asr),
        polish: Some(Arc::new(polish)),
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 1_000),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);

    let pending = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::CapsulePending {
                risk_flagged: true,
                ..
            }
        )
    });
    assert!(matches!(
        pending,
        UiSnapshot::CapsulePending {
            risk_flagged: true,
            ..
        }
    ));
    assert_eq!(
        delivery.paste_count(),
        0,
        "risk-flagged draft must never auto-paste"
    );
}

#[test]
fn cancel_during_processing_discards_late_asr_result() {
    let sink = CollectingUiSink::new();
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let release_asr = Arc::new((Mutex::new(false), Condvar::new()));
    let gate = Arc::clone(&release_asr);
    let asr = FakeAsrEngine::from_fn(move |_| {
        let (lock, cv) = &*gate;
        let mut ready = lock.lock().unwrap();
        while !*ready {
            ready = cv.wait(ready).unwrap();
        }
        Ok("不应该出现的迟到转写".to_owned())
    });
    let delivery = FakeDeliveryBackend::new();

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: true,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio),
        asr: Arc::new(asr),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 500),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsuleProcessing)
    });

    // Cancel while ASR is blocked.
    assert_eq!(rt.handle_ipc(IpcRequest::Cancel).exit_code, EXIT_OK);
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::Idle
    );

    // Release delayed ASR result; it MUST be discarded.
    {
        let (lock, cv) = &*release_asr;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    thread::sleep(Duration::from_millis(80));

    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::Idle
    );
    assert_eq!(delivery.paste_count(), 0);
    assert!(!sink.all().iter().any(|s| matches!(
        s,
        UiSnapshot::CapsulePending { .. } | UiSnapshot::ExpandedDraftBar { .. }
    )));
}

#[test]
fn dispatched_quick_paste_retains_recent_draft_and_blocks_duplicate_paste() {
    let sink = CollectingUiSink::new();
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let asr = FakeAsrEngine::returning("安全快投文本");
    let delivery = FakeDeliveryBackend::new();

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: true,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio),
        asr: Arc::new(asr),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 1_000),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);

    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsuleDispatched { .. })
    });
    assert_eq!(delivery.paste_count(), 1);

    // Show recovers recent_draft with delivery_attempts >= 1.
    assert_eq!(rt.handle_ipc(IpcRequest::Show).exit_code, EXIT_OK);
    let expanded = sink.wait_for(Duration::from_secs(1), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { delivery_attempts, .. } if *delivery_attempts >= 1)
    });
    assert!(matches!(
        expanded,
        UiSnapshot::ExpandedDraftBar {
            delivery_attempts: 1,
            ..
        }
    ));

    // Requesting paste again MUST be blocked without emitting a second Ctrl+V.
    let blocked = rt.handle_ipc(IpcRequest::Paste);
    assert_eq!(blocked.exit_code, EXIT_BLOCKED);
    assert_eq!(delivery.paste_count(), 1);
}

#[test]
fn lock_screen_while_editing_clears_draft_and_hides_ui() {
    let sink = CollectingUiSink::new();
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let asr = FakeAsrEngine::returning("隐私草稿");
    let delivery = FakeDeliveryBackend::new();

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config::default(),
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio),
        asr: Arc::new(asr),
        polish: None,
        delivery: Arc::new(delivery),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 2_000),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    rt.handle_ui_command(UiCommand::SetEditing(true));

    // Lock screen / sensitive signal clears immediately despite editing = true.
    rt.handle_ui_command(UiCommand::SensitiveOrLock);
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::Idle
    );
    assert!(matches!(sink.all().last(), Some(UiSnapshot::Hidden)));
    assert_eq!(rt.handle_ipc(IpcRequest::Show).exit_code, EXIT_BLOCKED);
}

#[test]
fn dispatched_capsule_auto_hides_after_4s_while_recent_draft_stays_accessible() {
    let sink = CollectingUiSink::new();
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let asr = FakeAsrEngine::returning("自动收起胶囊测试");
    let delivery = FakeDeliveryBackend::new();
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: true,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio),
        asr: Arc::new(asr),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsuleDispatched { .. })
    });
    assert_eq!(delivery.paste_count(), 1);

    // Still visible at +3s.
    clock.store(4_000, Ordering::Release);
    rt.tick();
    assert!(matches!(
        sink.all().last(),
        Some(UiSnapshot::CapsuleDispatched { .. })
    ));

    // Auto-hidden at +4s while `recent_draft` remains accessible via `Show` for 60s.
    clock.store(5_000, Ordering::Release);
    rt.tick();
    assert!(matches!(sink.all().last(), Some(UiSnapshot::Hidden)));

    assert_eq!(rt.handle_ipc(IpcRequest::Show).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(1), |s| {
        matches!(
            s,
            UiSnapshot::ExpandedDraftBar {
                delivery_attempts: 1,
                ..
            }
        )
    });
}

#[test]
fn request_delayed_paste_hides_first_then_rechecks_and_dispatches_once() {
    // 1. Safe target after delayed focus return -> dispatches once.
    let sink = CollectingUiSink::new();
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let asr = FakeAsrEngine::returning("staging 15 秒，prod 50 秒");
    let polish = FakePolishProvider::returning("staging 50 秒，prod 15 秒");
    let delivery = FakeDeliveryBackend::new();

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: true,
            auto_expand_draft: false,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio),
        asr: Arc::new(asr),
        polish: Some(Arc::new(polish)),
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 1_000),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::CapsulePending {
                risk_flagged: true,
                ..
            }
        )
    });
    assert_eq!(rt.handle_ipc(IpcRequest::Show).exit_code, EXIT_OK);
    assert_eq!(delivery.paste_count(), 0);

    rt.handle_ui_command(UiCommand::RequestDelayedPaste);
    // Draft bar must hide immediately before waiting for compositor focus return.
    assert!(matches!(sink.all().last(), Some(UiSnapshot::Hidden)));

    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsuleDispatched { .. })
    });
    assert_eq!(delivery.paste_count(), 1);

    // 2. If focus moved to a terminal during delay, NEVER paste and keep draft pending.
    let sink2 = CollectingUiSink::new();
    let delivery2 = FakeDeliveryBackend::new();
    let rt2 = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: true,
            auto_expand_draft: false,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("不要自动粘贴到终端")),
        polish: None,
        delivery: Arc::new(delivery2.clone()),
        ui_sink: sink2.clone(),
        clock: Arc::new(|| 1_000),
    });
    // Start in terminal so initial auto-delivery lands in PendingDraft.
    delivery2.set_active_window_json(Some(r#"{"address":"0x999","class":"kitty"}"#.to_owned()));
    assert_eq!(rt2.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt2.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink2.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsulePending { .. })
    });
    assert_eq!(rt2.handle_ipc(IpcRequest::Show).exit_code, EXIT_OK);

    rt2.handle_ui_command(UiCommand::RequestDelayedPaste);
    sink2.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsulePending { .. })
    });
    assert_eq!(delivery2.paste_count(), 0);
    assert_eq!(
        rt2.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::PendingDraft
    );
}

#[test]
fn auto_expand_draft_opens_draft_bar_directly_with_pending_hint() {
    let sink = CollectingUiSink::new();
    let delivery = FakeDeliveryBackend::new();
    delivery.set_mime_types(Ok("image/png\n".to_owned()));

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: true,
            auto_expand_draft: true,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("图片剪贴板时的草稿")),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 1_000),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);

    let expanded = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    assert_eq!(delivery.paste_count(), 0);
    match expanded {
        UiSnapshot::ExpandedDraftBar { pending_hint, .. } => {
            assert_eq!(pending_hint.as_deref(), Some("剪贴板含图片、文件或富文本"));
        }
        _ => unreachable!(),
    }

    // Explicit click on `粘贴 ↵` may overwrite the stale image clipboard for a regular target.
    rt.handle_ui_command(UiCommand::RequestDelayedPaste);
    assert!(matches!(sink.all().last(), Some(UiSnapshot::Hidden)));
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsuleDispatched { .. })
    });
    assert_eq!(delivery.paste_count(), 1);
    assert_eq!(
        delivery.clipboard_text().as_deref(),
        Some("图片剪贴板时的草稿")
    );
}

#[test]
fn toggle_expands_collapsed_pending_draft_without_overwriting() {
    let sink = CollectingUiSink::new();
    let delivery = FakeDeliveryBackend::new();

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: false,
            auto_expand_draft: false,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("保留这条待取草稿")),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 1_000),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsulePending { .. })
    });

    // Pressing the main Toggle key while a collapsed pending draft exists must expand
    // the draft bar directly without overwriting the draft, while still returning BLOCKED.
    let resp = rt.handle_ipc(IpcRequest::Toggle);
    assert_eq!(resp.exit_code, EXIT_BLOCKED);

    let expanded = sink.wait_for(Duration::from_secs(1), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    match expanded {
        UiSnapshot::ExpandedDraftBar {
            text,
            original_text,
            ..
        } => {
            assert_eq!(text, "保留这条待取草稿");
            assert_eq!(original_text, "保留这条待取草稿");
        }
        _ => unreachable!(),
    }
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::PendingDraft
    );
    assert_eq!(delivery.paste_count(), 0);
}

#[test]
fn learn_alias_persists_to_toml_and_applies_on_next_dictation_without_restart() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("miaotype-app-learn-{}-{nanos}", std::process::id()));
    let cfg_path = dir.join("config.toml");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        &cfg_path,
        "quick_paste_enabled = false\nauto_expand_draft = true\n",
    )
    .unwrap();

    let cfg = Config::from_toml_file(&cfg_path).unwrap();
    let sink = CollectingUiSink::new();
    let delivery = FakeDeliveryBackend::new();

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: Some(cfg_path.clone()),
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("就比如说 Typelise 很好")),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 1_000),
    });

    // 1. First dictation lands directly in expanded draft bar with no suggested alias yet.
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let initial = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { text, suggested_alias: None, .. } if text == "就比如说 Typelise 很好")
    });
    assert!(matches!(
        initial,
        UiSnapshot::ExpandedDraftBar {
            suggested_alias: None,
            ..
        }
    ));

    // 2. User edits `Typelise` -> `Typeless`; runtime suggests full ASCII alias pair.
    rt.handle_ui_command(UiCommand::UpdateText("就比如说 Typeless 很好".to_owned()));
    let suggested = sink.wait_for(Duration::from_secs(1), |s| {
        matches!(
            s,
            UiSnapshot::ExpandedDraftBar {
                suggested_alias: Some(_),
                ..
            }
        )
    });
    // Privacy invariant: Debug output must not leak alias text.
    let dbg = format!("{suggested:?}");
    assert!(dbg.contains("has_suggested_alias: true"));
    assert!(!dbg.contains("Typelise"));
    assert!(!dbg.contains("Typeless"));
    match suggested {
        UiSnapshot::ExpandedDraftBar {
            suggested_alias, ..
        } => {
            assert_eq!(
                suggested_alias,
                Some(("Typelise".to_owned(), "Typeless".to_owned()))
            );
        }
        _ => unreachable!(),
    }

    // 3. One-click LearnAlias persists to TOML, updates memory, and hides the chip without closing the bar.
    rt.handle_ui_command(UiCommand::LearnAlias {
        from: "Typelise".to_owned(),
        to: "Typeless".to_owned(),
    });
    let after_learn = sink.wait_for(Duration::from_secs(1), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { text, suggested_alias: None, .. } if text == "就比如说 Typeless 很好")
    });
    assert!(matches!(
        after_learn,
        UiSnapshot::ExpandedDraftBar {
            suggested_alias: None,
            ..
        }
    ));

    let reloaded = Config::from_toml_file(&cfg_path).unwrap();
    assert_eq!(
        reloaded
            .glossary
            .aliases
            .get("Typelise")
            .map(String::as_str),
        Some("Typeless")
    );
    assert!(reloaded.glossary.terms.contains(&"Typeless".to_owned()));

    // Discard draft and dictate again WITHOUT restarting daemon: alias applies immediately!
    assert_eq!(rt.handle_ipc(IpcRequest::Discard).exit_code, EXIT_OK);
    let sink_len_before = sink.all().len();
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let mut found_replaced = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if sink.all()[sink_len_before..].iter().any(|s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "就比如说 Typeless 很好")
        }) {
            found_replaced = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        found_replaced,
        "next dictation must apply learned alias immediately without restart"
    );

    // 4. ReloadGlossary IPC picks up external config edits without restart.
    miaotype_core::upsert_glossary_in_toml_file(
        &cfg_path,
        Some(("Typelise", "TypelessAI")),
        Some("TypelessAI"),
    )
    .unwrap();
    let reload_resp = rt.handle_ipc(IpcRequest::ReloadGlossary);
    assert_eq!(reload_resp.exit_code, EXIT_OK);
    assert!(reload_resp.ok);

    assert_eq!(rt.handle_ipc(IpcRequest::Discard).exit_code, EXIT_OK);
    let sink_len_before_2 = sink.all().len();
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let mut found_reloaded = false;
    let deadline2 = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline2 {
        if sink.all()[sink_len_before_2..].iter().any(|s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "就比如说 TypelessAI 很好")
        }) {
            found_reloaded = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        found_reloaded,
        "ReloadGlossary IPC must apply externally updated alias immediately"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn records_privacy_safe_stats_and_hot_reloads_full_config_and_polish_toggle() {
    use miaotype_core::{Conciseness, PolishConfig, StyleConfig, Tone};

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "miaotype-app-reload-{}-{nanos}",
        std::process::id()
    ));
    let cfg_path = dir.join("config.toml");
    let stats_path = dir.join("stats.json");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        &cfg_path,
        "quick_paste_enabled = false\nauto_expand_draft = true\n",
    )
    .unwrap();

    let cfg = Config::from_toml_file(&cfg_path).unwrap();
    let sink = CollectingUiSink::new();
    let delivery = FakeDeliveryBackend::new();

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: Some(cfg_path.clone()),
        stats_path: Some(stats_path.clone()),
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("不要把这段原文写进统计")),
        // Provide a stub polish provider initially to prove disabling `polish.enabled` clears it.
        polish: Some(Arc::new(FakePolishProvider::returning("STUB_POLISHED"))),
        delivery: Arc::new(delivery),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 1_000),
    });

    // 1. First dictation uses initial polish stub and records privacy-safe stats.
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(
        Duration::from_secs(2),
        |s| matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "STUB_POLISHED"),
    );
    let stats = rt.current_stats();
    assert_eq!(stats.total_sessions(), 1);
    assert_eq!(stats.total_chars(), "STUB_POLISHED".chars().count() as u64);
    assert!(stats.total_audio_ms() > 0);
    // Stats are written asynchronously after emitting the UI snapshot so delivery is never blocked.
    let stats_deadline = std::time::Instant::now() + Duration::from_secs(1);
    while !stats_path.exists() && std::time::Instant::now() < stats_deadline {
        thread::sleep(Duration::from_millis(5));
    }
    // Ensure persisted stats.json exists and contains no transcript.
    let raw_stats = std::fs::read_to_string(&stats_path).unwrap();
    assert!(!raw_stats.contains("不要把这段原文写进统计"));
    assert!(!raw_stats.contains("STUB_POLISHED"));

    // 2. save_and_apply_config updates style and disables polish (clears active provider).
    let mut updated = rt.current_config();
    updated.style = StyleConfig {
        conciseness: Conciseness::Concise,
        tone: Tone::Formal,
        semantic_formatting: false,
        ..StyleConfig::default()
    };
    updated.polish = Some(PolishConfig {
        enabled: false,
        endpoint: "http://127.0.0.1:18080/v1".to_owned(),
        model: "qwen3-test".to_owned(),
        api_key_env: None,
        api_key: None,
        timeout_ms: 5000,
        allow_remote: false,
    });
    rt.save_and_apply_config(updated.clone()).unwrap();
    assert_eq!(rt.current_config().style, updated.style);
    assert!(!rt.current_config().polish.unwrap().enabled);

    // Next dictation must bypass polish (returns Layer 1 text directly) and keep endpoint saved.
    assert_eq!(rt.handle_ipc(IpcRequest::Discard).exit_code, EXIT_OK);
    let len_before = sink.all().len();
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let mut saw_layer1 = false;
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if sink.all()[len_before..].iter().any(|s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "不要把这段原文写进统计")
        }) {
            saw_layer1 = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(saw_layer1, "disabling polish must fall back to Layer 1");
    assert_eq!(rt.current_stats().total_sessions(), 2);

    // 3. ReloadConfig IPC picks up external config edits.
    let mut ext = Config::from_toml_file(&cfg_path).unwrap();
    ext.style.tone = Tone::Casual;
    miaotype_core::save_config_to_toml_file(&cfg_path, &ext).unwrap();
    let reload = rt.handle_ipc(IpcRequest::ReloadConfig);
    assert_eq!(reload.exit_code, EXIT_OK);
    assert_eq!(rt.current_config().style.tone, Tone::Casual);

    // 4. OpenSettings IPC responds cleanly and raises the lock-free open flag once.
    assert!(!rt.take_open_settings_request());
    let open = rt.handle_ipc(IpcRequest::OpenSettings);
    assert_eq!(open.exit_code, EXIT_OK);
    assert!(rt.take_open_settings_request());
    assert!(!rt.take_open_settings_request());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn selection_voice_command_expands_result_without_overwriting_selection() {
    let sink = CollectingUiSink::new();
    let delivery = FakeDeliveryBackend::new();
    delivery.set_primary_selection(Some("Hello world"));

    let seen_user_prompt = Arc::new(Mutex::new(String::new()));
    let cap = Arc::clone(&seen_user_prompt);
    let polish = FakePolishProvider::from_fn(move |req| {
        *cap.lock().unwrap() = req.text.clone();
        Ok(miaotype_core::PolishResponse {
            text: "<think>translate</think>你好，世界".to_owned(),
        })
    });

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config::default(), // selection_command_enabled = true by default
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("翻译成中文")),
        polish: Some(Arc::new(polish)),
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 1_000),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::CommandToggle).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::CapsuleRecording {
                mode_label: Some(label),
                ..
            } if label == "划词指令"
        )
    });

    // Second CommandToggle stops recording and executes selection command.
    assert_eq!(rt.handle_ipc(IpcRequest::CommandToggle).exit_code, EXIT_OK);
    let bar = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });

    assert_eq!(delivery.paste_count(), 0);
    let user_prompt = seen_user_prompt.lock().unwrap().clone();
    assert!(user_prompt.contains("Hello world"));
    assert!(user_prompt.contains("翻译成中文"));
    match bar {
        UiSnapshot::ExpandedDraftBar {
            text,
            original_text,
            pending_hint,
            delivery_attempts,
            ..
        } => {
            assert_eq!(text, "你好，世界");
            assert_eq!(original_text, "Hello world");
            assert_eq!(pending_hint.as_deref(), Some("划词结果 · Enter 替换"));
            assert_eq!(delivery_attempts, 0);
        }
        _ => unreachable!(),
    }
}

#[test]
fn offline_quick_ask_answers_without_selection_and_uses_copy_primary_action() {
    let sink = CollectingUiSink::new();
    let delivery = FakeDeliveryBackend::new();
    delivery.set_primary_selection(None);

    let mut cfg = Config::default();
    cfg.features.offline_quick_ask_enabled = true;

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("git revert 怎么用")),
        polish: Some(Arc::new(FakePolishProvider::returning(
            "使用 git revert <commit> 生成反向提交。",
        ))),
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 1_000),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::CommandToggle).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::CapsuleRecording {
                mode_label: Some(label),
                ..
            } if label == "本地快问"
        )
    });

    assert_eq!(rt.handle_ipc(IpcRequest::CommandToggle).exit_code, EXIT_OK);
    let bar = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    match bar {
        UiSnapshot::ExpandedDraftBar {
            text,
            original_text,
            pending_hint,
            delivery_attempts,
            capabilities,
            ..
        } => {
            assert_eq!(text, "使用 git revert <commit> 生成反向提交。");
            assert_eq!(original_text, "git revert 怎么用");
            assert_eq!(pending_hint.as_deref(), Some("本地快问 · ^C 复制"));
            // Explicit permission disables paste cleanly without faking delivery_attempts.
            assert_eq!(delivery_attempts, 0);
            assert!(!capabilities.can_paste);
            assert!(
                capabilities
                    .paste_blocked_reason
                    .as_deref()
                    .is_some_and(|r| r.contains("Ctrl+C"))
            );
        }
        _ => unreachable!(),
    }

    // RequestDelayedPaste is blocked without emitting Ctrl+V or hiding the draft; CopyFull copies cleanly.
    rt.handle_ui_command(UiCommand::RequestDelayedPaste);
    assert_eq!(delivery.paste_count(), 0);
    rt.handle_ui_command(UiCommand::CopyFull);
    assert_eq!(delivery.paste_count(), 0);
    assert_eq!(
        delivery.clipboard_text().as_deref(),
        Some("使用 git revert <commit> 生成反向提交。")
    );
}

#[test]
fn post_paste_10s_copy_watch_suggests_alias_and_stops_after_expiry() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "miaotype-app-postpaste-{}-{nanos}",
        std::process::id()
    ));
    let cfg_path = dir.join("config.toml");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&cfg_path, "quick_paste_enabled = true\n").unwrap();

    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let sink = CollectingUiSink::new();
    let delivery = FakeDeliveryBackend::new();
    delivery.set_clipboard_text(Some("unrelated-baseline".to_owned()));

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config::from_toml_file(&cfg_path).unwrap(),
        config_path: Some(cfg_path.clone()),
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("用昆山吧")),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: clock_fn,
    });

    // 1. Quick-paste dispatches `用昆山吧` and arms 10s post-paste watch.
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsuleDispatched { .. })
    });
    assert_eq!(delivery.paste_count(), 1);

    // 2. Within 3s, user copies corrected text `用Qwen3吧` -> every 3rd tick probes clipboard.
    clock.store(4_000, Ordering::Release);
    delivery.set_clipboard_text(Some("用Qwen3吧".to_owned()));
    rt.tick();
    rt.tick();
    rt.tick();

    let sugg = sink.wait_for(Duration::from_secs(1), |s| {
        matches!(s, UiSnapshot::CapsuleLearnSuggestion { .. })
    });
    // Privacy invariant: Debug must never print alias words.
    let dbg = format!("{sugg:?}");
    assert!(!dbg.contains("昆山"));
    assert!(!dbg.contains("Qwen3"));
    match sugg {
        UiSnapshot::CapsuleLearnSuggestion { from, to } => {
            assert_eq!(from, "昆山");
            assert_eq!(to, "Qwen3");
        }
        _ => unreachable!(),
    }

    // 3. Clicking `+ 记词` persists alias and applies immediately.
    rt.handle_ui_command(UiCommand::LearnAlias {
        from: "昆山".to_owned(),
        to: "Qwen3".to_owned(),
    });
    let saved = Config::from_toml_file(&cfg_path).unwrap();
    assert_eq!(
        saved.glossary.aliases.get("昆山").map(String::as_str),
        Some("Qwen3")
    );
    assert!(matches!(
        sink.all().last(),
        Some(UiSnapshot::CapsuleNotice { text }) if text == "已记住词表修正"
    ));

    // 4. After 10s expiry, watcher MUST stop probing even when clipboard changes.
    let len_before = sink.all().len();
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while std::time::Instant::now() < deadline {
        if sink.all()[len_before..]
            .iter()
            .any(|s| matches!(s, UiSnapshot::CapsuleDispatched { .. }))
        {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    clock.store(60_000, Ordering::Release);
    delivery.set_clipboard_text(Some("用DeepSeek吧".to_owned()));
    let after_paste_len = sink.all().len();
    for _ in 0..6 {
        rt.tick();
    }
    assert!(
        !sink.all()[after_paste_len..]
            .iter()
            .any(|s| matches!(s, UiSnapshot::CapsuleLearnSuggestion { .. }))
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn status_after_60s_recording_limit_stops_capture_and_runs_asr_once() {
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let asr_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_ref = Arc::clone(&asr_calls);
    let asr = FakeAsrEngine::from_fn(move |_| {
        calls_ref.fetch_add(1, Ordering::AcqRel);
        Ok("到达六十秒上限".to_owned())
    });
    let delivery = FakeDeliveryBackend::new();
    let sink = CollectingUiSink::new();

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            recording_max_secs: 60,
            quick_paste_enabled: true,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio.clone()),
        asr: Arc::new(asr),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(audio.active_streams(), 1);

    // Advance past 60s recording limit and call Status WITHOUT calling tick() manually.
    clock.store(65_000, Ordering::Release);
    let status = rt.handle_ipc(IpcRequest::Status);
    assert_eq!(status.exit_code, EXIT_OK);
    assert_eq!(status.status.unwrap().phase, SessionPhase::Processing);

    sink.wait_for(
        Duration::from_secs(2),
        |s| matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "到达六十秒上限"),
    );
    assert_eq!(audio.active_streams(), 0);
    assert_eq!(asr_calls.load(Ordering::Acquire), 1);
    assert_eq!(delivery.paste_count(), 0);
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::PendingDraft
    );
}

#[test]
fn command_toggle_blocks_remote_polish_endpoint() {
    use miaotype_core::PolishConfig;

    let sink = CollectingUiSink::new();
    let delivery = FakeDeliveryBackend::new();
    delivery.set_primary_selection(Some("Some text"));
    let polish_called = Arc::new(AtomicBool::new(false));
    let called_ref = Arc::clone(&polish_called);
    let polish = FakePolishProvider::from_fn(move |req| {
        called_ref.store(true, Ordering::Release);
        Ok(miaotype_core::PolishResponse {
            text: req.text.clone(),
        })
    });

    let cfg = Config {
        polish: Some(PolishConfig {
            enabled: true,
            endpoint: "https://api.example.com/v1".to_owned(),
            model: "remote-model".to_owned(),
            api_key_env: None,
            api_key: None,
            timeout_ms: 5_000,
            allow_remote: true,
        }),
        ..Config::default()
    };

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("翻译成中文")),
        polish: Some(Arc::new(polish)),
        delivery: Arc::new(delivery),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 1_000),
    });

    let resp = rt.handle_ipc(IpcRequest::CommandToggle);
    assert_eq!(resp.exit_code, EXIT_BLOCKED);
    assert!(
        resp.message
            .as_deref()
            .is_some_and(|m| m.contains("仅支持本地回环模型"))
    );
    assert!(!polish_called.load(Ordering::Acquire));
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::Idle
    );
}

#[test]
fn preparing_timeout_releases_capture_without_hanging() {
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    // Empty chunks: never emits AudioEvent::FirstFrame, staying in Preparing.
    let audio = FakeAudioCapture::with_chunks(vec![]);
    let sink = CollectingUiSink::new();

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config::default(),
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio.clone()),
        asr: Arc::new(FakeAsrEngine::returning("unused")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: sink,
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(audio.active_streams(), 1);
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::Preparing
    );

    clock.store(7_000, Ordering::Release);
    rt.tick();
    assert_eq!(audio.active_streams(), 0);
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::Idle
    );
}

#[derive(Default)]
struct FakeMpris {
    playing: Mutex<Vec<miaotype_app::mpris::PausedPlayer>>,
    paused_calls: Mutex<Vec<Vec<miaotype_app::mpris::PausedPlayer>>>,
    resumed_calls: Mutex<Vec<Vec<miaotype_app::mpris::PausedPlayer>>>,
}

impl FakeMpris {
    fn with_playing(players: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            playing: Mutex::new(
                players
                    .iter()
                    .enumerate()
                    .map(|(i, s)| miaotype_app::mpris::PausedPlayer {
                        bus_name: (*s).to_owned(),
                        owner: format!(":1.{}", 100 + i),
                    })
                    .collect(),
            ),
            paused_calls: Mutex::new(Vec::new()),
            resumed_calls: Mutex::new(Vec::new()),
        })
    }
}

impl miaotype_app::mpris::MprisController for FakeMpris {
    fn pause_playing(&self) -> Vec<miaotype_app::mpris::PausedPlayer> {
        let list = self.playing.lock().unwrap().clone();
        self.paused_calls.lock().unwrap().push(list.clone());
        list
    }

    fn resume_paused(&self, players: &[miaotype_app::mpris::PausedPlayer]) {
        self.resumed_calls.lock().unwrap().push(players.to_vec());
    }
}

#[test]
fn locked_session_blocks_start_toggle_command_and_clears_active_state() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let sink = CollectingUiSink::new();
    let cfg = Config {
        polish: Some(miaotype_core::PolishConfig {
            enabled: true,
            endpoint: "http://127.0.0.1:18080/v1".to_owned(),
            model: "local".to_owned(),
            api_key_env: None,
            api_key: None,
            timeout_ms: 5000,
            allow_remote: false,
        }),
        ..Config::default()
    };

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio.clone()),
        asr: Arc::new(FakeAsrEngine::returning("hello")),
        polish: Some(Arc::new(FakePolishProvider::returning("hello"))),
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: clock_fn,
    });
    let locked = rt.lock_state_flag();

    // Start recording, then lock session -> stops capture and clears memory immediately.
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(audio.active_streams(), 1);
    locked.store(miaotype_app::lock_screen::LockScreenState::Locked);
    rt.handle_ui_command(UiCommand::SensitiveOrLock);
    assert_eq!(audio.active_streams(), 0);
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::Idle
    );

    // While locked OR unknown, Start / Toggle / CommandToggle are all blocked (fail-closed).
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_BLOCKED);
    assert_eq!(rt.handle_ipc(IpcRequest::Toggle).exit_code, EXIT_BLOCKED);
    assert_eq!(
        rt.handle_ipc(IpcRequest::CommandToggle).exit_code,
        EXIT_BLOCKED
    );
    locked.store(miaotype_app::lock_screen::LockScreenState::Unknown);
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_BLOCKED);
    assert_eq!(audio.active_streams(), 0);

    // Unlock restores normal recording.
    locked.store(miaotype_app::lock_screen::LockScreenState::Unlocked);
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(audio.active_streams(), 1);
    rt.handle_ui_command(UiCommand::Cancel);
    assert_eq!(audio.active_streams(), 0);
}

#[test]
fn mpris_pauses_on_record_and_resumes_on_stop_or_cancel_when_enabled() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let mpris = FakeMpris::with_playing(&["org.mpris.MediaPlayer2.spotify"]);
    let sink = CollectingUiSink::new();

    // Disabled by default -> never touches MPRIS.
    let rt_off = DaemonRuntime::new(RuntimeDeps {
        config: Config::default(),
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio.clone()),
        asr: Arc::new(FakeAsrEngine::returning("hi")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: Arc::clone(&clock_fn),
    })
    .with_mpris(Arc::clone(&mpris) as Arc<dyn miaotype_app::mpris::MprisController>);
    assert_eq!(rt_off.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    rt_off.handle_ui_command(UiCommand::Cancel);
    assert!(mpris.paused_calls.lock().unwrap().is_empty());
    assert!(mpris.resumed_calls.lock().unwrap().is_empty());

    // Enabled -> pauses on start, resumes exact players on stop AND on cancel.
    let mut cfg = Config::default();
    cfg.features.mpris_pause_enabled = true;
    let rt_on = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio),
        asr: Arc::new(FakeAsrEngine::returning("hi")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: clock_fn,
    })
    .with_mpris(Arc::clone(&mpris) as Arc<dyn miaotype_app::mpris::MprisController>);

    assert_eq!(rt_on.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(mpris.paused_calls.lock().unwrap().len(), 1);
    assert_eq!(rt_on.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    // Resume runs asynchronously after capture stops; wait briefly for background thread.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while mpris.resumed_calls.lock().unwrap().is_empty() && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        mpris.resumed_calls.lock().unwrap().as_slice(),
        &[vec![miaotype_app::mpris::PausedPlayer {
            bus_name: "org.mpris.MediaPlayer2.spotify".to_owned(),
            owner: ":1.100".to_owned(),
        }]]
    );
    rt_on.handle_ui_command(UiCommand::Discard);

    // Cancel path also resumes asynchronously.
    assert_eq!(rt_on.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(mpris.paused_calls.lock().unwrap().len(), 2);
    rt_on.handle_ui_command(UiCommand::Cancel);
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while mpris.resumed_calls.lock().unwrap().len() < 2 && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(mpris.resumed_calls.lock().unwrap().len(), 2);

    // Screen lock MUST NOT resume playback.
    assert_eq!(rt_on.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(mpris.paused_calls.lock().unwrap().len(), 3);
    rt_on.handle_ui_command(UiCommand::SensitiveOrLock);
    thread::sleep(Duration::from_millis(60));
    assert_eq!(mpris.resumed_calls.lock().unwrap().len(), 2);
}

#[test]
fn missing_configured_audio_device_falls_back_or_rejects_cleanly() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let audio = FakeAudioCapture::with_devices(
        speech_pcm(),
        vec![miaotype_audio::AudioInputDevice {
            id: "alsa_input.builtin".to_owned(),
            description: "Built-in Mic".to_owned(),
            is_default: true,
        }],
    );
    let sink_fb = CollectingUiSink::new();
    let cfg_fb = Config {
        audio_input_device: Some("alsa_input.unplugged".to_owned()),
        audio_fallback_to_default: true,
        ..Config::default()
    };
    let rt_fb = DaemonRuntime::new(RuntimeDeps {
        config: cfg_fb,
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio.clone()),
        asr: Arc::new(FakeAsrEngine::returning("ok")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: Arc::clone(&sink_fb) as Arc<dyn UiSink>,
        clock: Arc::clone(&clock_fn),
    });
    assert_eq!(rt_fb.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(audio.active_streams(), 1);
    rt_fb.handle_ui_command(UiCommand::Cancel);
    assert_eq!(audio.active_streams(), 0);

    let sink_strict = CollectingUiSink::new();
    let cfg_strict = Config {
        audio_input_device: Some("alsa_input.unplugged".to_owned()),
        audio_fallback_to_default: false,
        ..Config::default()
    };
    let rt_strict = DaemonRuntime::new(RuntimeDeps {
        config: cfg_strict,
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio.clone()),
        asr: Arc::new(FakeAsrEngine::returning("ok")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: sink_strict,
        clock: clock_fn,
    });
    let resp = rt_strict.handle_ipc(IpcRequest::Start);
    assert_eq!(resp.exit_code, EXIT_BLOCKED);
    assert_eq!(audio.active_streams(), 0);
    assert_eq!(
        rt_strict
            .handle_ipc(IpcRequest::Status)
            .status
            .unwrap()
            .phase,
        SessionPhase::Idle
    );
}

struct SequentialPolish {
    responses: Mutex<std::collections::VecDeque<String>>,
}

impl SequentialPolish {
    fn new(items: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(items.iter().map(|s| (*s).to_owned()).collect()),
        })
    }
}

impl miaotype_core::PolishProvider for SequentialPolish {
    fn polish(
        &self,
        _request: &miaotype_core::PolishRequest,
    ) -> Result<miaotype_core::PolishResponse, miaotype_core::PolishDegradeReason> {
        let text = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| "fallback".to_owned());
        Ok(miaotype_core::PolishResponse { text })
    }
}

#[test]
fn draft_voice_edit_revises_text_while_preserving_original_transcript() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let sink = CollectingUiSink::new();
    let cfg = Config {
        polish: Some(miaotype_core::PolishConfig {
            enabled: true,
            endpoint: "http://127.0.0.1:18080/v1".to_owned(),
            model: "local".to_owned(),
            api_key_env: None,
            api_key: None,
            timeout_ms: 5000,
            allow_remote: false,
        }),
        ..Config::default()
    };

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio),
        asr: Arc::new(FakeAsrEngine::returning("最初口述把超时改五十秒")),
        polish: Some(SequentialPolish::new(&[
            "把超时改成 50 秒。",
            "麻烦把超时调整为 50 秒，谢谢。",
        ])),
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: clock_fn,
    });

    // 1. Produce initial pending draft.
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(
        Duration::from_secs(2),
        |s| matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "把超时改成 50 秒。"),
    );

    // 2. Trigger follow-up voice edit and stop.
    rt.handle_ui_command(UiCommand::ToggleDraftVoiceEdit);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::CapsuleRecording {
                mode_label: Some(lbl),
                ..
            } if lbl == "追说修改"
        )
    });
    rt.handle_ui_command(UiCommand::ToggleDraftVoiceEdit);

    // 3. Verify revised text appears while original_text stays intact.
    let updated = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::ExpandedDraftBar { text, original_text, .. }
            if text == "麻烦把超时调整为 50 秒，谢谢。"
                && original_text == "最初口述把超时改五十秒"
        )
    });
    assert!(matches!(updated, UiSnapshot::ExpandedDraftBar { .. }));
}

#[test]
fn draft_voice_edit_rejects_remote_polish_without_altering_draft() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let sink = CollectingUiSink::new();
    let cfg = Config {
        polish: Some(miaotype_core::PolishConfig {
            enabled: true,
            endpoint: "https://api.example.com/v1".to_owned(),
            model: "remote".to_owned(),
            api_key_env: None,
            api_key: None,
            timeout_ms: 5000,
            allow_remote: true,
        }),
        ..Config::default()
    };
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio.clone()),
        asr: Arc::new(FakeAsrEngine::returning("保留原草稿")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });

    rt.handle_ui_command(UiCommand::ToggleDraftVoiceEdit);
    assert_eq!(audio.active_streams(), 0);
    let kept = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::ExpandedDraftBar { text, pending_hint: Some(h), .. }
            if text == "保留原草稿" && h.contains("追说修改仅支持本地整理模型")
        )
    });
    assert!(matches!(kept, UiSnapshot::ExpandedDraftBar { .. }));
}

#[test]
fn cancelling_draft_voice_edit_restores_original_draft_losslessly() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let sink = CollectingUiSink::new();
    let cfg = Config {
        polish: Some(miaotype_core::PolishConfig {
            enabled: true,
            endpoint: "http://127.0.0.1:18080/v1".to_owned(),
            model: "local".to_owned(),
            api_key_env: None,
            api_key: None,
            timeout_ms: 5000,
            allow_remote: false,
        }),
        ..Config::default()
    };
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio.clone()),
        asr: Arc::new(FakeAsrEngine::returning("原始草稿不要丢")),
        polish: Some(Arc::new(FakePolishProvider::returning("原始草稿不要丢"))),
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });

    rt.handle_ui_command(UiCommand::ToggleDraftVoiceEdit);
    assert_eq!(audio.active_streams(), 1);
    rt.handle_ui_command(UiCommand::Cancel);
    assert_eq!(audio.active_streams(), 0);

    let restored = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::ExpandedDraftBar { text, original_text, .. }
            if text == "原始草稿不要丢" && original_text == "原始草稿不要丢"
        )
    });
    assert!(matches!(restored, UiSnapshot::ExpandedDraftBar { .. }));
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::PendingDraft
    );
}

struct BlockingOnSecondPolish {
    calls: Mutex<usize>,
    entered: Arc<(Mutex<bool>, Condvar)>,
    release: Arc<(Mutex<bool>, Condvar)>,
    reply_on_second: Result<String, miaotype_core::PolishDegradeReason>,
}

impl miaotype_core::PolishProvider for BlockingOnSecondPolish {
    fn polish(
        &self,
        _request: &miaotype_core::PolishRequest,
    ) -> Result<miaotype_core::PolishResponse, miaotype_core::PolishDegradeReason> {
        let idx = {
            let mut g = self.calls.lock().unwrap();
            *g += 1;
            *g
        };
        if idx == 1 {
            return Ok(miaotype_core::PolishResponse {
                text: "初版草稿".to_owned(),
            });
        }
        {
            let (m, cv) = &*self.entered;
            *m.lock().unwrap() = true;
            cv.notify_all();
        }
        {
            let (m, cv) = &*self.release;
            let mut done = m.lock().unwrap();
            while !*done {
                done = cv.wait(done).unwrap();
            }
        }
        self.reply_on_second
            .clone()
            .map(|text| miaotype_core::PolishResponse { text })
    }
}

#[test]
fn cancel_during_blocked_llm_draft_edit_restores_original_draft_and_ignores_late_result() {
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let polish = Arc::new(BlockingOnSecondPolish {
        calls: Mutex::new(0),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        reply_on_second: Ok("迟到修订结果绝不应覆盖".to_owned()),
    });
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let sink = CollectingUiSink::new();
    let cfg = Config {
        polish: Some(miaotype_core::PolishConfig {
            enabled: true,
            endpoint: "http://127.0.0.1:18080/v1".to_owned(),
            model: "local".to_owned(),
            api_key_env: None,
            api_key: None,
            timeout_ms: 5000,
            allow_remote: false,
        }),
        ..Config::default()
    };
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("原始口述")),
        polish: Some(polish),
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(
        Duration::from_secs(2),
        |s| matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "初版草稿"),
    );

    rt.handle_ui_command(UiCommand::ToggleDraftVoiceEdit);
    rt.handle_ui_command(UiCommand::ToggleDraftVoiceEdit);

    // Wait until worker is blocked inside LLM call.
    {
        let (m, cv) = &*entered;
        let mut guard = m.lock().unwrap();
        while !*guard {
            guard = cv.wait_timeout(guard, Duration::from_secs(2)).unwrap().0;
        }
    }

    // Cancel while LLM is still blocked -> MUST restore original draft immediately.
    rt.handle_ui_command(UiCommand::Cancel);
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::PendingDraft
    );

    // Unblock late LLM completion -> MUST NOT overwrite the restored draft.
    {
        let (m, cv) = &*release;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    thread::sleep(Duration::from_millis(80));
    let events = sink.all();
    assert!(!events.iter().any(|s| matches!(
        s,
        UiSnapshot::ExpandedDraftBar { text, .. } if text.contains("迟到修订结果")
    )));
    assert!(matches!(
        events.last(),
        Some(UiSnapshot::ExpandedDraftBar { text, .. }) if text == "初版草稿"
    ));
}

#[test]
fn lock_during_blocked_llm_draft_edit_never_resurrects_draft_on_late_failure_or_completion() {
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let polish = Arc::new(BlockingOnSecondPolish {
        calls: Mutex::new(0),
        entered: Arc::clone(&entered),
        release: Arc::clone(&release),
        reply_on_second: Err(miaotype_core::PolishDegradeReason::Timeout),
    });
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let sink = CollectingUiSink::new();
    let cfg = Config {
        polish: Some(miaotype_core::PolishConfig {
            enabled: true,
            endpoint: "http://127.0.0.1:18080/v1".to_owned(),
            model: "local".to_owned(),
            api_key_env: None,
            api_key: None,
            timeout_ms: 5000,
            allow_remote: false,
        }),
        ..Config::default()
    };
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("敏感草稿原文")),
        polish: Some(polish),
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });

    rt.handle_ui_command(UiCommand::ToggleDraftVoiceEdit);
    rt.handle_ui_command(UiCommand::ToggleDraftVoiceEdit);
    {
        let (m, cv) = &*entered;
        let mut guard = m.lock().unwrap();
        while !*guard {
            guard = cv.wait_timeout(guard, Duration::from_secs(2)).unwrap().0;
        }
    }

    // Lock screen clears memory and discards the rollback copy completely.
    rt.set_session_locked(true);
    rt.handle_ui_command(UiCommand::SensitiveOrLock);
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::Idle
    );

    // Late LLM failure MUST NOT resurrect the cleared draft.
    {
        let (m, cv) = &*release;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    thread::sleep(Duration::from_millis(80));
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::Idle
    );
    assert!(matches!(sink.all().last(), Some(UiSnapshot::Hidden)));
}

#[test]
fn auto_paste_blocks_on_multi_mime_clipboard_copy_during_processing_and_embedded_terminal() {
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };

    // Case 1: Multi-MIME (text/plain + text/html) clipboard is protected from auto-paste.
    let delivery = FakeDeliveryBackend::new();
    delivery.set_mime_types(Ok("text/plain;charset=utf-8\ntext/html\n".to_owned()));
    delivery.set_clipboard_text(Some("rich-html-content".to_owned()));
    let sink = CollectingUiSink::new();
    let cfg = Config {
        quick_paste_enabled: true,
        ..Default::default()
    };
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg.clone(),
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("把超时改成 50 秒")),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: Arc::clone(&clock_fn),
    });
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    assert_eq!(delivery.paste_count(), 0);
    assert_eq!(
        delivery.clipboard_text().as_deref(),
        Some("rich-html-content")
    );

    // Case 2: User copies newer plain text DURING processing -> must NOT overwrite.
    let delivery2 = FakeDeliveryBackend::new();
    delivery2.set_clipboard_text(Some("before-dictation".to_owned()));
    let sink2 = CollectingUiSink::new();
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    struct BlockingAsr {
        entered: Arc<(Mutex<bool>, Condvar)>,
        release: Arc<(Mutex<bool>, Condvar)>,
    }
    impl miaotype_asr::AsrEngine for BlockingAsr {
        fn transcribe(&self, _pcm_16k: &[f32]) -> Result<String, miaotype_asr::AsrError> {
            {
                let (m, cv) = &*self.entered;
                *m.lock().unwrap() = true;
                cv.notify_all();
            }
            {
                let (m, cv) = &*self.release;
                let mut g = m.lock().unwrap();
                while !*g {
                    g = cv.wait(g).unwrap();
                }
            }
            Ok("新的听写草稿".to_owned())
        }
    }
    let rt2 = DaemonRuntime::new(RuntimeDeps {
        config: cfg.clone(),
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(BlockingAsr {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        }),
        polish: None,
        delivery: Arc::new(delivery2.clone()),
        ui_sink: Arc::clone(&sink2) as Arc<dyn UiSink>,
        clock: Arc::clone(&clock_fn),
    });
    assert_eq!(rt2.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt2.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    {
        let (m, cv) = &*entered;
        let mut g = m.lock().unwrap();
        while !*g {
            g = cv.wait_timeout(g, Duration::from_secs(2)).unwrap().0;
        }
    }
    // User copies newer text mid-processing.
    delivery2.set_clipboard_text(Some("user-copied-during-asr".to_owned()));
    {
        let (m, cv) = &*release;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    sink2.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    assert_eq!(delivery2.paste_count(), 0);
    assert_eq!(
        delivery2.clipboard_text().as_deref(),
        Some("user-copied-during-asr")
    );

    // Case 3: Same-window switch to IDE embedded terminal blocks auto-paste & retains draft.
    let delivery3 = FakeDeliveryBackend::new();
    delivery3.set_active_window_json(Some(
        r#"{"address":"0x555","class":"code","title":"main.rs - Visual Studio Code"}"#.to_owned(),
    ));
    let sink3 = CollectingUiSink::new();
    let entered3 = Arc::new((Mutex::new(false), Condvar::new()));
    let release3 = Arc::new((Mutex::new(false), Condvar::new()));
    let rt3 = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(BlockingAsr {
            entered: Arc::clone(&entered3),
            release: Arc::clone(&release3),
        }),
        polish: None,
        delivery: Arc::new(delivery3.clone()),
        ui_sink: Arc::clone(&sink3) as Arc<dyn UiSink>,
        clock: clock_fn,
    });
    assert_eq!(rt3.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt3.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    {
        let (m, cv) = &*entered3;
        let mut g = m.lock().unwrap();
        while !*g {
            g = cv.wait_timeout(g, Duration::from_secs(2)).unwrap().0;
        }
    }
    delivery3.set_active_window_json(Some(
        r#"{"address":"0x555","class":"code","title":"miaotype — Terminal - zsh"}"#.to_owned(),
    ));
    {
        let (m, cv) = &*release3;
        *m.lock().unwrap() = true;
        cv.notify_all();
    }
    sink3.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    assert_eq!(delivery3.paste_count(), 0);
}

#[test]
fn quick_paste_disabled_does_not_hide_draft_on_explicit_paste_request() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let delivery = FakeDeliveryBackend::new();
    let sink = CollectingUiSink::new();
    let cfg = Config::default(); // quick_paste_enabled = false
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("保留在草稿里的文字")),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: clock_fn,
    });
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let expanded = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    match expanded {
        UiSnapshot::ExpandedDraftBar { capabilities, .. } => {
            assert!(!capabilities.can_paste);
            assert!(
                capabilities
                    .paste_blocked_reason
                    .as_deref()
                    .is_some_and(|r| r.contains("未开启快速粘贴"))
            );
        }
        other => panic!("unexpected snapshot: {other:?}"),
    }

    // RequestDelayedPaste MUST NOT emit Hidden or silently lose the draft.
    let before_count = sink.all().len();
    rt.handle_ui_command(UiCommand::RequestDelayedPaste);
    let after = sink.all();
    assert!(
        !after[before_count..]
            .iter()
            .any(|s| matches!(s, UiSnapshot::Hidden)),
        "RequestDelayedPaste must never hide draft when quick_paste_enabled=false"
    );
    assert!(matches!(
        after.last(),
        Some(UiSnapshot::ExpandedDraftBar {
            pending_hint: Some(h),
            ..
        }) if h.contains("未开启快速粘贴")
    ));
    assert_eq!(delivery.paste_count(), 0);
}

#[test]
fn unwired_asr_blocks_recording_until_model_hot_loaded_via_config_save() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let sink = CollectingUiSink::new();
    let loader: miaotype_app::runtime::AsrLoaderFn = Arc::new(|cfg, _hotwords| {
        if let Some(dir) = cfg.model_dir.clone() {
            (
                Arc::new(FakeAsrEngine::returning("热加载后的识别结果")),
                miaotype_app::runtime::AsrEngineStatus::Ready {
                    model_dir: Some(dir),
                },
            )
        } else {
            (
                Arc::new(FakeAsrEngine::failing(
                    miaotype_asr::AsrError::RuntimeUnavailable {
                        reason: "unconfigured".to_owned(),
                    },
                )),
                miaotype_app::runtime::AsrEngineStatus::Unconfigured,
            )
        }
    });

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config::default(),
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio.clone()),
        asr: Arc::new(FakeAsrEngine::failing(
            miaotype_asr::AsrError::RuntimeUnavailable {
                reason: "unconfigured".to_owned(),
            },
        )),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: clock_fn,
    })
    .with_asr_status(miaotype_app::runtime::AsrEngineStatus::Unconfigured)
    .with_asr_loader(loader);

    assert_eq!(rt.handle_ipc(IpcRequest::Ping).asr_ready, Some(false));
    // Before download/config: recording is blocked immediately without opening the mic.
    let blocked = rt.handle_ipc(IpcRequest::Start);
    assert_eq!(blocked.exit_code, EXIT_BLOCKED);
    assert_eq!(audio.active_streams(), 0);

    // Simulating first-time model download saving model_dir -> hot-loads real ASR engine.
    let mut next_cfg = rt.current_config();
    next_cfg.model_dir = Some(std::path::PathBuf::from("/tmp/fake-downloaded-asr"));
    rt.save_and_apply_config(next_cfg).unwrap();

    // Wait briefly for background ASR hot-reload thread to swap in Ready engine.
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !rt.asr_engine_status().is_ready() && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(rt.asr_engine_status().is_ready());

    assert_eq!(rt.handle_ipc(IpcRequest::Ping).asr_ready, Some(true));
    // Now recording & transcription succeed using the newly hot-loaded engine!
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let snap = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    match snap {
        UiSnapshot::ExpandedDraftBar { text, .. } => assert_eq!(text, "热加载后的识别结果"),
        other => panic!("unexpected snapshot: {other:?}"),
    }
}

#[test]
fn late_clipboard_learn_probe_cannot_resurrect_after_lock_or_cancel() {
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let delivery = FakeDeliveryBackend::new();
    let sink = CollectingUiSink::new();
    let mut cfg = Config {
        quick_paste_enabled: true,
        ..Default::default()
    };
    cfg.features.clipboard_learn_enabled = true;

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("请检查 Typelise 配置")),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: Arc::clone(&clock_fn),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsuleDispatched { .. })
    });

    // User copies corrected phrase, then screen locks BEFORE tick runs.
    delivery.set_clipboard_text(Some("请检查 Typeless 配置".to_owned()));
    rt.set_session_locked(true);
    rt.handle_ui_command(UiCommand::SensitiveOrLock);

    // Unlock and advance several ticks: cleared watch MUST NOT resurrect a learn suggestion.
    rt.set_session_locked(false);
    for step in 1..=6 {
        clock.store(1_000 + step * 300, Ordering::Release);
        rt.tick();
    }
    assert!(
        !sink
            .all()
            .iter()
            .any(|s| matches!(s, UiSnapshot::CapsuleLearnSuggestion { .. })),
        "cleared watch must never resurrect learn suggestion"
    );
}

#[test]
fn draft_voice_edit_reevaluates_risk_preserves_original_and_supports_undo() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let polish =
        SequentialPolish::new(&["把超时改成 15 秒，不要改生产环境。", "把超时改成 50 秒。"]);
    let sink = CollectingUiSink::new();
    let cfg = Config {
        auto_expand_draft: true,
        quick_paste_enabled: false,
        polish: Some(miaotype_core::PolishConfig {
            enabled: true,
            endpoint: "http://127.0.0.1:18080/v1".to_owned(),
            model: "qwen3-4b".to_owned(),
            api_key_env: None,
            api_key: None,
            timeout_ms: 5_000,
            allow_remote: false,
        }),
        ..Config::default()
    };

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("把超时改成 15 秒，不要改生产环境")),
        polish: Some(polish),
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: clock_fn,
    });

    // 1. Dictate initial draft.
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let initial = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    match initial {
        UiSnapshot::ExpandedDraftBar {
            text,
            original_text,
            capabilities,
            risk_summaries,
            ..
        } => {
            assert_eq!(text, "把超时改成 15 秒，不要改生产环境。");
            assert_eq!(original_text, "把超时改成 15 秒，不要改生产环境");
            assert!(risk_summaries.is_empty());
            assert!(capabilities.can_voice_edit);
            assert!(!capabilities.can_undo_voice_edit);
        }
        other => panic!("unexpected initial snapshot: {other:?}"),
    }

    // 2. Start follow-up voice edit and finish via explicit UiCommand::StopRecording button.
    rt.handle_ui_command(UiCommand::ToggleDraftVoiceEdit);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsuleRecording { .. })
    });
    rt.handle_ui_command(UiCommand::StopRecording);

    let revised = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::ExpandedDraftBar { text, .. } if text == "把超时改成 50 秒。"
        )
    });
    match revised {
        UiSnapshot::ExpandedDraftBar {
            text,
            original_text,
            risk_summaries,
            capabilities,
            ..
        } => {
            assert_eq!(text, "把超时改成 50 秒。");
            assert_eq!(original_text, "把超时改成 15 秒，不要改生产环境");
            assert!(
                !risk_summaries.is_empty(),
                "follow-up voice edit must re-run semantic risk checks"
            );
            assert!(capabilities.can_undo_voice_edit);
        }
        other => panic!("unexpected revised snapshot: {other:?}"),
    }

    // 3. Undo most recent follow-up edit -> exact pre-edit text & cleared undo capability.
    rt.handle_ui_command(UiCommand::UndoDraftVoiceEdit);
    let undone = sink.all().into_iter().last().unwrap();
    match undone {
        UiSnapshot::ExpandedDraftBar {
            text,
            original_text,
            risk_summaries,
            capabilities,
            pending_hint,
            ..
        } => {
            assert_eq!(text, "把超时改成 15 秒，不要改生产环境。");
            assert_eq!(original_text, "把超时改成 15 秒，不要改生产环境");
            assert!(risk_summaries.is_empty());
            assert!(!capabilities.can_undo_voice_edit);
            assert!(pending_hint.as_deref().is_some_and(|h| h.contains("撤销")));
        }
        other => panic!("unexpected undone snapshot: {other:?}"),
    }
}

#[test]
fn draft_capabilities_explain_why_voice_edit_is_unavailable_without_local_polish() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let sink = CollectingUiSink::new();
    let cfg = Config {
        auto_expand_draft: true,
        quick_paste_enabled: false,
        polish: None,
        ..Default::default()
    };
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("15 秒还是 50 秒，先不定")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let snap = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    match snap {
        UiSnapshot::ExpandedDraftBar { capabilities, .. } => {
            assert!(!capabilities.can_voice_edit);
            assert!(
                capabilities
                    .voice_edit_blocked_reason
                    .as_deref()
                    .is_some_and(|r| r.contains("本地整理模型"))
            );
        }
        other => panic!("unexpected snapshot: {other:?}"),
    }
}

#[test]
fn focus_change_during_processing_keeps_draft_body_hidden_even_with_auto_expand() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let delivery = FakeDeliveryBackend::new();
    let sink = CollectingUiSink::new();
    let cfg = Config {
        auto_expand_draft: true,
        quick_paste_enabled: true,
        ..Default::default()
    };
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("敏感的草稿正文不应自动露在新窗口")),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    // Switch active window before Stop/ProcessingCompleted.
    delivery.set_active_window_json(Some(
        r#"{"address":"0xother","class":"firefox","initialClass":"firefox","title":"Docs"}"#
            .to_owned(),
    ));
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);

    // Must land in CapsulePending (body hidden), NOT auto-expand into the switched window!
    let pending = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsulePending { .. })
    });
    assert!(matches!(pending, UiSnapshot::CapsulePending { .. }));
    assert!(
        !sink
            .all()
            .iter()
            .any(|s| matches!(s, UiSnapshot::ExpandedDraftBar { .. })),
        "focus change must suppress auto_expand_draft so draft body stays hidden until explicitly shown"
    );
    assert_eq!(delivery.paste_count(), 0);
}

#[test]
fn first_run_e2e_unconfigured_to_model_hotload_correction_and_unresolved_choice() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let delivery = FakeDeliveryBackend::new();
    let sink = CollectingUiSink::new();

    struct SeqAsr(std::sync::Mutex<std::collections::VecDeque<String>>);
    impl miaotype_asr::AsrEngine for SeqAsr {
        fn transcribe(&self, _pcm: &[f32]) -> Result<String, miaotype_asr::AsrError> {
            Ok(self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| "fallback".to_owned()))
        }
    }

    let asr_after_download = Arc::new(SeqAsr(std::sync::Mutex::new(
        std::collections::VecDeque::from([
            "改成 15 秒，不，50 秒".to_owned(),
            "15 秒还是 50 秒，先不定".to_owned(),
        ]),
    )));
    let loader_asr = Arc::clone(&asr_after_download);
    let loader: miaotype_app::runtime::AsrLoaderFn = Arc::new(move |cfg, _hotwords| {
        if let Some(dir) = cfg.model_dir.clone() {
            (
                Arc::clone(&loader_asr) as Arc<dyn miaotype_asr::AsrEngine>,
                miaotype_app::runtime::AsrEngineStatus::Ready {
                    model_dir: Some(dir),
                },
            )
        } else {
            (
                Arc::new(FakeAsrEngine::failing(
                    miaotype_asr::AsrError::RuntimeUnavailable {
                        reason: "unconfigured".to_owned(),
                    },
                )),
                miaotype_app::runtime::AsrEngineStatus::Unconfigured,
            )
        }
    });

    // Polish collapses both utterances to "改为 50 秒" -> Layer 3 MUST flag both so user reviews!
    let polish = SequentialPolish::new(&["改为 50 秒", "改为 50 秒"]);
    let cfg = Config {
        quick_paste_enabled: true,
        auto_expand_draft: true,
        polish: Some(miaotype_core::PolishConfig {
            enabled: true,
            endpoint: "http://127.0.0.1:18080/v1".to_owned(),
            model: "local".to_owned(),
            api_key_env: None,
            api_key: None,
            timeout_ms: 5_000,
            allow_remote: false,
        }),
        ..Config::default()
    };

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio.clone()),
        asr: Arc::new(FakeAsrEngine::failing(
            miaotype_asr::AsrError::RuntimeUnavailable {
                reason: "unconfigured".to_owned(),
            },
        )),
        polish: Some(polish),
        delivery: Arc::new(delivery.clone()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: Arc::clone(&clock_fn),
    })
    .with_asr_status(miaotype_app::runtime::AsrEngineStatus::Unconfigured)
    .with_asr_loader(loader);

    // 1. Fresh install: Start blocked cleanly without opening mic.
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_BLOCKED);
    assert_eq!(audio.active_streams(), 0);

    // 2. First-run model download saves model_dir -> hot-loads real ASR engine.
    let mut cfg_next = rt.current_config();
    cfg_next.model_dir = Some(std::path::PathBuf::from("/tmp/first-run-asr"));
    rt.save_and_apply_config(cfg_next).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !rt.asr_engine_status().is_ready() && std::time::Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(rt.asr_engine_status().is_ready());

    // 3. Explicit self-correction: "改成 15 秒，不，50 秒" -> flagged for review, never silently pasted.
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let corr_snap = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::ExpandedDraftBar { original_text, .. } if original_text == "改成 15 秒，不，50 秒"
        )
    });
    match corr_snap {
        UiSnapshot::ExpandedDraftBar {
            text,
            risk_summaries,
            ..
        } => {
            assert_eq!(text, "改为 50 秒");
            assert!(!risk_summaries.is_empty());
        }
        other => panic!("unexpected correction snapshot: {other:?}"),
    }
    assert_eq!(delivery.paste_count(), 0);
    rt.handle_ui_command(UiCommand::CopyFull);
    assert_eq!(delivery.clipboard_text().as_deref(), Some("改为 50 秒"));

    // 4. Unresolved choice: "15 秒还是 50 秒，先不定" -> bad collapse flagged, user toggles Tab to verbatim original!
    clock.store(1_500, Ordering::Release);
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let choice_snap = sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::ExpandedDraftBar { original_text, .. } if original_text == "15 秒还是 50 秒，先不定"
        )
    });
    match choice_snap {
        UiSnapshot::ExpandedDraftBar {
            risk_summaries,
            showing_original,
            ..
        } => {
            assert!(!risk_summaries.is_empty());
            assert!(!showing_original);
        }
        other => panic!("unexpected unresolved-choice snapshot: {other:?}"),
    }
    assert_eq!(delivery.paste_count(), 0);
    rt.handle_ui_command(UiCommand::ToggleView);
    rt.handle_ui_command(UiCommand::CopyFull);
    assert_eq!(
        delivery.clipboard_text().as_deref(),
        Some("15 秒还是 50 秒，先不定")
    );
}

#[test]
fn audio_hotplug_disconnect_and_device_switch_recovers_on_next_session() {
    use miaotype_audio::{
        AudioBackendKind, AudioCapture, AudioError, AudioEventCallback, CaptureHandle,
    };
    use std::sync::atomic::AtomicUsize;

    struct HotplugFakeAudio {
        attempt: AtomicUsize,
    }
    impl AudioCapture for HotplugFakeAudio {
        fn backend_kind(&self) -> AudioBackendKind {
            AudioBackendKind::Fake
        }

        fn start(&self, on_event: AudioEventCallback) -> Result<CaptureHandle, AudioError> {
            let n = self.attempt.fetch_add(1, Ordering::AcqRel);
            if n == 0 {
                // Simulate USB mic unplugged mid-capture: emits FirstFrame + speech, then fails on stop().
                FakeAudioCapture::failing_after_start(
                    speech_pcm(),
                    AudioError::CaptureFailed {
                        reason: "simulated USB microphone hot-unplug EOF".to_owned(),
                    },
                )
                .start(on_event)
            } else {
                FakeAudioCapture::with_chunks(speech_pcm()).start(on_event)
            }
        }
    }

    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let delivery = FakeDeliveryBackend::new();
    let sink = CollectingUiSink::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: true,
            auto_expand_draft: true,
            ..Default::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(HotplugFakeAudio {
            attempt: AtomicUsize::new(0),
        }),
        asr: Arc::new(FakeAsrEngine::returning("热插拔恢复后的完整句")),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: Arc::clone(&clock_fn),
    });

    // Session 1: USB mic disconnects mid-recording -> must NOT paste partial audio; returns to Idle with notice.
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(
        Duration::from_secs(2),
        |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text.contains("设备异常")),
    );
    assert_eq!(delivery.paste_count(), 0);
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::Idle
    );

    // Session 2: User switches device (or re-plugs mic) -> recovers cleanly without restarting daemon.
    clock.store(3_000, Ordering::Release);
    let mut cfg = rt.current_config();
    cfg.audio_input_device = Some("alsa_input.usb-replugged".to_owned());
    rt.save_and_apply_config(cfg).unwrap();

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsuleDispatched { .. })
    });
    assert_eq!(delivery.paste_count(), 1);
}

#[test]
fn long_running_repeated_sessions_stay_bounded_and_fast() {
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn: miaotype_app::runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let delivery = FakeDeliveryBackend::new();
    let sink = CollectingUiSink::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: true,
            auto_expand_draft: false,
            ..Default::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio.clone()),
        asr: Arc::new(FakeAsrEngine::returning("长时稳定性测试句子")),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: Arc::clone(&sink) as Arc<dyn UiSink>,
        clock: Arc::clone(&clock_fn),
    });

    let started = std::time::Instant::now();
    let mut expected_pastes = 0usize;
    for i in 0..50u64 {
        let t = 1_000 + i * 2_000;
        clock.store(t, Ordering::Release);
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);

        match i % 5 {
            0..=2 => {
                // Normal dictation + quick-paste
                assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
                expected_pastes += 1;
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                while delivery.paste_count() < expected_pastes
                    && std::time::Instant::now() < deadline
                {
                    thread::sleep(Duration::from_millis(2));
                }
                assert_eq!(delivery.paste_count(), expected_pastes);
            }
            3 => {
                // Mid-recording cancel
                rt.handle_ui_command(UiCommand::Cancel);
            }
            _ => {
                // Mid-recording lock screen
                rt.set_session_locked(true);
                rt.handle_ui_command(UiCommand::SensitiveOrLock);
                rt.set_session_locked(false);
            }
        }
        clock.store(t + 1_000, Ordering::Release);
        rt.tick();
        assert_eq!(audio.active_streams(), 0);
        assert_eq!(
            rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
            SessionPhase::Idle
        );
    }

    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(10),
        "50 repeated sessions took unexpectedly long: {elapsed:?}"
    );
    assert_eq!(expected_pastes, 30);
    assert_eq!(delivery.paste_count(), 30);
    assert_eq!(rt.current_stats().total_sessions(), 30);
}

#[test]
fn ambiguous_focus_and_missing_lock_monitor_keep_text_for_manual_copy() {
    use miaotype_app::lock_screen::LockScreenState;
    for (class, lock, quick) in [
        ("chromium", LockScreenState::Unlocked, true),
        ("firefox", LockScreenState::Unlocked, false),
        ("code", LockScreenState::Unlocked, true),
        ("editor", LockScreenState::Unavailable, true),
    ] {
        let delivery = FakeDeliveryBackend::new();
        let window = |title: &str| {
            Some(format!(
                r#"{{"address":"0x1","class":"{class}","title":"{title}"}}"#
            ))
        };
        delivery.set_active_window_json(window("Tab A"));
        let sink = CollectingUiSink::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: Config {
                quick_paste_enabled: quick,
                auto_expand_draft: true,
                ..Config::default()
            },
            config_path: None,
            stats_path: None,
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("手动取稿")),
            polish: None,
            delivery: Arc::new(delivery.clone()),
            ui_sink: sink.clone(),
            clock: Arc::new(|| 100),
        });
        rt.lock_state_flag().store(lock);
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        delivery.set_active_window_json(window(if class == "chromium" {
            "Tab B"
        } else {
            "Tab A"
        }));
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::CapsulePending { .. })
        });
        assert_eq!(delivery.paste_count(), 0);
        assert_eq!(
            delivery.clipboard_text().as_deref(),
            Some("original-clipboard")
        );
        assert_eq!(rt.handle_ipc(IpcRequest::Show).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| matches!(s, UiSnapshot::ExpandedDraftBar {capabilities, pending_hint: Some(h), ..} if !capabilities.can_paste && (lock != LockScreenState::Unavailable || h.contains("锁屏"))));
        assert_eq!(rt.handle_ipc(IpcRequest::Paste).exit_code, EXIT_BLOCKED);
        rt.handle_ui_command(UiCommand::CopyFull);
        assert_eq!(delivery.clipboard_text().as_deref(), Some("手动取稿"));
    }
}

#[test]
fn window_level_paste_requires_opt_in_stable_context_and_safe_clipboard() {
    for (enabled, title, rich, dispatch) in [
        (false, "Draft A", false, false),
        (true, "Draft A", false, true),
        (true, "Draft B", false, false),
        (true, "Terminal - zsh", false, false),
        (true, "", false, false),
        (true, "Draft A", true, false),
    ] {
        let delivery = FakeDeliveryBackend::new();
        let window = |title: &str| {
            Some(format!(
                r#"{{"address":"0x1","class":"com.t3tools.T3Code","title":"{title}"}}"#
            ))
        };
        delivery.set_active_window_json(window("Draft A"));
        if rich {
            delivery.set_mime_types(Ok("image/png".to_owned()));
        }
        let sink = CollectingUiSink::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: Config {
                quick_paste_enabled: true,
                window_level_paste: enabled,
                auto_expand_draft: false,
                ..Config::default()
            },
            config_path: None,
            stats_path: None,
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("测试")),
            polish: None,
            delivery: Arc::new(delivery.clone()),
            ui_sink: sink.clone(),
            clock: Arc::new(|| 100),
        });
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        delivery.set_active_window_json(window(title));
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(
                s,
                UiSnapshot::CapsulePending { .. } | UiSnapshot::CapsuleDispatched { .. }
            )
        });
        assert_eq!(
            delivery.paste_count(),
            usize::from(dispatch),
            "{enabled} {title} {rich}"
        );
    }
}
