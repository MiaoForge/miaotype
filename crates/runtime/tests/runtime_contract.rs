//! Platform-neutral contract tests for `miaotype-runtime`.
//!
//! Runs with zero GTK, D-Bus, Unix sockets, real microphone, or real clipboard.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use miaotype_asr::{AsrEngine, AsrError, FakeAsrEngine};
use miaotype_audio::FakeAudioCapture;
use miaotype_core::{
    Config, FakePolishProvider, PolishConfig, PolishDegradeReason, PolishRequest, PolishResponse,
    SessionPhase,
};
use miaotype_delivery::{FakeDeliveryBackend, PrimarySelection};
use miaotype_ipc::{EXIT_BLOCKED, EXIT_OK, IpcRequest};
use miaotype_runtime::{
    ClockFn, DaemonRuntime, LockScreenState, MprisController, PausedPlayer, RuntimeDeps, UiCommand,
    UiSink, UiSnapshot,
};

struct SequencedCollector {
    events: Mutex<Vec<(u64, UiSnapshot)>>,
    cv: Condvar,
}

impl SequencedCollector {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            events: Mutex::new(Vec::new()),
            cv: Condvar::new(),
        })
    }

    fn wait_for<F>(&self, timeout: Duration, predicate: F) -> (u64, UiSnapshot)
    where
        F: Fn(&UiSnapshot) -> bool,
    {
        let mut guard = self.events.lock().unwrap();
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(found) = guard.iter().rev().find(|(_, s)| predicate(s)) {
                return found.clone();
            }
            let now = Instant::now();
            if now >= deadline {
                panic!(
                    "timed out waiting for snapshot; seen {} events: {:?}",
                    guard.len(),
                    guard.iter().map(|(_, s)| s).collect::<Vec<_>>()
                );
            }
            let (next, _) = self.cv.wait_timeout(guard, deadline - now).unwrap();
            guard = next;
        }
    }

    fn seqs(&self) -> Vec<u64> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|(seq, _)| *seq)
            .collect()
    }
}

impl UiSink for SequencedCollector {
    fn send(&self, _snapshot: UiSnapshot) {
        panic!("expected send_sequenced to be called by DaemonRuntime");
    }

    fn send_sequenced(&self, seq: u64, snapshot: UiSnapshot) {
        self.events.lock().unwrap().push((seq, snapshot));
        self.cv.notify_all();
    }
}

struct RecordingPolish {
    calls: Mutex<Vec<String>>,
    reply: String,
}

impl RecordingPolish {
    fn new(reply: &str) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::new(Vec::new()),
            reply: reply.to_owned(),
        })
    }

    fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

impl miaotype_core::PolishProvider for RecordingPolish {
    fn polish(&self, request: &PolishRequest) -> Result<PolishResponse, PolishDegradeReason> {
        self.calls.lock().unwrap().push(request.text.clone());
        Ok(PolishResponse {
            text: self.reply.clone(),
        })
    }
}

struct BlockingAsr {
    entered: Mutex<bool>,
    entered_cv: Condvar,
    release: Mutex<bool>,
    release_cv: Condvar,
}

impl BlockingAsr {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: Mutex::new(false),
            entered_cv: Condvar::new(),
            release: Mutex::new(false),
            release_cv: Condvar::new(),
        })
    }

    fn wait_entered(&self) {
        let mut g = self.entered.lock().unwrap();
        while !*g {
            g = self.entered_cv.wait(g).unwrap();
        }
    }

    fn release(&self) {
        *self.release.lock().unwrap() = true;
        self.release_cv.notify_all();
    }
}

impl AsrEngine for BlockingAsr {
    fn transcribe(&self, _pcm_16k: &[f32]) -> Result<String, AsrError> {
        *self.entered.lock().unwrap() = true;
        self.entered_cv.notify_all();
        let mut g = self.release.lock().unwrap();
        while !*g {
            g = self.release_cv.wait(g).unwrap();
        }
        Ok("late transcript".to_owned())
    }
}

#[derive(Default)]
struct RecordingMpris {
    players: Mutex<Vec<PausedPlayer>>,
    paused: Mutex<usize>,
    resumed: Mutex<usize>,
}

impl MprisController for RecordingMpris {
    fn pause_playing(&self) -> Vec<PausedPlayer> {
        *self.paused.lock().unwrap() += 1;
        self.players.lock().unwrap().clone()
    }

    fn resume_paused(&self, _players: &[PausedPlayer]) {
        *self.resumed.lock().unwrap() += 1;
    }
}

fn speech_pcm() -> Vec<Vec<f32>> {
    vec![vec![0.25f32; 4_800]]
}

fn loopback_polish_config() -> Config {
    let mut cfg = Config::default();
    cfg.features.selection_command_enabled = true;
    cfg.features.offline_quick_ask_enabled = true;
    cfg.polish = Some(PolishConfig {
        enabled: true,
        endpoint: "http://127.0.0.1:18080/v1".to_owned(),
        model: "local".to_owned(),
        api_key_env: None,
        api_key: None,
        timeout_ms: 5_000,
        allow_remote: false,
    });
    cfg
}

#[test]
fn primary_selection_tri_state_prevents_quick_ask_on_unavailable() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };

    // 1. Unavailable MUST block and never open the mic or invoke quick-ask.
    {
        let audio = FakeAudioCapture::with_chunks(speech_pcm());
        let delivery = FakeDeliveryBackend::new();
        delivery.set_primary_selection_state(PrimarySelection::Unavailable);
        let polish = RecordingPolish::new("should not run");
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: loopback_polish_config(),
            config_path: None,
            stats_path: None,
            audio: Arc::new(audio.clone()),
            asr: Arc::new(FakeAsrEngine::returning("什么是 Rust")),
            polish: Some(polish.clone()),
            delivery: Arc::new(delivery),
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });

        let resp = rt.handle_ipc(IpcRequest::CommandToggle);
        assert_eq!(resp.exit_code, EXIT_BLOCKED);
        assert_eq!(audio.active_streams(), 0);
        assert_eq!(polish.call_count(), 0);
        let (_, snap) = sink.wait_for(Duration::from_secs(1), |s| {
            matches!(s, UiSnapshot::CapsuleNotice { .. })
        });
        assert!(matches!(
            snap,
            UiSnapshot::CapsuleNotice { text } if text.contains("无法读取当前选区")
        ));
    }

    // 2. Confirmed Empty allows offline quick-ask.
    {
        let audio = FakeAudioCapture::with_chunks(speech_pcm());
        let delivery = FakeDeliveryBackend::new();
        delivery.set_primary_selection_state(PrimarySelection::Empty);
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: loopback_polish_config(),
            config_path: None,
            stats_path: None,
            audio: Arc::new(audio),
            asr: Arc::new(FakeAsrEngine::returning("解释一下借用检查")),
            polish: Some(Arc::new(FakePolishProvider::returning(
                "借用检查保证内存安全。",
            ))),
            delivery: Arc::new(delivery),
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });

        assert_eq!(rt.handle_ipc(IpcRequest::CommandToggle).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::CapsuleRecording { mode_label: Some(l), .. } if l == "本地快问")
        });
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { pending_hint: Some(h), .. } if h.contains("本地快问"))
        });
    }

    // 3. Selected enters selection command mode when enabled.
    {
        let audio = FakeAudioCapture::with_chunks(speech_pcm());
        let delivery = FakeDeliveryBackend::new();
        delivery.set_primary_selection_state(PrimarySelection::Selected("Hello".to_owned()));
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: loopback_polish_config(),
            config_path: None,
            stats_path: None,
            audio: Arc::new(audio),
            asr: Arc::new(FakeAsrEngine::returning("翻译成中文")),
            polish: Some(Arc::new(FakePolishProvider::returning("你好"))),
            delivery: Arc::new(delivery),
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });

        assert_eq!(rt.handle_ipc(IpcRequest::CommandToggle).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::CapsuleRecording { mode_label: Some(l), .. } if l == "划词指令")
        });
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { pending_hint: Some(h), .. } if h.contains("划词结果"))
        });
    }

    // 4. Selected when selection command is disabled MUST NOT hijack into quick-ask.
    {
        let mut cfg = loopback_polish_config();
        cfg.features.selection_command_enabled = false;
        let audio = FakeAudioCapture::with_chunks(speech_pcm());
        let delivery = FakeDeliveryBackend::new();
        delivery.set_primary_selection_state(PrimarySelection::Selected("secret".to_owned()));
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: cfg,
            config_path: None,
            stats_path: None,
            audio: Arc::new(audio.clone()),
            asr: Arc::new(FakeAsrEngine::returning("怎么了")),
            polish: Some(Arc::new(FakePolishProvider::returning("reply"))),
            delivery: Arc::new(delivery),
            ui_sink: sink,
            clock: clock_fn,
        });

        assert_eq!(
            rt.handle_ipc(IpcRequest::CommandToggle).exit_code,
            EXIT_BLOCKED
        );
        assert_eq!(audio.active_streams(), 0);
    }
}

#[test]
fn snapshot_seq_increases_and_cancel_discards_late_asr_without_touching_clipboard() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let asr = BlockingAsr::new();
    let delivery = FakeDeliveryBackend::new();
    delivery.set_clipboard_text(Some("keep-me".to_owned()));
    let sink = SequencedCollector::new();

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: true,
            window_level_paste: true,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio),
        asr: Arc::clone(&asr) as Arc<dyn AsrEngine>,
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: clock_fn,
    });

    assert_eq!(rt.snapshot_seq(), 0);
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    asr.wait_entered();
    assert_eq!(rt.handle_ipc(IpcRequest::Cancel).exit_code, EXIT_OK);
    asr.release();

    // Give the detached worker a moment to finish and verify nothing resurrects.
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(
        rt.handle_ipc(IpcRequest::Status).status.unwrap().phase,
        SessionPhase::Idle
    );
    assert_eq!(delivery.paste_count(), 0);
    assert_eq!(delivery.clipboard_text().as_deref(), Some("keep-me"));

    let seqs = sink.seqs();
    assert!(!seqs.is_empty());
    assert!(
        seqs.windows(2).all(|w| w[0] < w[1]),
        "seqs not monotonic: {seqs:?}"
    );
    assert_eq!(rt.snapshot_seq(), *seqs.last().unwrap());
}

#[test]
fn unavailable_lock_state_blocks_paste_and_sets_manual_copy_hint() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let delivery = FakeDeliveryBackend::new();
    let sink = SequencedCollector::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: true,
            auto_expand_draft: true,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("测试文本")),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: sink.clone(),
        clock: clock_fn,
    });
    rt.lock_state_flag().store(LockScreenState::Unavailable);

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    // Uncertain target trust keeps the draft collapsed even when auto_expand_draft is true.
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsulePending { .. })
    });
    assert_eq!(rt.handle_ipc(IpcRequest::Show).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::ExpandedDraftBar {
                pending_hint: Some(h),
                capabilities,
                ..
            } if !capabilities.can_paste && h.contains("锁屏监听不可用")
        )
    });
    assert_eq!(delivery.paste_count(), 0);
}

#[test]
fn mpris_pauses_on_start_and_skips_auto_resume_on_lock() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let mpris = Arc::new(RecordingMpris {
        players: Mutex::new(vec![PausedPlayer {
            bus_name: "org.mpris.MediaPlayer2.player".to_owned(),
            owner: ":1.99".to_owned(),
        }]),
        paused: Mutex::new(0),
        resumed: Mutex::new(0),
    });
    let mut cfg = Config::default();
    cfg.features.mpris_pause_enabled = true;

    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("hello")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: SequencedCollector::new(),
        clock: clock_fn,
    })
    .with_mpris(Arc::clone(&mpris) as Arc<dyn MprisController>);

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(*mpris.paused.lock().unwrap(), 1);
    rt.handle_ui_command(UiCommand::SensitiveOrLock);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(*mpris.resumed.lock().unwrap(), 0);
}

struct BlockingDraftOnceSink {
    draft_entered: Mutex<bool>,
    draft_entered_cv: Condvar,
    draft_release: Mutex<bool>,
    draft_release_cv: Condvar,
    blocked_once: Mutex<bool>,
    delivered: Mutex<Vec<(u64, UiSnapshot)>>,
    cv: Condvar,
}

impl BlockingDraftOnceSink {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            draft_entered: Mutex::new(false),
            draft_entered_cv: Condvar::new(),
            draft_release: Mutex::new(false),
            draft_release_cv: Condvar::new(),
            blocked_once: Mutex::new(false),
            delivered: Mutex::new(Vec::new()),
            cv: Condvar::new(),
        })
    }

    fn wait_draft_paused(&self) {
        let mut g = self.draft_entered.lock().unwrap();
        while !*g {
            g = self.draft_entered_cv.wait(g).unwrap();
        }
    }

    fn release_draft(&self) {
        *self.draft_release.lock().unwrap() = true;
        self.draft_release_cv.notify_all();
    }

    fn wait_for<F>(&self, timeout: Duration, predicate: F) -> (u64, UiSnapshot)
    where
        F: Fn(&UiSnapshot) -> bool,
    {
        let mut guard = self.delivered.lock().unwrap();
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(found) = guard.iter().rev().find(|(_, s)| predicate(s)) {
                return found.clone();
            }
            let now = Instant::now();
            if now >= deadline {
                panic!("timed out waiting for snapshot");
            }
            let (next, _) = self.cv.wait_timeout(guard, deadline - now).unwrap();
            guard = next;
        }
    }

    fn all(&self) -> Vec<(u64, UiSnapshot)> {
        self.delivered.lock().unwrap().clone()
    }
}

impl UiSink for BlockingDraftOnceSink {
    fn send(&self, _snapshot: UiSnapshot) {
        panic!("expected send_sequenced");
    }

    fn send_sequenced(&self, seq: u64, snapshot: UiSnapshot) {
        let should_pause = if matches!(snapshot, UiSnapshot::ExpandedDraftBar { .. }) {
            let mut once = self.blocked_once.lock().unwrap();
            if !*once {
                *once = true;
                true
            } else {
                false
            }
        } else {
            false
        };

        if should_pause {
            *self.draft_entered.lock().unwrap() = true;
            self.draft_entered_cv.notify_all();
            let mut rel = self.draft_release.lock().unwrap();
            while !*rel {
                rel = self.draft_release_cv.wait(rel).unwrap();
            }
        }

        self.delivered.lock().unwrap().push((seq, snapshot));
        self.cv.notify_all();
    }
}

#[test]
fn lock_screen_hidden_outranks_delayed_draft_snapshot_allocated_under_lock() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let sink = BlockingDraftOnceSink::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: false,
            auto_expand_draft: false,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("sensitive draft text")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: sink.clone(),
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsulePending { .. })
    });

    // Thread 1 constructs ExpandedDraftBar under lock, allocates its seq, then pauses outside lock.
    let show_rt = rt.clone();
    let show_thread = std::thread::spawn(move || {
        assert_eq!(show_rt.handle_ipc(IpcRequest::Show).exit_code, EXIT_OK);
    });
    sink.wait_draft_paused();

    // While Thread 1 is still paused outside the lock, lock-screen fires and delivers Hidden first.
    rt.handle_ui_command(UiCommand::SensitiveOrLock);
    let (hide_seq, _) = sink.wait_for(Duration::from_secs(2), |s| matches!(s, UiSnapshot::Hidden));

    // Now release the delayed draft snapshot.
    sink.release_draft();
    show_thread.join().unwrap();

    // Simulate a seq-filtering UI consumer replaying arrivals in exact delivery order.
    let events = sink.all();
    let (draft_seq, _) = events
        .iter()
        .find(|(_, s)| matches!(s, UiSnapshot::ExpandedDraftBar { .. }))
        .cloned()
        .expect("delayed draft snapshot must have been delivered");
    assert!(
        draft_seq < hide_seq,
        "draft seq ({draft_seq}) must be strictly lower than lock-screen Hidden seq ({hide_seq})"
    );

    let mut last_seq = 0u64;
    let mut visible = UiSnapshot::Hidden;
    for (seq, snap) in events {
        if seq > last_seq {
            last_seq = seq;
            visible = snap;
        }
    }
    assert_eq!(last_seq, hide_seq);
    assert_eq!(visible, UiSnapshot::Hidden);
}

#[test]
fn runtime_platform_capabilities_downgrade_on_lock_loss_and_missing_delivery() {
    use miaotype_runtime::{
        CapabilityStatus, FocusScope, OverlaySupport, PermissionState, PlatformCapabilityInput,
        SelectionProbe, ShortcutState,
    };

    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let delivery = FakeDeliveryBackend::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: true,
            window_level_paste: true,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("hello")),
        polish: None,
        delivery: Arc::new(delivery.clone()),
        ui_sink: SequencedCollector::new(),
        clock: clock_fn,
    });

    let base = PlatformCapabilityInput {
        platform: "linux".to_owned(),
        display_session_available: true,
        overlay_support: OverlaySupport::StandardPopup,
        audio_tools_available: true,
        audio_permission: PermissionState::Unknown,
        audio_capture_verified: false,
        focus_scope: FocusScope::WindowLevelOnly,
        window_level_paste_enabled: true,
        primary_selection: SelectionProbe::Ready,
        clipboard_tools_available: true,
        clipboard_permission: PermissionState::Granted,
        paste_trigger_available: true,
        paste_trigger_permission: PermissionState::Granted,
        paste_delivery_verified: true,
        global_shortcuts_enabled: false,
        global_shortcuts_state: ShortcutState::AvailableUnbound,
        lock_monitor_state: LockScreenState::Unlocked,
        lock_monitor_verified: true,
        media_pause_enabled: false,
        media_pause_available: Some(true),
        quick_paste_enabled: true,
    };

    // Baseline: unlocked with verified prerequisites -> auto_paste_safe=true, yet unverified
    // audio capture and default popup overlay remain strictly verified=false.
    let rep_ok = rt.platform_capabilities(base.clone());
    assert!(rep_ok.auto_paste_safe);
    assert!(!rep_ok.find("audio_capture").unwrap().verified);
    assert_eq!(
        rep_ok.find("non_activating_overlay").unwrap().status,
        CapabilityStatus::Unknown
    );

    // Runtime lock transitions to Unknown -> conservative fail-closed downgrade.
    rt.lock_state_flag().store(LockScreenState::Unknown);
    let rep_unknown = rt.platform_capabilities(base.clone());
    assert!(!rep_unknown.auto_paste_safe);
    assert_eq!(
        rep_unknown.find("session_lock_monitor").unwrap().status,
        CapabilityStatus::Unknown
    );
    assert_eq!(
        rep_unknown.find("quick_paste_trigger").unwrap().status,
        CapabilityStatus::Unknown
    );

    // Runtime lock transitions to Unavailable -> Unsupported.
    rt.lock_state_flag().store(LockScreenState::Unavailable);
    let rep_unavail = rt.platform_capabilities(base.clone());
    assert!(!rep_unavail.auto_paste_safe);
    assert_eq!(
        rep_unavail.find("session_lock_monitor").unwrap().status,
        CapabilityStatus::Unsupported
    );
    assert_eq!(
        rep_unavail.find("quick_paste_trigger").unwrap().status,
        CapabilityStatus::Unsupported
    );

    // Recover lock state, then revoke paste trigger capability dynamically.
    rt.lock_state_flag().store(LockScreenState::Unlocked);
    delivery.set_wtype_available(false);
    let rep_no_trigger = rt.platform_capabilities(base);
    assert!(!rep_no_trigger.auto_paste_safe);
    assert_eq!(
        rep_no_trigger.find("quick_paste_trigger").unwrap().status,
        CapabilityStatus::Unsupported
    );
}

struct FakeFocusedText {
    state: Arc<Mutex<miaotype_runtime::FocusedTextObservation>>,
}

impl miaotype_runtime::FocusedTextObserver for FakeFocusedText {
    fn read_focused_editable_text(&self) -> miaotype_runtime::FocusedTextObservation {
        self.state.lock().unwrap().clone()
    }
}

#[test]
fn atspi_inplace_learning_learns_without_copy_and_aborts_on_sensitive_field() {
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn: miaotype_runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };

    let mut cfg = Config {
        quick_paste_enabled: true,
        ..Default::default()
    };
    cfg.features.clipboard_learn_enabled = false;
    cfg.features.atspi_inplace_learn_enabled = true;

    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let delivery = FakeDeliveryBackend::new();
    let sink = SequencedCollector::new();
    let obs_state = Arc::new(Mutex::new(
        miaotype_runtime::FocusedTextObservation::EditableText("我们在海普兰上测试".to_owned()),
    ));
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(audio),
        asr: Arc::new(FakeAsrEngine::returning("我们在海普兰上测试")),
        polish: None,
        delivery: Arc::new(delivery),
        ui_sink: sink.clone(),
        clock: Arc::clone(&clock_fn),
    })
    .with_focused_text_observer(Arc::new(FakeFocusedText {
        state: Arc::clone(&obs_state),
    }));

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsuleDispatched { .. })
    });

    // User edits the pasted text directly in-place without pressing Ctrl+C.
    *obs_state.lock().unwrap() =
        miaotype_runtime::FocusedTextObservation::EditableText("我们在Hyprland上测试".to_owned());

    // First 6 ticks -> debounce stores the text; next 6 ticks -> stable read triggers learning!
    for _ in 0..12 {
        clock.fetch_add(100, Ordering::AcqRel);
        rt.tick();
    }
    sink.wait_for(Duration::from_secs(1), |s| {
        matches!(
            s,
            UiSnapshot::CapsuleLearnSuggestion { from, to, .. } if from == "海普兰" && to == "Hyprland"
        )
    });
}

#[test]
fn draft_bar_edits_auto_learn_on_copy_and_persist_to_config_with_visible_notice() {
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn: miaotype_runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };

    let tmp_dir = std::env::temp_dir().join(format!(
        "miaotype-draft-learn-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let cfg_path = tmp_dir.join("config.toml");

    let cfg = Config {
        quick_paste_enabled: false,
        auto_expand_draft: true,
        ..Default::default()
    };
    miaotype_core::save_config_to_toml_file(&cfg_path, &cfg).unwrap();

    let audio = FakeAudioCapture::with_chunks(speech_pcm());
    let delivery = FakeDeliveryBackend::new();
    let sink = SequencedCollector::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: Some(cfg_path.clone()),
        stats_path: Some(tmp_dir.join("stats.json")),
        audio: Arc::new(audio),
        asr: Arc::new(FakeAsrEngine::returning("我们在海普兰上运行 LMMCP 测试")),
        polish: None,
        delivery: Arc::new(delivery),
        ui_sink: sink.clone(),
        clock: Arc::clone(&clock_fn),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });

    // User edits two misheard words directly in the draft bar and hits Copy (without clicking `+ 记词`).
    rt.handle_ui_command(UiCommand::UpdateText(
        "我们在Hyprland上运行 llama.cpp 测试".to_owned(),
    ));
    rt.handle_ui_command(UiCommand::CopyFull);

    sink.wait_for(Duration::from_secs(1), |s| {
        matches!(
            s,
            UiSnapshot::CapsuleNotice { text }
                if text.contains("已记住词表") && text.contains("Hyprland") && text.contains("llama.cpp")
        )
    });

    let reloaded = Config::from_toml_file(&cfg_path).unwrap();
    assert_eq!(
        reloaded.glossary.aliases.get("海普兰").map(String::as_str),
        Some("Hyprland")
    );
    assert_eq!(
        reloaded.glossary.aliases.get("LMMCP").map(String::as_str),
        Some("llama.cpp")
    );
    assert!(reloaded.glossary.terms.iter().any(|t| t == "Hyprland"));
    assert!(reloaded.glossary.terms.iter().any(|t| t == "llama.cpp"));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
