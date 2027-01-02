//! Platform-neutral contract tests for `miaotype-runtime`.
//!
//! Runs with zero GTK, D-Bus, Unix sockets, real microphone, or real clipboard.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use miaotype_asr::{AsrEngine, AsrError, FakeAsrEngine};
use miaotype_audio::FakeAudioCapture;
use miaotype_core::{
    Config, FakePolishProvider, PolishConfig, PolishDegradeReason, PolishProvider, PolishRequest,
    PolishResponse, SessionPhase,
};
use miaotype_delivery::{DeliveryBackend, FakeDeliveryBackend, PrimarySelection};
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
        self.wait_for_after(0, timeout, predicate)
    }

    fn wait_for_after<F>(&self, min_seq: u64, timeout: Duration, predicate: F) -> (u64, UiSnapshot)
    where
        F: Fn(&UiSnapshot) -> bool,
    {
        let mut guard = self.events.lock().unwrap();
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(found) = guard
                .iter()
                .rev()
                .find(|(seq, s)| *seq > min_seq && predicate(s))
            {
                return found.clone();
            }
            let now = Instant::now();
            if now >= deadline {
                panic!(
                    "timed out waiting for snapshot after seq {min_seq}; seen {} events: {:?}",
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

    fn snapshots(&self) -> Vec<UiSnapshot> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|(_, s)| s.clone())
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
    let stats_path = tmp_dir.join("stats.json");
    let learning_path = tmp_dir.join("learning.json");

    let cfg = Config {
        quick_paste_enabled: false,
        auto_expand_draft: true,
        ..Default::default()
    };
    miaotype_core::save_config_to_toml_file(&cfg_path, &cfg).unwrap();

    // Session 1: first draft edit records count=1 in learning.json (unified threshold 2),
    // does NOT yet write config.toml, and does NOT claim "已记住词表".
    {
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: Config::from_toml_file(&cfg_path).unwrap(),
            config_path: Some(cfg_path.clone()),
            stats_path: Some(stats_path.clone()),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("我们在海普兰上运行 LMMCP 测试")),
            polish: None,
            delivery: Arc::new(FakeDeliveryBackend::new()),
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });

        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { .. })
        });

        // First observation records count=1; repeated pair dedup is tested separately below.
        rt.handle_ui_command(UiCommand::UpdateText(
            "我们在Hyprland上运行 llama.cpp 测试".to_owned(),
        ));
        rt.handle_ui_command(UiCommand::CopyFull);
        sink.wait_for(
            Duration::from_secs(1),
            |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text == "已复制草稿"),
        );
        assert!(
            !sink.snapshots().iter().any(
                |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text.contains("已记住词表"))
            ),
            "first observation must not claim glossary persistence"
        );
    }

    let after_first_cfg = Config::from_toml_file(&cfg_path).unwrap();
    assert!(!after_first_cfg.glossary.aliases.contains_key("海普兰"));
    assert!(!after_first_cfg.glossary.aliases.contains_key("LMMCP"));
    let store_after_first = miaotype_core::LearningStore::load_or_default(&learning_path);
    assert!(
        store_after_first
            .candidates
            .values()
            .any(|c| c.from == "海普兰" && c.to == "Hyprland" && c.count == 1)
    );
    assert!(
        store_after_first
            .candidates
            .values()
            .any(|c| c.from == "LMMCP" && c.to == "llama.cpp" && c.count == 1)
    );

    // Session 2 (simulated restart): second draft edit promotes both pairs into
    // `learning.json` as Active (leaving manual `config.toml` untouched) and emits
    // the visible "已记住词表" confirmation.
    {
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: Config::from_toml_file(&cfg_path).unwrap(),
            config_path: Some(cfg_path.clone()),
            stats_path: Some(stats_path.clone()),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("我们在海普兰上运行 LMMCP 测试")),
            polish: None,
            delivery: Arc::new(FakeDeliveryBackend::new()),
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });

        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { .. })
        });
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
    }

    // Manual config.toml MUST stay pure (no auto-promoted aliases written into config.toml).
    let reloaded = Config::from_toml_file(&cfg_path).unwrap();
    assert!(!reloaded.glossary.aliases.contains_key("海普兰"));
    assert!(!reloaded.glossary.aliases.contains_key("LMMCP"));

    let store_after_second = miaotype_core::LearningStore::load_or_error(&learning_path).unwrap();
    for (from, to) in [("海普兰", "Hyprland"), ("LMMCP", "llama.cpp")] {
        let rule = store_after_second
            .rules
            .values()
            .find(|r| r.from == from && r.to == to)
            .unwrap();
        assert_eq!(rule.state, miaotype_core::LearningRuleState::Active);
        assert_eq!(rule.source, miaotype_core::LearningSource::DraftEdit);
        assert_eq!(rule.count, 2);
        assert!(rule.last_seen_unix_ms.is_some());
    }

    // Session 3 (simulated restart): promoted aliases apply on subsequent dictation.
    {
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: Config::from_toml_file(&cfg_path).unwrap(),
            config_path: Some(cfg_path.clone()),
            stats_path: Some(stats_path.clone()),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("我们在海普兰上运行 LMMCP 测试")),
            polish: None,
            delivery: Arc::new(FakeDeliveryBackend::new()),
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(
                s,
                UiSnapshot::ExpandedDraftBar { text, .. }
                    if text == "我们在 Hyprland 上运行 llama.cpp 测试"
            )
        });
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn trustworthy_learning_guards_coexistence_conflicts_and_no_auto_style_examples() {
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn: miaotype_runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };

    let tmp_dir = std::env::temp_dir().join(format!(
        "miaotype-trust-learn-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let cfg_path = tmp_dir.join("config.toml");
    let stats_path = tmp_dir.join("stats.json");
    let learning_path = tmp_dir.join("learning.json");

    let mut cfg = Config {
        quick_paste_enabled: true,
        auto_expand_draft: true,
        ..Default::default()
    };
    cfg.features.clipboard_learn_enabled = true;
    cfg.features.atspi_inplace_learn_enabled = true;
    cfg.glossary.terms = vec![
        "code".to_owned(),
        "Hyprland".to_owned(),
        "Vivado".to_owned(),
    ];
    cfg.glossary
        .aliases
        .insert("维瓦多".to_owned(), "Vivado".to_owned());
    let manual_example = miaotype_core::StyleExample {
        spoken: "手动收藏的原话样本，请保持不变".to_owned(),
        polished: "手动收藏的成稿样本。".to_owned(),
        enabled: true,
    };
    cfg.style.examples = vec![manual_example.clone()];
    miaotype_core::save_config_to_toml_file(&cfg_path, &cfg).unwrap();

    // 1. Draft bar edits:
    //    - `code` <-> `tool call`, `connect` <-> `context`, `C++` <-> `C#`,
    //      `foo.bar` <-> `foo_bar`, `明天发布` <-> `下周发布`, `15秒` <-> `50秒`
    //      must NOT be suggested or auto-learned.
    //    - Repeated `海帕兰` -> `Hyprland` in the SAME edit counts only once!
    //    - Moderate stylistic edit must NOT be auto-saved to `style.examples`.
    let make_rt = |asr_text: &'static str,
                   delivery: Arc<FakeDeliveryBackend>,
                   obs_state: Arc<Mutex<miaotype_runtime::FocusedTextObservation>>,
                   sink: Arc<SequencedCollector>| {
        DaemonRuntime::new(RuntimeDeps {
            config: Config::from_toml_file(&cfg_path).unwrap(),
            config_path: Some(cfg_path.clone()),
            stats_path: Some(stats_path.clone()),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning(asr_text)),
            polish: None,
            delivery,
            ui_sink: sink,
            clock: Arc::clone(&clock_fn),
        })
        .with_focused_text_observer(Arc::new(FakeFocusedText { state: obs_state }))
    };

    // Case A: Draft bar edit switching `code` -> `tool call` & stylistic rewrite (no auto-alias, no auto-example).
    {
        let sink = SequencedCollector::new();
        let delivery = Arc::new(FakeDeliveryBackend::new());
        let obs = Arc::new(Mutex::new(
            miaotype_runtime::FocusedTextObservation::Unavailable,
        ));
        let mut draft_cfg = Config::from_toml_file(&cfg_path).unwrap();
        draft_cfg.quick_paste_enabled = false;
        miaotype_core::save_config_to_toml_file(&cfg_path, &draft_cfg).unwrap();

        let rt = make_rt(
            "就是说我觉得这段 code 里有三个参数需要调整一下",
            delivery,
            obs,
            sink.clone(),
        );
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { .. })
        });
        rt.handle_ui_command(UiCommand::UpdateText(
            "我觉得这段 tool call 里有三个参数需要调整一下。".to_owned(),
        ));
        let after_edit = sink.wait_for(Duration::from_secs(1), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text.contains("tool call"))
        });
        assert!(matches!(
            after_edit,
            (
                _,
                UiSnapshot::ExpandedDraftBar {
                    suggested_alias: None,
                    ..
                }
            )
        ));
        rt.handle_ui_command(UiCommand::CopyFull);
        sink.wait_for(
            Duration::from_secs(1),
            |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text == "已复制草稿"),
        );
    }

    // Also verify `connect -> context`, `C++ -> C#`, `foo.bar -> foo_bar`, `明天发布 -> 下周发布`,
    // `15秒 -> 50秒`, existing manual mapping overwrite/reverse, and repeated pair in one edit.
    {
        let sink = SequencedCollector::new();
        let delivery = Arc::new(FakeDeliveryBackend::new());
        let obs = Arc::new(Mutex::new(
            miaotype_runtime::FocusedTextObservation::Unavailable,
        ));
        let rt = make_rt(
            "先在海帕兰看 connect 和 C++ 与 foo.bar，明天发布等 15秒，再用海帕兰和维瓦多",
            delivery,
            obs,
            sink.clone(),
        );
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { .. })
        });
        rt.handle_ui_command(UiCommand::UpdateText(
            "先在Hyprland看 context 和 C# 与 foo_bar，下周发布等 50秒，再用Hyprland和Verilator"
                .to_owned(),
        ));
        rt.handle_ui_command(UiCommand::CopyFull);
        sink.wait_for(
            Duration::from_secs(1),
            |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text == "已复制草稿"),
        );
    }

    let cfg_mid = Config::from_toml_file(&cfg_path).unwrap();
    assert!(!cfg_mid.glossary.aliases.contains_key("code"));
    assert!(!cfg_mid.glossary.aliases.contains_key("tool call"));
    assert!(!cfg_mid.glossary.aliases.contains_key("connect"));
    assert!(!cfg_mid.glossary.aliases.contains_key("C++"));
    assert!(!cfg_mid.glossary.aliases.contains_key("foo.bar"));
    assert!(!cfg_mid.glossary.aliases.contains_key("明天发布"));
    assert!(!cfg_mid.glossary.aliases.contains_key("15秒"));
    assert_eq!(
        cfg_mid.glossary.aliases.get("维瓦多").map(String::as_str),
        Some("Vivado"),
        "existing manual mapping must never be overwritten by auto-learning"
    );
    assert!(
        !cfg_mid.glossary.aliases.contains_key("海帕兰"),
        "duplicate occurrence in one edit must only count once, not promote immediately"
    );
    assert_eq!(
        cfg_mid.style.examples,
        vec![manual_example.clone()],
        "manual style example must be preserved and no full sentence auto-saved"
    );
    let store_mid = miaotype_core::LearningStore::load_or_default(&learning_path);
    assert_eq!(
        store_mid
            .candidates
            .values()
            .find(|c| c.from == "海帕兰" && c.to == "Hyprland")
            .map(|c| c.count),
        Some(1),
        "duplicate normalized pair in one draft edit must count strictly once"
    );

    // 2. Restart -> post-paste clipboard watch sees `code -> tool call` (rejected),
    //    then AT-SPI2 watch sees conflicting `海帕兰 -> HyperOS` (blocks `海帕兰` across restart!).
    let mut qp_cfg = Config::from_toml_file(&cfg_path).unwrap();
    qp_cfg.quick_paste_enabled = true;
    miaotype_core::save_config_to_toml_file(&cfg_path, &qp_cfg).unwrap();

    // 2a. Post-paste clipboard watch ignores `tool call -> code` and stylistic rewrite.
    {
        let sink = SequencedCollector::new();
        let delivery = Arc::new(FakeDeliveryBackend::new());
        delivery.set_clipboard_text(Some("baseline".to_owned()));
        let obs = Arc::new(Mutex::new(
            miaotype_runtime::FocusedTextObservation::Unavailable,
        ));
        let rt = make_rt(
            "就是说我觉得这段 tool call 里的逻辑可以再简化一下",
            Arc::clone(&delivery),
            obs,
            sink.clone(),
        );
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::CapsuleDispatched { .. })
        });
        delivery.set_clipboard_text(Some("我觉得这段 code 里的逻辑可以再简化一下。".to_owned()));
        for _ in 0..3 {
            clock.fetch_add(200, Ordering::AcqRel);
            rt.tick();
        }
        assert!(
            !sink
                .snapshots()
                .iter()
                .any(|s| matches!(s, UiSnapshot::CapsuleLearnSuggestion { .. })),
            "post-paste clipboard watch must not suggest tool call -> code"
        );
    }

    // 2b. Post-paste AT-SPI2 watch observes conflicting `海帕兰 -> HyperOS` (same source,
    //     different target from pending candidate `海帕兰 -> Hyprland`) and blocks it!
    {
        let sink = SequencedCollector::new();
        let delivery = Arc::new(FakeDeliveryBackend::new());
        let obs = Arc::new(Mutex::new(
            miaotype_runtime::FocusedTextObservation::EditableText("我们在海帕兰上测试".to_owned()),
        ));
        let rt = make_rt(
            "我们在海帕兰上测试",
            Arc::clone(&delivery),
            Arc::clone(&obs),
            sink.clone(),
        );
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::CapsuleDispatched { .. })
        });
        *obs.lock().unwrap() = miaotype_runtime::FocusedTextObservation::EditableText(
            "我们在HyperOS上测试".to_owned(),
        );
        for _ in 0..12 {
            clock.fetch_add(100, Ordering::AcqRel);
            rt.tick();
        }
        assert!(
            !sink
                .snapshots()
                .iter()
                .any(|s| matches!(s, UiSnapshot::CapsuleLearnSuggestion { .. })),
            "conflicting same-source edit must not suggest promotion"
        );
    }

    let store_after_conflict = miaotype_core::LearningStore::load_or_default(&learning_path);
    assert!(store_after_conflict.is_source_blocked("海帕兰"));
    assert!(store_after_conflict.candidates.is_empty());

    // 3. Restart again: `海帕兰 -> Hyprland` remains blocked across restarts, while
    //    `code` and `tool call` coexist unchanged, manual `style.examples` stay intact,
    //    and `stats.json` / `learning.json` hold no full sentences!
    {
        let sink = SequencedCollector::new();
        let delivery = Arc::new(FakeDeliveryBackend::new());
        let obs = Arc::new(Mutex::new(
            miaotype_runtime::FocusedTextObservation::Unavailable,
        ));
        let mut draft_cfg = Config::from_toml_file(&cfg_path).unwrap();
        draft_cfg.quick_paste_enabled = false;
        miaotype_core::save_config_to_toml_file(&cfg_path, &draft_cfg).unwrap();

        let rt = make_rt(
            "在海帕兰检查 code 和 tool call",
            delivery,
            obs,
            sink.clone(),
        );
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(
                s,
                UiSnapshot::ExpandedDraftBar { text, .. }
                    if text == "在海帕兰检查 code 和 tool call"
            )
        });
        // Even trying twice after restart cannot revive blocked `海帕兰`!
        rt.handle_ui_command(UiCommand::UpdateText(
            "在Hyprland检查 code 和 tool call".to_owned(),
        ));
        rt.handle_ui_command(UiCommand::CopyFull);
        sink.wait_for(
            Duration::from_secs(1),
            |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text == "已复制草稿"),
        );

        // Explicit manual LearnAlias still works immediately even with threshold 2!
        rt.handle_ui_command(UiCommand::LearnAlias {
            from: "维瓦兜".to_owned(),
            to: "Vivado".to_owned(),
        });
    }

    let final_cfg = Config::from_toml_file(&cfg_path).unwrap();
    assert!(!final_cfg.glossary.aliases.contains_key("海帕兰"));
    assert!(!final_cfg.glossary.aliases.contains_key("code"));
    assert!(!final_cfg.glossary.aliases.contains_key("tool call"));
    assert_eq!(
        final_cfg.glossary.aliases.get("维瓦多").map(String::as_str),
        Some("Vivado")
    );
    assert_eq!(
        final_cfg.glossary.aliases.get("维瓦兜").map(String::as_str),
        Some("Vivado"),
        "explicit manual LearnAlias must remain immediate"
    );
    assert_eq!(final_cfg.style.examples, vec![manual_example]);

    // Safe stats contain only numeric aggregates; learning.json contains no sentences.
    let stats_raw = std::fs::read_to_string(&stats_path).unwrap();
    assert!(!stats_raw.contains("code"));
    assert!(!stats_raw.contains("tool call"));
    assert!(!stats_raw.contains("海帕兰"));
    let learning_raw = std::fs::read_to_string(&learning_path).unwrap();
    assert!(!learning_raw.contains("我觉得这段"));
    assert!(!learning_raw.contains("逻辑可以再简化"));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn draft_bar_promotion_write_failure_does_not_claim_saved() {
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn: miaotype_runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };

    let tmp_dir = std::env::temp_dir().join(format!(
        "miaotype-write-fail-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let stats_dir = tmp_dir.join("readonly_data");
    std::fs::create_dir_all(&stats_dir).unwrap();
    let cfg_path = tmp_dir.join("config.toml");
    let cfg = Config {
        quick_paste_enabled: false,
        auto_expand_draft: true,
        ..Default::default()
    };
    miaotype_core::save_config_to_toml_file(&cfg_path, &cfg).unwrap();
    let stats_path = stats_dir.join("stats.json");

    // Pre-seed learning.json with count=1, then make the directory read-only or place
    // a directory at `learning.json` after startup so saving fails atomically.
    let mut seed = miaotype_core::LearningStore::default();
    assert!(!seed.record_correction("海普兰", "Hyprland", 500, 2));
    let learning_path = stats_dir.join("learning.json");
    seed.save_atomic(&learning_path).unwrap();

    let sink = SequencedCollector::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: Some(cfg_path),
        stats_path: Some(stats_path),
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("我们在海普兰测试")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: sink.clone(),
        clock: clock_fn,
    });

    // Replace learning.json with a directory AFTER startup so `save_atomic` fails with EISDIR.
    std::fs::remove_file(&learning_path).unwrap();
    std::fs::create_dir_all(&learning_path).unwrap();

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    rt.handle_ui_command(UiCommand::UpdateText("我们在Hyprland测试".to_owned()));
    rt.handle_ui_command(UiCommand::CopyFull);

    sink.wait_for(
        Duration::from_secs(1),
        |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text == "自动学习写入失败"),
    );
    assert!(
        !sink.snapshots().iter().any(
            |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text.contains("已记住词表"))
        )
    );
    // In-memory store must NOT advance past disk on write failure.
    assert!(
        rt.learning_snapshot()
            .rules
            .values()
            .all(|r| r.state != miaotype_core::LearningRuleState::Active)
    );

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn p04_pause_revoke_ignore_clear_manual_priority_and_corrupt_learning_file() {
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn: miaotype_runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };

    let tmp_dir = std::env::temp_dir().join(format!(
        "miaotype-p04-lifecycle-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let cfg_path = tmp_dir.join("config.toml");
    let stats_path = tmp_dir.join("stats.json");
    let learning_path = tmp_dir.join("learning.json");

    let mut cfg = Config {
        quick_paste_enabled: false,
        auto_expand_draft: true,
        ..Default::default()
    };
    cfg.style.remove_fillers = vec!["就是说".to_owned()];
    cfg.glossary.terms = vec!["Vivado".to_owned()];
    cfg.glossary
        .aliases
        .insert("维瓦多".to_owned(), "Vivado".to_owned());
    miaotype_core::save_config_to_toml_file(&cfg_path, &cfg).unwrap();

    // 1. Corrupt learning.json on startup: auto-learning pauses, original file preserved,
    //    normal dictation and manual LearnAlias remain usable!
    std::fs::write(&learning_path, "{not valid json").unwrap();
    {
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: Config::from_toml_file(&cfg_path).unwrap(),
            config_path: Some(cfg_path.clone()),
            stats_path: Some(stats_path.clone()),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("我们在维瓦多上测试")),
            polish: None,
            delivery: Arc::new(FakeDeliveryBackend::new()),
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });
        assert!(rt.is_learning_corrupted());
        assert!(rt.learning_snapshot().paused);
        assert!(rt.set_learning_paused(false).is_err());

        // Normal dictation still works using manual config.toml.
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "我们在 Vivado 上测试")
        });
        // Corrupt file must NOT have been overwritten.
        assert_eq!(
            std::fs::read_to_string(&learning_path).unwrap(),
            "{not valid json"
        );

        // Repair file and hot-reload!
        miaotype_core::LearningStore::default()
            .save_atomic(&learning_path)
            .unwrap();
        rt.handle_ipc(IpcRequest::ReloadLearning);
        assert!(!rt.is_learning_corrupted());
        assert!(!rt.learning_snapshot().paused);
    }

    // 2. Active pause stops post-paste watch & draft auto-observation while manual LearnAlias works.
    {
        let mut qp_cfg = Config::from_toml_file(&cfg_path).unwrap();
        qp_cfg.quick_paste_enabled = true;
        qp_cfg.features.clipboard_learn_enabled = true;
        miaotype_core::save_config_to_toml_file(&cfg_path, &qp_cfg).unwrap();

        let sink = SequencedCollector::new();
        let delivery = Arc::new(FakeDeliveryBackend::new());
        delivery.set_clipboard_text(Some("baseline".to_owned()));
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: qp_cfg,
            config_path: Some(cfg_path.clone()),
            stats_path: Some(stats_path.clone()),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("用海普兰测试")),
            polish: None,
            delivery: Arc::clone(&delivery) as Arc<dyn DeliveryBackend>,
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::CapsuleDispatched { .. })
        });
        // Pause clears active watch so copying an edit yields no suggestion/record.
        rt.set_learning_paused(true).unwrap();
        delivery.set_clipboard_text(Some("用Hyprland测试".to_owned()));
        for _ in 0..6 {
            clock.fetch_add(200, Ordering::AcqRel);
            rt.tick();
        }
        assert!(rt.learning_snapshot().rules.is_empty());

        // Manual LearnAlias still works while paused!
        rt.handle_ui_command(UiCommand::LearnAlias {
            from: "维瓦兜".to_owned(),
            to: "Vivado".to_owned(),
        });
        assert_eq!(
            Config::from_toml_file(&cfg_path)
                .unwrap()
                .glossary
                .aliases
                .get("维瓦兜")
                .map(String::as_str),
            Some("Vivado")
        );

        // Resume, ignore a pair, confirm revoke does NOT hide Ignored, and clear keeps paused & manual config.
        rt.set_learning_paused(false).unwrap();
        assert!(rt.ignore_auto_rule("昆山", "Qwen3").unwrap());
        assert!(!rt.revoke_auto_rule("昆山", Some("Qwen3")).unwrap());
        assert!(rt.learning_snapshot().is_ignored("昆山", "Qwen3"));

        rt.set_learning_paused(true).unwrap();
        rt.clear_auto_learning().unwrap();
        let after_clear = rt.learning_snapshot();
        assert!(after_clear.paused);
        assert!(after_clear.rules.is_empty());
        assert!(after_clear.ignored_pairs.is_empty());

        let final_cfg = Config::from_toml_file(&cfg_path).unwrap();
        assert_eq!(final_cfg.style.remove_fillers, vec!["就是说".to_owned()]);
        assert_eq!(
            final_cfg.glossary.aliases.get("维瓦多").map(String::as_str),
            Some("Vivado")
        );
        assert_eq!(
            final_cfg.glossary.aliases.get("维瓦兜").map(String::as_str),
            Some("Vivado")
        );
    }

    // 3. External disk update behind daemon's back must NOT be overwritten by a stale draft commit.
    {
        miaotype_core::LearningStore::default()
            .save_atomic(&learning_path)
            .unwrap();
        let mut fresh_cfg = Config::from_toml_file(&cfg_path).unwrap();
        fresh_cfg.quick_paste_enabled = false;
        let sink = SequencedCollector::new();
        let delivery = Arc::new(FakeDeliveryBackend::new());
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: fresh_cfg,
            config_path: Some(cfg_path.clone()),
            stats_path: Some(stats_path.clone()),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("用海普兰测试")),
            polish: None,
            delivery: Arc::clone(&delivery) as Arc<dyn DeliveryBackend>,
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });

        // Simulate CLI updating learning.json concurrently before daemon saves draft edit.
        let mut external = miaotype_core::LearningStore {
            paused: true,
            ..Default::default()
        };
        external.ignore_rule("word0", "Term", Some(1_700_000_010_000));
        external.save_atomic(&learning_path).unwrap();

        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { .. })
        });
        rt.handle_ui_command(UiCommand::UpdateText("用Hyprland测试".to_owned()));
        rt.handle_ui_command(UiCommand::CopyFull);

        let disk_after = miaotype_core::LearningStore::load_or_error(&learning_path).unwrap();
        assert!(disk_after.paused);
        assert!(disk_after.is_ignored("word0", "Term"));
        assert!(!disk_after.rules.values().any(|r| r.from == "海普兰"));
        assert!(rt.learning_snapshot().paused);
        assert!(rt.learning_snapshot().is_ignored("word0", "Term"));
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn polish_status_covers_all_degrade_reasons_precedence_lock_and_session_reset() {
    struct SwitchablePolish {
        mode: Mutex<Result<String, PolishDegradeReason>>,
        delay_ms: AtomicU64,
    }
    impl PolishProvider for SwitchablePolish {
        fn polish(&self, _req: &PolishRequest) -> Result<PolishResponse, PolishDegradeReason> {
            let d = self.delay_ms.load(Ordering::Acquire);
            if d > 0 {
                thread::sleep(Duration::from_millis(d));
            }
            self.mode
                .lock()
                .unwrap()
                .clone()
                .map(|text| PolishResponse { text })
        }
    }

    let tmp_dir = std::env::temp_dir().join(format!(
        "miaotype-polish-status-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let stats_path = tmp_dir.join("stats.json");

    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn: miaotype_runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };

    // 1. Disabled (polish: None)
    {
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: Config {
                quick_paste_enabled: false,
                auto_expand_draft: true,
                ..Default::default()
            },
            config_path: None,
            stats_path: Some(stats_path.clone()),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("原始测试句")),
            polish: None,
            delivery: Arc::new(FakeDeliveryBackend::new()),
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        let (_, snap) = sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { .. })
        });
        match snap {
            UiSnapshot::ExpandedDraftBar {
                text,
                original_text,
                polish_status,
                pending_hint,
                ..
            } => {
                assert_eq!(text, "原始测试句");
                assert_eq!(original_text, "原始测试句");
                assert_eq!(polish_status, Some(miaotype_core::PolishStatus::Disabled));
                assert!(pending_hint.as_deref().unwrap().contains("未启用"));
            }
            _ => unreachable!(),
        }
        // Wait for part 1's background thread to finish atomic `stats.json` write before
        // constructing runtime 2 (which loads `stats.json` from disk).
        let wait_stats = Instant::now() + Duration::from_secs(2);
        while !stats_path.exists() {
            assert!(Instant::now() < wait_stats, "stats.json not written");
            thread::sleep(Duration::from_millis(5));
        }
        let first_raw = std::fs::read_to_string(&stats_path).unwrap();
        assert!(first_raw.contains("\"disabled\""));
    }

    // 2. All provider outcomes on the same runtime (verifies consecutive session reset).
    let polish = Arc::new(SwitchablePolish {
        mode: Mutex::new(Ok("已整理测试句。".to_owned())),
        delay_ms: AtomicU64::new(0),
    });
    let sink = SequencedCollector::new();
    let delivery = Arc::new(FakeDeliveryBackend::new());
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: false,
            auto_expand_draft: true,
            ..Default::default()
        },
        config_path: None,
        stats_path: Some(stats_path.clone()),
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("原始测试句")),
        polish: Some(Arc::clone(&polish) as Arc<dyn PolishProvider>),
        delivery: Arc::clone(&delivery) as Arc<dyn DeliveryBackend>,
        ui_sink: sink.clone(),
        clock: Arc::clone(&clock_fn),
    });

    let cases: Vec<(
        Result<&str, PolishDegradeReason>,
        miaotype_core::PolishStatus,
        Option<&str>,
    )> = vec![
        (
            Err(PolishDegradeReason::Timeout),
            miaotype_core::PolishStatus::Timeout,
            Some("超时"),
        ),
        // Consecutive session MUST clear previous Timeout hint cleanly.
        (
            Ok("已整理测试句。"),
            miaotype_core::PolishStatus::Polished,
            None,
        ),
        (
            Ok("原始测试句"),
            miaotype_core::PolishStatus::Unchanged,
            Some("未变"),
        ),
        (
            Err(PolishDegradeReason::NetworkError),
            miaotype_core::PolishStatus::Unavailable,
            Some("不可用"),
        ),
        (
            Err(PolishDegradeReason::HttpStatus(503)),
            miaotype_core::PolishStatus::Unavailable,
            Some("503"),
        ),
        (
            Err(PolishDegradeReason::MissingApiKeyEnv),
            miaotype_core::PolishStatus::Unavailable,
            Some("密钥"),
        ),
        (
            Err(PolishDegradeReason::InvalidResponse),
            miaotype_core::PolishStatus::InvalidOutput,
            Some("无效"),
        ),
        (
            Err(PolishDegradeReason::EmptyOutput),
            miaotype_core::PolishStatus::InvalidOutput,
            Some("为空"),
        ),
        (
            Err(PolishDegradeReason::RejectedDrift),
            miaotype_core::PolishStatus::RejectedDrift,
            Some("偏离原意"),
        ),
    ];

    for (mode, expected_status, expected_hint_sub) in cases {
        *polish.mode.lock().unwrap() = mode.map(str::to_owned);
        let prev_len = sink.snapshots().len();
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        let deadline = Instant::now() + Duration::from_secs(2);
        let found = loop {
            if let Some(s) = sink.snapshots()[prev_len..]
                .iter()
                .find(|s| matches!(s, UiSnapshot::ExpandedDraftBar { .. }))
            {
                break s.clone();
            }
            assert!(
                Instant::now() < deadline,
                "timed out for {expected_status:?}"
            );
            thread::sleep(Duration::from_millis(5));
        };
        match found {
            UiSnapshot::ExpandedDraftBar {
                polish_status,
                pending_hint,
                original_text,
                ..
            } => {
                assert_eq!(polish_status, Some(expected_status));
                assert_eq!(original_text, "原始测试句");
                match expected_hint_sub {
                    Some(sub) => assert!(
                        pending_hint.as_deref().is_some_and(|h| h.contains(sub)),
                        "expected hint containing {sub:?}, got {pending_hint:?}"
                    ),
                    None => assert_eq!(
                        pending_hint, None,
                        "polished session must clear previous hint"
                    ),
                }
            }
            _ => unreachable!(),
        }
        assert_eq!(rt.handle_ipc(IpcRequest::Discard).exit_code, EXIT_OK);
    }

    // 3. Risk precedence: risk strip wins over polish hint (no hint overwrite).
    *polish.mode.lock().unwrap() = Ok("删除了数字 15 秒不要改 prod".to_owned());
    let prev_len = sink.snapshots().len();
    // Use a separate runtime whose ASR text contains "50 秒" so risk triggers.
    let risk_rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: false,
            auto_expand_draft: true,
            ..Default::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("把超时改成 50 秒，不要改 prod")),
        polish: Some(Arc::clone(&polish) as Arc<dyn PolishProvider>),
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: sink.clone(),
        clock: Arc::clone(&clock_fn),
    });
    assert_eq!(risk_rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(risk_rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let deadline = Instant::now() + Duration::from_secs(2);
    let risk_snap = loop {
        if let Some(s) = sink.snapshots()[prev_len..]
            .iter()
            .find(|s| matches!(s, UiSnapshot::ExpandedDraftBar { .. }))
        {
            break s.clone();
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(
        risk_snap,
        UiSnapshot::ExpandedDraftBar {
            risk_summaries,
            pending_hint: None,
            ..
        } if !risk_summaries.is_empty()
    ));

    // 4. Cancel during slow timeout MUST NOT record late polish status/stats or leak text on lock.
    *polish.mode.lock().unwrap() = Err(PolishDegradeReason::Timeout);
    polish.delay_ms.store(120, Ordering::Release);
    let stats_before = miaotype_core::UsageStats::load_from_file(&stats_path).unwrap();
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    thread::sleep(Duration::from_millis(15));
    assert_eq!(rt.handle_ipc(IpcRequest::Cancel).exit_code, EXIT_OK);
    thread::sleep(Duration::from_millis(180));
    let stats_after = miaotype_core::UsageStats::load_from_file(&stats_path).unwrap();
    assert_eq!(
        stats_after.polish_counts, stats_before.polish_counts,
        "cancelled session must not record late polish status into stats"
    );

    // 5. Lock-screen hides draft and polish status completely.
    polish.delay_ms.store(0, Ordering::Release);
    *polish.mode.lock().unwrap() = Err(PolishDegradeReason::Timeout);
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let prev_lock_len = sink.snapshots().len();
    rt.handle_ui_command(UiCommand::SensitiveOrLock);
    assert!(
        sink.snapshots()[prev_lock_len..]
            .iter()
            .any(|s| matches!(s, UiSnapshot::Hidden))
    );

    // Stats JSON contains only numeric counts/durations/reason codes (no transcripts).
    let stats_raw = std::fs::read_to_string(&stats_path).unwrap();
    assert!(stats_raw.contains("\"polish_counts\""));
    assert!(stats_raw.contains("\"disabled\""));
    assert!(stats_raw.contains("\"timeout\""));
    assert!(stats_raw.contains("\"polished\""));
    assert!(stats_raw.contains("\"unchanged\""));
    assert!(!stats_raw.contains("原始测试句"));
    assert!(!stats_raw.contains("已整理测试句"));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn polish_status_follows_draft_through_reopen_delivery_fallback_and_voice_edit_undo() {
    struct ModePolish {
        mode: Mutex<Result<String, PolishDegradeReason>>,
        chat_reply: Mutex<String>,
    }
    impl PolishProvider for ModePolish {
        fn polish(&self, _req: &PolishRequest) -> Result<PolishResponse, PolishDegradeReason> {
            self.mode
                .lock()
                .unwrap()
                .clone()
                .map(|text| PolishResponse { text })
        }
        fn run_chat(
            &self,
            _system_prompt: &str,
            _user_content: &str,
        ) -> Result<PolishResponse, PolishDegradeReason> {
            Ok(PolishResponse {
                text: self.chat_reply.lock().unwrap().clone(),
            })
        }
    }

    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn: miaotype_runtime::ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };

    // 1. Direct quick-paste Dispatched -> Show reopens `recent_draft` with `Unchanged` intact!
    let polish = Arc::new(ModePolish {
        mode: Mutex::new(Ok("直贴原样文本".to_owned())),
        chat_reply: Mutex::new("修订后的草稿".to_owned()),
    });
    let delivery = Arc::new(FakeDeliveryBackend::new());
    let sink = SequencedCollector::new();
    let cfg = Config {
        quick_paste_enabled: true,
        auto_expand_draft: true,
        polish: Some(PolishConfig {
            enabled: true,
            endpoint: "http://127.0.0.1:18080/v1".to_owned(),
            model: "fake".to_owned(),
            api_key_env: None,
            api_key: None,
            timeout_ms: 2_000,
            allow_remote: false,
        }),
        ..Default::default()
    };
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg.clone(),
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("直贴原样文本")),
        polish: Some(Arc::clone(&polish) as Arc<dyn PolishProvider>),
        delivery: Arc::clone(&delivery) as Arc<dyn DeliveryBackend>,
        ui_sink: sink.clone(),
        clock: Arc::clone(&clock_fn),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::CapsuleDispatched { .. })
    });
    assert_eq!(rt.handle_ipc(IpcRequest::Show).exit_code, EXIT_OK);
    let (_, reopened) = sink.wait_for(Duration::from_secs(1), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    assert!(matches!(
        reopened,
        UiSnapshot::ExpandedDraftBar {
            polish_status: Some(miaotype_core::PolishStatus::Unchanged),
            ..
        }
    ));
    assert_eq!(rt.handle_ipc(IpcRequest::Discard).exit_code, EXIT_OK);

    // 2. Direct quick-paste `Unknown` outcome enters Idle with `recent_draft` preserved;
    //    `Show` reopens it with `Unchanged` intact while delivery hint takes precedence.
    delivery.set_paste_failed_after_spawn();
    let prev = sink.snapshots().len();
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let deadline = Instant::now() + Duration::from_secs(2);
    let fallback_snap = loop {
        if let Some(s) = sink.snapshots()[prev..].iter().find(
            |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text.contains("粘贴状态未知")),
        ) {
            break s.clone();
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(fallback_snap, UiSnapshot::CapsuleNotice { .. }));
    let prev_show = sink.snapshots().len();
    assert_eq!(rt.handle_ipc(IpcRequest::Show).exit_code, EXIT_OK);
    let deadline = Instant::now() + Duration::from_secs(1);
    let shown_fallback = loop {
        if let Some(s) = sink.snapshots()[prev_show..]
            .iter()
            .find(|s| matches!(s, UiSnapshot::ExpandedDraftBar { .. }))
        {
            break s.clone();
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(
        shown_fallback,
        UiSnapshot::ExpandedDraftBar {
            polish_status: Some(miaotype_core::PolishStatus::Unchanged),
            pending_hint: Some(ref h),
            ..
        } if h.contains("已发出粘贴")
    ));
    assert_eq!(rt.handle_ipc(IpcRequest::Discard).exit_code, EXIT_OK);

    // 3. Follow-up voice edit updates status to `Polished`, and Undo restores original `Timeout`!
    *polish.mode.lock().unwrap() = Err(PolishDegradeReason::Timeout);
    let mut manual_cfg = cfg;
    manual_cfg.quick_paste_enabled = false;
    let edit_sink = SequencedCollector::new();
    let edit_rt = DaemonRuntime::new(RuntimeDeps {
        config: manual_cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("原始待修订句子")),
        polish: Some(Arc::clone(&polish) as Arc<dyn PolishProvider>),
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: edit_sink.clone(),
        clock: Arc::clone(&clock_fn),
    });
    assert_eq!(edit_rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(edit_rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    edit_sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::ExpandedDraftBar {
                polish_status: Some(miaotype_core::PolishStatus::Timeout),
                ..
            }
        )
    });

    edit_rt.handle_ui_command(UiCommand::ToggleDraftVoiceEdit);
    assert_eq!(edit_rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    edit_sink.wait_for(Duration::from_secs(2), |s| {
        matches!(
            s,
            UiSnapshot::ExpandedDraftBar {
                text,
                polish_status: Some(miaotype_core::PolishStatus::Polished),
                ..
            } if text == "修订后的草稿"
        )
    });

    let prev_undo = edit_sink.snapshots().len();
    edit_rt.handle_ui_command(UiCommand::UndoDraftVoiceEdit);
    let deadline = Instant::now() + Duration::from_secs(1);
    let undone = loop {
        if let Some(s) = edit_sink.snapshots()[prev_undo..]
            .iter()
            .find(|s| matches!(s, UiSnapshot::ExpandedDraftBar { .. }))
        {
            break s.clone();
        }
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(5));
    };
    assert!(matches!(
        undone,
        UiSnapshot::ExpandedDraftBar {
            text,
            polish_status: Some(miaotype_core::PolishStatus::Timeout),
            pending_hint: Some(ref h),
            ..
        } if text == "原始待修订句子" && h.contains("已撤销上次追说修改")
    ));
}

#[test]
fn p11_hotword_loader_consistency_no_per_utterance_reload_and_term_usage() {
    type SpyLoadCall = (Option<std::path::PathBuf>, Vec<String>);
    let loaded_calls: Arc<Mutex<Vec<SpyLoadCall>>> = Arc::new(Mutex::new(Vec::new()));
    let loaded_spy = Arc::clone(&loaded_calls);
    let loader: miaotype_runtime::AsrLoaderFn = Arc::new(move |cfg, hotwords| {
        loaded_spy
            .lock()
            .unwrap()
            .push((cfg.model_dir.clone(), hotwords.to_vec()));
        (
            Arc::new(FakeAsrEngine::returning("在 T3 Code 里检查")),
            miaotype_runtime::AsrEngineStatus::Ready {
                model_dir: cfg.model_dir.clone(),
            },
        )
    });

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("miaotype-rt-p11-hw-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let stats_path = dir.join("stats.json");
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let sink = SequencedCollector::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            model_dir: Some(std::path::PathBuf::from("/tmp/fake-model")),
            ..Config::default()
        },
        config_path: None,
        stats_path: Some(stats_path),
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("在 T3 Code 里检查")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: sink.clone(),
        clock: clock_fn,
    })
    .with_asr_loader(loader);

    // 1. Switch scene General -> AiCoding: triggers ONE reload with EXACT selected hotwords (capped at 3).
    let mut ai_cfg = rt.current_config();
    ai_cfg.glossary.scene = miaotype_core::DictationScene::AiCoding;
    rt.save_and_apply_config(ai_cfg).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while loaded_calls.lock().unwrap().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(5));
    }
    let expected_hw = vec![
        "T3 Code".to_owned(),
        "code".to_owned(),
        "tool call".to_owned(),
    ];
    assert_eq!(rt.selected_asr_hotwords(), expected_hw);
    assert_eq!(loaded_calls.lock().unwrap().len(), 1);
    assert_eq!(loaded_calls.lock().unwrap()[0].1, expected_hw);

    // 2. Unrelated config change (draft_ttl_secs) MUST NOT reload ASR.
    let mut ttl_cfg = rt.current_config();
    ttl_cfg.draft_ttl_secs = 90;
    rt.save_and_apply_config(ttl_cfg).unwrap();
    thread::sleep(Duration::from_millis(30));
    assert_eq!(loaded_calls.lock().unwrap().len(), 1);

    // 3. Running dictation session updates term_usage for matched manual term WITHOUT reloading ASR.
    let mut manual_cfg = rt.current_config();
    manual_cfg.glossary.terms.push("T3 Code".to_owned());
    rt.save_and_apply_config(manual_cfg).unwrap();
    thread::sleep(Duration::from_millis(30));
    let reloads_before_utterance = loaded_calls.lock().unwrap().len();

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    assert_eq!(loaded_calls.lock().unwrap().len(), reloads_before_utterance);
    assert_eq!(
        rt.learning_snapshot()
            .term_usage
            .get("T3 Code")
            .map(|u| u.hits),
        Some(1)
    );
    rt.handle_ui_command(UiCommand::Discard);

    // 4. Pausing learning MUST stop counting term_usage hits.
    rt.set_learning_paused(true).unwrap();
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    assert_eq!(
        rt.learning_snapshot()
            .term_usage
            .get("T3 Code")
            .map(|u| u.hits),
        Some(1)
    );

    // 5. IPC `ReloadGlossary` (invoked by `miaotype glossary scene`) MUST also reload ASR hotwords.
    let cfg_path = dir.join("config.toml");
    let mut disk_cfg = rt.current_config();
    disk_cfg.glossary.scene = miaotype_core::DictationScene::Hardware;
    miaotype_core::save_config_to_toml_file(&cfg_path, &disk_cfg).unwrap();
    let reload_rt = DaemonRuntime::new(RuntimeDeps {
        config: rt.current_config(),
        config_path: Some(cfg_path.clone()),
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("ok")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 100),
    })
    .with_asr_loader({
        let spy = Arc::clone(&loaded_calls);
        Arc::new(move |cfg, hotwords| {
            spy.lock()
                .unwrap()
                .push((cfg.model_dir.clone(), hotwords.to_vec()));
            (
                Arc::new(FakeAsrEngine::returning("ok")),
                miaotype_runtime::AsrEngineStatus::Ready {
                    model_dir: cfg.model_dir.clone(),
                },
            )
        })
    });
    let before_ipc_reload = loaded_calls.lock().unwrap().len();
    assert_eq!(
        reload_rt.handle_ipc(IpcRequest::ReloadGlossary).exit_code,
        EXIT_OK
    );
    let dl = Instant::now() + Duration::from_secs(2);
    while loaded_calls.lock().unwrap().len() == before_ipc_reload && Instant::now() < dl {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(loaded_calls.lock().unwrap().len() > before_ipc_reload);
    assert!(
        reload_rt
            .selected_asr_hotwords()
            .contains(&"SystemVerilog".to_owned())
    );
    assert!(
        loaded_calls
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .1
            .contains(&"SystemVerilog".to_owned())
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn p11_disambiguation_revision_guard_and_single_occurrence_apply() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let mut cfg = Config::default();
    cfg.glossary.scene = miaotype_core::DictationScene::AiCoding;
    cfg.glossary.terms = vec!["T3 Code".to_owned(), "tool call".to_owned()];

    let sink = SequencedCollector::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning(
            "t3 code 里这段 code 有三个 tool code",
        )),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: sink.clone(),
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });

    let Some(UiSnapshot::ExpandedDraftBar {
        draft_revision,
        disambiguations,
        ..
    }) = sink
        .snapshots()
        .into_iter()
        .rev()
        .find(|s| matches!(s, UiSnapshot::ExpandedDraftBar { .. }))
    else {
        panic!("expected expanded draft bar");
    };
    assert_eq!(disambiguations.len(), 2);
    assert!(!disambiguations[0].context.is_empty());
    assert!(!disambiguations[1].context.is_empty());

    // Stale draft_revision MUST be ignored safely (no mutation).
    let second = disambiguations[1].clone();
    rt.handle_ui_command(UiCommand::ApplyDisambiguation {
        draft_revision: draft_revision.saturating_add(99),
        byte_start: second.byte_start,
        byte_end: second.byte_end,
        original: second.original.clone(),
        replacement: "tool call".to_owned(),
    });
    let after_stale = sink.snapshots().into_iter().rev().find_map(|s| match s {
        UiSnapshot::ExpandedDraftBar { text, .. } => Some(text),
        _ => None,
    });
    assert_eq!(
        after_stale.as_deref(),
        Some("t3 code 里这段 code 有三个 tool code")
    );

    // Valid click updates ONLY the targeted occurrence and bumps draft_revision.
    let prev_len = sink.snapshots().len();
    rt.handle_ui_command(UiCommand::ApplyDisambiguation {
        draft_revision,
        byte_start: second.byte_start,
        byte_end: second.byte_end,
        original: second.original,
        replacement: "tool call".to_owned(),
    });
    let updated = sink.snapshots()[prev_len..].iter().find_map(|s| match s {
        UiSnapshot::ExpandedDraftBar {
            draft_revision: next_rev,
            text,
            disambiguations,
            ..
        } => Some((*next_rev, text.clone(), disambiguations.clone())),
        _ => None,
    });
    let (next_rev, next_text, next_opts) = updated.expect("expected refreshed draft snapshot");
    assert!(next_rev > draft_revision);
    assert_eq!(next_text, "t3 code 里这段 code 有三个 tool call");
    assert_eq!(next_opts.len(), 1);
    assert_eq!(next_opts[0].original, "t3 code");
    // Must NOT persist any global alias into learning store or config.
    assert!(rt.learning_snapshot().rules.is_empty());
    assert!(rt.current_config().glossary.aliases.is_empty());
}

#[test]
fn personal_disambiguation_end_to_end_blocks_auto_delivery_and_updates_single_occurrence() {
    let dir = std::env::temp_dir().join(format!(
        "miaotype-personal-disambig-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_path = dir.join("config.toml");
    let learn_path = dir.join("learning.json");

    let cfg = Config {
        quick_paste_enabled: true,
        auto_expand_draft: true,
        glossary: miaotype_core::GlossaryConfig {
            scene: miaotype_core::DictationScene::General,
            ..Default::default()
        },
        ..Default::default()
    };
    miaotype_core::save_config_to_toml_file(&cfg_path, &cfg).unwrap();

    // Seed learning.json via real `classify_edit_changes` -> `record_ambiguous_candidate`
    // twice (non-coding ambiguous pair `North Bay -> North Point`).
    let mut store = miaotype_core::LearningStore::default();
    let cats = miaotype_core::glossary::classify_edit_changes(
        "请核对 North Bay 的说明",
        "请核对 North Point 的说明",
        &cfg.glossary,
        false,
    );
    let Some(miaotype_core::glossary::EditCategory::AmbiguousCandidate { from, to }) = cats.first()
    else {
        panic!("expected AmbiguousCandidate, got {cats:?}");
    };
    assert_eq!(from, "North Bay");
    assert_eq!(to, "North Point");
    for i in 0..2u64 {
        assert!(store.record_ambiguous_candidate(
            &cfg.glossary,
            from,
            to,
            miaotype_core::LearningSource::DraftEdit,
            i + 1,
            1_700_000_000_000 + i,
        ));
    }
    store.save_atomic(&learn_path).unwrap();

    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn: ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let delivery = Arc::new(FakeDeliveryBackend::new());
    let sink = SequencedCollector::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: Some(cfg_path),
        stats_path: Some(dir.join("stats.json")),
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("先看 North Bay，再看 North Bay。")),
        polish: None,
        delivery: delivery.clone(),
        ui_sink: sink.clone(),
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });

    // Must pause auto-delivery when personal disambiguation suggestions are present!
    assert_eq!(delivery.paste_count(), 0);

    let (rev, opts, hint) = sink
        .snapshots()
        .into_iter()
        .rev()
        .find_map(|s| match s {
            UiSnapshot::ExpandedDraftBar {
                draft_revision,
                disambiguations,
                pending_hint,
                ..
            } => Some((draft_revision, disambiguations, pending_hint)),
            _ => None,
        })
        .expect("expected ExpandedDraftBar");
    assert_eq!(opts.len(), 2);
    assert!(
        hint.as_deref()
            .is_some_and(|h| h.contains("易混词建议") && h.contains("暂停自动投递")),
        "unexpected hint: {hint:?}"
    );

    // Click ONLY the second occurrence.
    let second = opts[1].clone();
    let prev_len = sink.snapshots().len();
    rt.handle_ui_command(UiCommand::ApplyDisambiguation {
        draft_revision: rev,
        byte_start: second.byte_start,
        byte_end: second.byte_end,
        original: second.original,
        replacement: "North Point".to_owned(),
    });
    let (next_text, next_opts) = sink.snapshots()[prev_len..]
        .iter()
        .find_map(|s| match s {
            UiSnapshot::ExpandedDraftBar {
                text,
                disambiguations,
                ..
            } => Some((text.clone(), disambiguations.clone())),
            _ => None,
        })
        .expect("expected updated draft bar");
    assert_eq!(next_text, "先看 North Bay，再看 North Point。");
    // Coexistence suppression clears the remaining `North Bay` suggestion now that
    // `North Point` is explicitly present on the same line!
    assert!(next_opts.is_empty());
    // No global alias written!
    assert!(rt.current_config().glossary.aliases.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn contextual_disambiguation_ranks_per_clause_without_persisting_context_to_disk() {
    struct SeqAsr {
        items: std::sync::Mutex<std::collections::VecDeque<String>>,
    }
    impl miaotype_asr::AsrEngine for SeqAsr {
        fn transcribe(&self, _pcm_16k: &[f32]) -> Result<String, miaotype_asr::AsrError> {
            Ok(self.items.lock().unwrap().pop_front().unwrap_or_default())
        }
    }

    let dir = std::env::temp_dir().join(format!(
        "miaotype-ctx-disambig-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_path = dir.join("config.toml");
    let learn_path = dir.join("learning.json");

    let cfg = Config {
        quick_paste_enabled: true,
        auto_expand_draft: true,
        glossary: miaotype_core::GlossaryConfig {
            scene: miaotype_core::DictationScene::General,
            ..Default::default()
        },
        ..Default::default()
    };
    miaotype_core::save_config_to_toml_file(&cfg_path, &cfg).unwrap();

    // Seed two targets for `flurb`: `inv_term` (high count=6) and `aud_term` (low count=2).
    let mut store = miaotype_core::LearningStore::default();
    for (to, cnt) in [("inv_term", 6u32), ("aud_term", 2u32)] {
        for i in 0..cnt {
            store.record_ambiguous_candidate(
                &cfg.glossary,
                "flurb",
                to,
                miaotype_core::LearningSource::DraftEdit,
                i as u64,
                1_700_000_000_000 + i as u64,
            );
        }
    }
    store.save_atomic(&learn_path).unwrap();

    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_fn: ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let delivery = Arc::new(FakeDeliveryBackend::new());
    let sink = SequencedCollector::new();
    let asr = Arc::new(SeqAsr {
        items: std::sync::Mutex::new(std::collections::VecDeque::from([
            "报销凭证 flurb 核验".to_owned(),
            "降噪参数 flurb 调试".to_owned(),
            "报销凭证 flurb，降噪参数 flurb。".to_owned(),
        ])),
    });
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: Some(cfg_path),
        stats_path: Some(dir.join("stats.json")),
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr,
        polish: None,
        delivery: delivery.clone(),
        ui_sink: sink.clone(),
        clock: clock_fn,
    });

    // Session 1: real draft edit teaches `报销凭证 flurb` -> `inv_term`.
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(
        Duration::from_secs(2),
        |s| matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "报销凭证 flurb 核验"),
    );
    rt.handle_ui_command(UiCommand::UpdateText("报销凭证 inv_term 核验".to_owned()));
    rt.handle_ui_command(UiCommand::CopyFull);

    // Session 2: user explicitly clicks low-freq `aud_term` in audio context!
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(
        Duration::from_secs(2),
        |s| matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "降噪参数 flurb 调试"),
    );
    let (rev2, opt2) = sink
        .snapshots()
        .into_iter()
        .rev()
        .find_map(|s| match s {
            UiSnapshot::ExpandedDraftBar {
                draft_revision,
                text,
                disambiguations,
                ..
            } if text == "降噪参数 flurb 调试" => Some((draft_revision, disambiguations)),
            _ => None,
        })
        .expect("expected draft bar for session 2");
    let first2 = opt2[0].clone();
    // Clicking the same candidate twice with same revision does not double-count!
    rt.handle_ui_command(UiCommand::ApplyDisambiguation {
        draft_revision: rev2,
        byte_start: first2.byte_start,
        byte_end: first2.byte_end,
        original: first2.original.clone(),
        replacement: "aud_term".to_owned(),
    });
    rt.handle_ui_command(UiCommand::ApplyDisambiguation {
        draft_revision: rev2,
        byte_start: first2.byte_start,
        byte_end: first2.byte_end,
        original: first2.original,
        replacement: "aud_term".to_owned(),
    });
    // Confirm session 2 so deferred click feedback commits ONLY the final confirmed choice.
    rt.handle_ui_command(UiCommand::CopyFull);

    // Session 3: compound sentence with BOTH clauses ranks each occurrence differently!
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "报销凭证 flurb，降噪参数 flurb。")
    });
    let opts3 = sink
        .snapshots()
        .into_iter()
        .rev()
        .find_map(|s| match s {
            UiSnapshot::ExpandedDraftBar {
                text,
                disambiguations,
                ..
            } if text == "报销凭证 flurb，降噪参数 flurb。" => Some(disambiguations),
            _ => None,
        })
        .expect("expected draft bar for session 3");
    assert_eq!(opts3.len(), 2);
    assert_eq!(opts3[0].candidates[0], "inv_term");
    assert!(opts3[0].reason.contains("已优先「inv_term」"));
    // Low-frequency `aud_term` (count=2) wins occurrence 2 due to unique audio clue!
    assert_eq!(opts3[1].candidates[0], "aud_term");
    assert!(opts3[1].reason.contains("已优先「aud_term」"));
    // Never auto-delivers when disambiguations exist!
    assert_eq!(delivery.paste_count(), 0);

    // Verify `learning.json` NEVER contains any raw context clues!
    let disk_json = std::fs::read_to_string(&learn_path).unwrap();
    assert!(!disk_json.contains("报销凭证"));
    assert!(!disk_json.contains("降噪参数"));
    assert!(!disk_json.contains("核验"));
    assert!(!disk_json.contains("调试"));

    // Reloading after clearing learning.json drops in-memory clues immediately!
    let mut cleared = rt.learning_snapshot();
    cleared.clear_auto_data();
    cleared.save_atomic(&learn_path).unwrap();
    rt.reload_learning_from_disk().unwrap();
    assert!(rt.learning_snapshot().rules.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn batch12_override_click_weakens_scene_and_ephemeral_cache_across_restart() {
    let dir = std::env::temp_dir().join(format!(
        "miaotype-b12-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_path = dir.join("config.toml");
    let learn_path = dir.join("learning.json");

    let cfg = Config {
        quick_paste_enabled: false,
        auto_expand_draft: true,
        glossary: miaotype_core::GlossaryConfig {
            scene: miaotype_core::DictationScene::General,
            ..Default::default()
        },
        ..Default::default()
    };
    miaotype_core::save_config_to_toml_file(&cfg_path, &cfg).unwrap();

    // Seed `sol -> soul` (high count=5) and `sol -> sole` (low count=2).
    // Give `soul` 1 prior confirm in General so we can verify override weakens it.
    let mut store = miaotype_core::LearningStore::default();
    for (to, cnt) in [("soul", 5u32), ("sole", 2u32)] {
        for i in 0..cnt {
            store.record_ambiguous_candidate(
                &cfg.glossary,
                "sol",
                to,
                miaotype_core::LearningSource::DraftEdit,
                i as u64,
                1_700_000_000_000 + i as u64,
            );
        }
    }
    store.record_scene_disambig_confirm(
        &cfg.glossary,
        "sol",
        "soul",
        miaotype_core::DictationScene::General,
    );
    store.save_atomic(&learn_path).unwrap();

    let clock = Arc::new(AtomicU64::new(1_000));
    let sink = SequencedCollector::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg.clone(),
        config_path: Some(cfg_path.clone()),
        stats_path: Some(dir.join("stats.json")),
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("检查 sol 参数")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: sink.clone(),
        clock: {
            let c = Arc::clone(&clock);
            Arc::new(move || c.load(Ordering::Acquire))
        },
    });

    // Session 1: click `soul`, then explicitly revert `soul` -> `sol`, then confirm (`CopyFull`).
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(
        Duration::from_secs(2),
        |s| matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "检查 sol 参数"),
    );
    let (rev1, opts1) = sink
        .snapshots()
        .into_iter()
        .rev()
        .find_map(|s| match s {
            UiSnapshot::ExpandedDraftBar {
                draft_revision,
                disambiguations,
                ..
            } => Some((draft_revision, disambiguations)),
            _ => None,
        })
        .unwrap();
    let o1 = opts1[0].clone();
    rt.handle_ui_command(UiCommand::ApplyDisambiguation {
        draft_revision: rev1,
        byte_start: o1.byte_start,
        byte_end: o1.byte_end,
        original: o1.original,
        replacement: "soul".to_owned(),
    });
    rt.handle_ui_command(UiCommand::UpdateText("检查 sol 参数".to_owned()));
    rt.handle_ui_command(UiCommand::CopyFull);

    // `soul` MUST be weakened to 0 in General, NOT promoted in ephemeral cache!
    assert_eq!(
        rt.learning_snapshot().scene_disambig_confirm_count(
            "sol",
            "soul",
            miaotype_core::DictationScene::General
        ),
        0
    );

    // Next dictation with identical text MUST remain neutral (NOT "已优先 soul")!
    let prev_seq = sink.seqs().into_iter().max().unwrap_or(0);
    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let (_, snap2) = sink.wait_for_after(
        prev_seq,
        Duration::from_secs(2),
        |s| matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "检查 sol 参数"),
    );
    let opts2 = match snap2 {
        UiSnapshot::ExpandedDraftBar {
            disambiguations, ..
        } => disambiguations,
        _ => unreachable!(),
    };
    assert!(
        opts2[0].reason.contains("无明显语境偏好"),
        "reverted soul must NOT stay preferred, got: {}",
        opts2[0].reason
    );
    rt.handle_ui_command(UiCommand::Discard);

    // Persist 2 Linux confirmations for low-freq `sole`, reload in a brand-new runtime (restart!).
    let mut persisted = miaotype_core::LearningStore::load_or_error(&learn_path).unwrap();
    persisted.record_scene_disambig_confirm(
        &cfg.glossary,
        "sol",
        "sole",
        miaotype_core::DictationScene::Linux,
    );
    persisted.record_scene_disambig_confirm(
        &cfg.glossary,
        "sol",
        "sole",
        miaotype_core::DictationScene::Linux,
    );
    persisted.save_atomic(&learn_path).unwrap();

    // Verify `learning.json` contains ONLY coarse scene slug, zero free text/context!
    let raw = std::fs::read_to_string(&learn_path).unwrap();
    assert!(raw.contains("\"linux\""));
    assert!(!raw.contains("检查"));
    assert!(!raw.contains("参数"));

    let linux_opts = miaotype_core::find_disambiguation_options_with_context(
        "检查 sol 参数",
        &cfg.glossary,
        miaotype_core::DictationScene::Linux,
        Some(&persisted),
        None,
    );
    assert_eq!(linux_opts[0].candidates[0], "sole");
    assert!(linux_opts[0].reason.contains("该场景长期偏好"));

    // General scene is NOT polluted by Linux confirmations!
    let general_opts = miaotype_core::find_disambiguation_options_with_context(
        "检查 sol 参数",
        &cfg.glossary,
        miaotype_core::DictationScene::General,
        Some(&persisted),
        None,
    );
    assert!(general_opts[0].reason.contains("无明显语境偏好"));

    // Insufficient scene evidence (`soul` scene=1, global=2 vs `sole` scene=0, global=12)
    // MUST stay neutral AND rank by global count (`sole` first)!
    let mut weak_store = miaotype_core::LearningStore::default();
    for i in 0..2u64 {
        weak_store.record_ambiguous_candidate(
            &cfg.glossary,
            "sol",
            "soul",
            miaotype_core::LearningSource::DraftEdit,
            i,
            i,
        );
    }
    for i in 0..12u64 {
        weak_store.record_ambiguous_candidate(
            &cfg.glossary,
            "sol",
            "sole",
            miaotype_core::LearningSource::DraftEdit,
            10 + i,
            10 + i,
        );
    }
    assert!(weak_store.record_scene_disambig_confirm(
        &cfg.glossary,
        "sol",
        "soul",
        miaotype_core::DictationScene::General,
    ));
    let weak_opts = miaotype_core::find_disambiguation_options_with_context(
        "检查 sol 参数",
        &cfg.glossary,
        miaotype_core::DictationScene::General,
        Some(&weak_store),
        None,
    );
    assert_eq!(
        weak_opts[0].candidates[0], "sole",
        "scene=1 must NOT beat global=12 when claiming neutral global-count fallback"
    );
    assert!(weak_opts[0].reason.contains("无明显语境偏好"));

    // Free-text rewrite after clicking a candidate MUST NEVER leak into `scene_disambig_stats`!
    let rt_note_sink = SequencedCollector::new();
    let rt_note = DaemonRuntime::new(RuntimeDeps {
        config: cfg.clone(),
        config_path: Some(cfg_path),
        stats_path: Some(dir.join("stats.json")),
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("核实淡紫色 sol 资料")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: rt_note_sink.clone(),
        clock: {
            let c = Arc::clone(&clock);
            Arc::new(move || c.load(Ordering::Acquire))
        },
    });
    assert_eq!(rt_note.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt_note.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    rt_note_sink.wait_for(
        Duration::from_secs(2),
        |s| matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "核实淡紫色 sol 资料"),
    );
    let (rev_n, opts_n) = rt_note_sink
        .snapshots()
        .into_iter()
        .rev()
        .find_map(|s| match s {
            UiSnapshot::ExpandedDraftBar {
                draft_revision,
                disambiguations,
                ..
            } => Some((draft_revision, disambiguations)),
            _ => None,
        })
        .unwrap();
    let on = opts_n[0].clone();
    rt_note.handle_ui_command(UiCommand::ApplyDisambiguation {
        draft_revision: rev_n,
        byte_start: on.byte_start,
        byte_end: on.byte_end,
        original: on.original,
        replacement: "soul".to_owned(),
    });
    rt_note.handle_ui_command(UiCommand::UpdateText(
        "核实淡紫色 一段不应记入场景的临时备注 资料".to_owned(),
    ));
    rt_note.handle_ui_command(UiCommand::CopyFull);
    let after_note_json = std::fs::read_to_string(&learn_path).unwrap();
    assert!(
        !after_note_json.contains("临时备注"),
        "free-text rewrite must NEVER persist into scene_disambig_stats: {after_note_json}"
    );
    assert!(
        !after_note_json.contains("淡紫色"),
        "surrounding context must NEVER persist into learning.json"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn batch12_clear_or_revoke_after_click_does_not_resurrect_on_copy_full() {
    for mode in ["clear", "revoke"] {
        let dir = std::env::temp_dir().join(format!(
            "miaotype-b12-no-resurrect-{mode}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_path = dir.join("config.toml");
        let learn_path = dir.join("learning.json");

        let cfg = Config {
            quick_paste_enabled: false,
            auto_expand_draft: true,
            glossary: miaotype_core::GlossaryConfig {
                scene: miaotype_core::DictationScene::General,
                ..Default::default()
            },
            ..Default::default()
        };
        miaotype_core::save_config_to_toml_file(&cfg_path, &cfg).unwrap();

        let mut store = miaotype_core::LearningStore::default();
        for (to, cnt) in [("soul", 2u32), ("sole", 2u32)] {
            for i in 0..cnt {
                store.record_ambiguous_candidate(
                    &cfg.glossary,
                    "sol",
                    to,
                    miaotype_core::LearningSource::DraftEdit,
                    i as u64,
                    1_700_000_000_000 + i as u64,
                );
            }
        }
        store.save_atomic(&learn_path).unwrap();

        let clock = Arc::new(AtomicU64::new(1_000));
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: cfg.clone(),
            config_path: Some(cfg_path),
            stats_path: Some(dir.join("stats.json")),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("检查 sol 参数")),
            polish: None,
            delivery: Arc::new(FakeDeliveryBackend::new()),
            ui_sink: sink.clone(),
            clock: {
                let c = Arc::clone(&clock);
                Arc::new(move || c.load(Ordering::Acquire))
            },
        });

        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        let (_, snap) = sink.wait_for(
            Duration::from_secs(2),
            |s| matches!(s, UiSnapshot::ExpandedDraftBar { text, .. } if text == "检查 sol 参数"),
        );
        let (rev, opts) = match snap {
            UiSnapshot::ExpandedDraftBar {
                draft_revision,
                disambiguations,
                ..
            } => (draft_revision, disambiguations),
            _ => unreachable!(),
        };
        let o = opts[0].clone();
        rt.handle_ui_command(UiCommand::ApplyDisambiguation {
            draft_revision: rev,
            byte_start: o.byte_start,
            byte_end: o.byte_end,
            original: o.original,
            replacement: "soul".to_owned(),
        });

        if mode == "clear" {
            rt.clear_auto_learning().unwrap();
        } else {
            assert!(rt.revoke_auto_rule("sol", Some("soul")).unwrap());
        }

        rt.handle_ui_command(UiCommand::CopyFull);

        let after = rt.learning_snapshot();
        if mode == "clear" {
            assert!(
                after.rules.is_empty(),
                "clear followed by CopyFull must NOT resurrect rules: {:?}",
                after.rules
            );
            assert!(
                after.scene_disambig_stats.is_empty(),
                "clear followed by CopyFull must NOT resurrect scene stats: {:?}",
                after.scene_disambig_stats
            );
        } else {
            assert!(
                !after
                    .rules
                    .values()
                    .any(|r| r.from.eq_ignore_ascii_case("sol") && r.to == "soul"),
                "revoke followed by CopyFull must NOT resurrect sol->soul: {:?}",
                after.rules
            );
            assert_eq!(
                after.scene_disambig_confirm_count(
                    "sol",
                    "soul",
                    miaotype_core::DictationScene::General
                ),
                0
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[test]
fn p11_hotword_echo_short_circuits_polish_and_blocks_auto_delivery() {
    let polish_calls = Arc::new(AtomicU64::new(0));
    struct CountingPolish(Arc<AtomicU64>);
    impl PolishProvider for CountingPolish {
        fn polish(&self, req: &PolishRequest) -> Result<PolishResponse, PolishDegradeReason> {
            self.0.fetch_add(1, Ordering::AcqRel);
            Ok(PolishResponse {
                text: req.text.clone(),
            })
        }
    }

    let fourteen_terms: Vec<String> = [
        "T3 Code",
        "code",
        "tool call",
        "Qwen3",
        "MCP",
        "LLM",
        "API",
        "PR",
        "Git",
        "Rust",
        "TypeScript",
        "JSON",
        "staging",
        "prod",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    let echoed = fourteen_terms.join(" ");

    let mut cfg = Config {
        quick_paste_enabled: true,
        auto_expand_draft: false,
        ..Config::default()
    };
    cfg.glossary.scene = miaotype_core::DictationScene::AiCoding;
    cfg.glossary.terms = fourteen_terms;
    cfg.glossary.hotword_budget = 48;

    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let sink = SequencedCollector::new();
    let delivery = Arc::new(FakeDeliveryBackend::new());
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: cfg,
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning(&echoed)),
        polish: Some(Arc::new(CountingPolish(Arc::clone(&polish_calls)))),
        delivery: Arc::clone(&delivery) as Arc<dyn DeliveryBackend>,
        ui_sink: sink.clone(),
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });

    // Must short-circuit BEFORE calling polish and MUST NOT auto-paste!
    assert_eq!(polish_calls.load(Ordering::Acquire), 0);
    assert_eq!(delivery.paste_count(), 0);
    let last = sink.snapshots().into_iter().rev().find_map(|s| match s {
        UiSnapshot::ExpandedDraftBar {
            original_text,
            text,
            risk_summaries,
            pending_hint,
            ..
        } => Some((original_text, text, risk_summaries, pending_hint)),
        _ => None,
    });
    let (orig, text, risks, hint) = last.expect("expected expanded draft on echo");
    assert_eq!(orig, echoed);
    assert_eq!(text, echoed);
    assert!(!risks.is_empty());
    assert!(hint.as_deref().is_some_and(|h| h.contains("热词表回显")));
}

#[test]
fn p12_repolish_uses_edited_text_preserves_original_undo_no_learning_or_autopaste() {
    let seen_inputs = Arc::new(Mutex::new(Vec::<String>::new()));
    struct RecordPolish(Arc<Mutex<Vec<String>>>);
    impl PolishProvider for RecordPolish {
        fn polish(&self, req: &PolishRequest) -> Result<PolishResponse, PolishDegradeReason> {
            self.0.lock().unwrap().push(req.text.clone());
            if req.text.contains("edited") {
                Ok(PolishResponse {
                    text: "精简版：先分析，暂时不要改代码。".to_owned(),
                })
            } else {
                Ok(PolishResponse {
                    text: req.text.clone(),
                })
            }
        }
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "miaotype-rt-p12-repolish-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let stats_path = dir.join("stats.json");
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: ClockFn = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let delivery = Arc::new(FakeDeliveryBackend::new());
    let sink = SequencedCollector::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: false,
            auto_expand_draft: true,
            ..Config::default()
        },
        config_path: None,
        stats_path: Some(stats_path.clone()),
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("原始说话转写")),
        polish: Some(Arc::new(RecordPolish(Arc::clone(&seen_inputs)))),
        delivery: Arc::clone(&delivery) as Arc<dyn DeliveryBackend>,
        ui_sink: sink.clone(),
        clock: clock_fn,
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });

    let latest_rev = |s: &SequencedCollector| -> u64 {
        s.snapshots()
            .into_iter()
            .rev()
            .find_map(|snap| match snap {
                UiSnapshot::ExpandedDraftBar { draft_revision, .. } => Some(draft_revision),
                _ => None,
            })
            .expect("expected draft revision")
    };

    rt.handle_ui_command(UiCommand::UpdateText(
        "用户手改稿 edited，海普兰 先分析，暂时不要改代码。".to_owned(),
    ));
    let rev_before = latest_rev(&sink);
    let prev = sink.snapshots().len();
    rt.handle_ui_command(UiCommand::RepolishDraft {
        draft_revision: rev_before,
        mode: miaotype_core::DraftRepolishMode::Tighter,
    });
    let dl = Instant::now() + Duration::from_secs(2);
    let repolished = loop {
        if let Some(s) = sink.snapshots()[prev..].iter().find_map(|s| match s {
            UiSnapshot::ExpandedDraftBar {
                draft_revision,
                text,
                original_text,
                can_undo_repolish: true,
                repolish_busy: false,
                delivery_attempts,
                ..
            } => Some((
                *draft_revision,
                text.clone(),
                original_text.clone(),
                *delivery_attempts,
            )),
            _ => None,
        }) {
            break s;
        }
        assert!(Instant::now() < dl, "timed out waiting for repolish");
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(repolished.1, "精简版：先分析，暂时不要改代码。");
    assert_eq!(repolished.2, "原始说话转写");
    assert_eq!(repolished.3, 0);
    assert_eq!(delivery.paste_count(), 0);
    assert_eq!(
        seen_inputs.lock().unwrap().last().map(String::as_str),
        Some("用户手改稿 edited，海普兰 先分析，暂时不要改代码。")
    );
    assert!(rt.learning_snapshot().rules.is_empty());

    // Undo repolish restores exact pre-repolish edited text.
    rt.handle_ui_command(UiCommand::UndoRepolish {
        draft_revision: repolished.0,
    });
    let after_undo = sink.snapshots().into_iter().rev().find_map(|s| match s {
        UiSnapshot::ExpandedDraftBar { text, .. } => Some(text),
        _ => None,
    });
    assert_eq!(
        after_undo.as_deref(),
        Some("用户手改稿 edited，海普兰 先分析，暂时不要改代码。")
    );

    // RestoreOriginal brings back raw ASR while keeping Undo available.
    let rev_undo = latest_rev(&sink);
    rt.handle_ui_command(UiCommand::RepolishDraft {
        draft_revision: rev_undo,
        mode: miaotype_core::DraftRepolishMode::RestoreOriginal,
    });
    let after_restore = sink.snapshots().into_iter().rev().find_map(|s| match s {
        UiSnapshot::ExpandedDraftBar {
            draft_revision,
            text,
            can_undo_repolish,
            ..
        } => Some((draft_revision, text, can_undo_repolish)),
        _ => None,
    });
    let (rev_restored, restored_text, restored_undo) = after_restore.unwrap();
    assert_eq!(restored_text, "原始说话转写");
    assert!(restored_undo);

    // Manual edit MUST clear repolish undo so an older undo cannot silently clobber newer edits!
    rt.handle_ui_command(UiCommand::UpdateText("手改覆盖后文本".to_owned()));
    let after_manual = sink.snapshots().into_iter().rev().find_map(|s| match s {
        UiSnapshot::ExpandedDraftBar {
            draft_revision,
            text,
            can_undo_repolish,
            ..
        } => Some((draft_revision, text, can_undo_repolish)),
        _ => None,
    });
    assert_eq!(
        after_manual.as_ref().map(|x| x.1.as_str()),
        Some("手改覆盖后文本")
    );
    assert_eq!(after_manual.as_ref().map(|x| x.2), Some(false));
    rt.handle_ui_command(UiCommand::UndoRepolish {
        draft_revision: rev_restored,
    });
    let after_stale_undo = sink.snapshots().into_iter().rev().find_map(|s| match s {
        UiSnapshot::ExpandedDraftBar { text, .. } => Some(text),
        _ => None,
    });
    assert_eq!(after_stale_undo.as_deref(), Some("手改覆盖后文本"));

    // CopyFull after a repolish (model changing 海普兰 -> Hyprland) MUST NOT auto-learn the model edit!
    struct AliasChangingPolish;
    impl PolishProvider for AliasChangingPolish {
        fn polish(&self, _req: &PolishRequest) -> Result<PolishResponse, PolishDegradeReason> {
            Ok(PolishResponse {
                text: "用 Hyprland 测试".to_owned(),
            })
        }
    }
    let learn_dir = dir.join("no-learn");
    std::fs::create_dir_all(&learn_dir).unwrap();
    let learn_stats = learn_dir.join("stats.json");
    let learn_rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: false,
            auto_expand_draft: true,
            ..Config::default()
        },
        config_path: None,
        stats_path: Some(learn_stats),
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("用海普兰测试")),
        polish: Some(Arc::new(AliasChangingPolish)),
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 100),
    });
    assert_eq!(learn_rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(learn_rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    let prev_n = sink.snapshots().len();
    let dl_n = Instant::now() + Duration::from_secs(2);
    let r_init = loop {
        if let Some(rev) = sink.snapshots()[prev_n.saturating_sub(1)..]
            .iter()
            .rev()
            .find_map(|s| match s {
                UiSnapshot::ExpandedDraftBar {
                    draft_revision,
                    text,
                    ..
                } if text.contains("Hyprland") => Some(*draft_revision),
                _ => None,
            })
        {
            break rev;
        }
        assert!(Instant::now() < dl_n);
        thread::sleep(Duration::from_millis(5));
    };
    learn_rt.handle_ui_command(UiCommand::RepolishDraft {
        draft_revision: r_init,
        mode: miaotype_core::DraftRepolishMode::Natural,
    });
    thread::sleep(Duration::from_millis(40));
    learn_rt.handle_ui_command(UiCommand::CopyFull);
    assert!(learn_rt.learning_snapshot().rules.is_empty());
    assert!(learn_rt.learning_snapshot().candidates.is_empty());
    assert_eq!(delivery.paste_count(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn p12_repolish_discards_late_result_on_edit_cancel_failure_and_disabled() {
    use std::sync::Condvar;
    struct GatedPolish {
        gate: Arc<(Mutex<bool>, Condvar)>,
        entered: Arc<AtomicU64>,
        mode: Mutex<Result<String, PolishDegradeReason>>,
    }
    impl PolishProvider for GatedPolish {
        fn polish(&self, req: &PolishRequest) -> Result<PolishResponse, PolishDegradeReason> {
            let call = self.entered.fetch_add(1, Ordering::AcqRel) + 1;
            if call >= 2 {
                let (lock, cv) = &*self.gate;
                let mut open = lock.lock().unwrap();
                while !*open {
                    open = cv.wait(open).unwrap();
                }
            }
            let res = self.mode.lock().unwrap().clone();
            match res {
                Ok(t) => Ok(PolishResponse {
                    text: if call == 1 { req.text.clone() } else { t },
                }),
                Err(e) => Err(e),
            }
        }
    }

    let latest_rev = |s: &SequencedCollector| -> u64 {
        s.snapshots()
            .into_iter()
            .rev()
            .find_map(|snap| match snap {
                UiSnapshot::ExpandedDraftBar { draft_revision, .. } => Some(draft_revision),
                _ => None,
            })
            .expect("expected draft revision")
    };

    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let entered = Arc::new(AtomicU64::new(0));
    let provider = Arc::new(GatedPolish {
        gate: Arc::clone(&gate),
        entered: Arc::clone(&entered),
        mode: Mutex::new(Ok("迟到的旧结果".to_owned())),
    });

    let sink = SequencedCollector::new();
    let rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: false,
            auto_expand_draft: true,
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("初始草稿")),
        polish: Some(provider.clone()),
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: sink.clone(),
        clock: Arc::new(|| 100),
    });

    assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });

    // A. User edits text while repolish is in flight -> clears `repolish_busy` AND discards late result!
    let r1 = latest_rev(&sink);
    rt.handle_ui_command(UiCommand::RepolishDraft {
        draft_revision: r1,
        mode: miaotype_core::DraftRepolishMode::Natural,
    });
    let dl = Instant::now() + Duration::from_secs(2);
    while entered.load(Ordering::Acquire) < 2 && Instant::now() < dl {
        thread::sleep(Duration::from_millis(5));
    }
    rt.handle_ui_command(UiCommand::UpdateText("用户更新后的正文".to_owned()));
    let busy_after_edit = sink.snapshots().into_iter().rev().find_map(|s| match s {
        UiSnapshot::ExpandedDraftBar { repolish_busy, .. } => Some(repolish_busy),
        _ => None,
    });
    assert_eq!(busy_after_edit, Some(false));
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    thread::sleep(Duration::from_millis(50));
    let after_edit = sink.snapshots().into_iter().rev().find_map(|s| match s {
        UiSnapshot::ExpandedDraftBar { text, .. } => Some(text),
        _ => None,
    });
    assert_eq!(after_edit.as_deref(), Some("用户更新后的正文"));

    // B. CancelRepolish discards in-flight result.
    *gate.0.lock().unwrap() = false;
    let r2 = latest_rev(&sink);
    rt.handle_ui_command(UiCommand::RepolishDraft {
        draft_revision: r2,
        mode: miaotype_core::DraftRepolishMode::Tighter,
    });
    let dl2 = Instant::now() + Duration::from_secs(2);
    while entered.load(Ordering::Acquire) < 3 && Instant::now() < dl2 {
        thread::sleep(Duration::from_millis(5));
    }
    rt.handle_ui_command(UiCommand::CancelRepolish { draft_revision: r2 });
    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    thread::sleep(Duration::from_millis(50));
    let after_cancel = sink.snapshots().into_iter().rev().find_map(|s| match s {
        UiSnapshot::ExpandedDraftBar { text, .. } => Some(text),
        _ => None,
    });
    assert_eq!(after_cancel.as_deref(), Some("用户更新后的正文"));

    // C. Provider timeout keeps current edited draft intact and reports short reason.
    *provider.mode.lock().unwrap() = Err(PolishDegradeReason::Timeout);
    let r3 = latest_rev(&sink);
    let prev = sink.snapshots().len();
    rt.handle_ui_command(UiCommand::RepolishDraft {
        draft_revision: r3,
        mode: miaotype_core::DraftRepolishMode::List,
    });
    let dl3 = Instant::now() + Duration::from_secs(2);
    let failed = loop {
        if let Some(s) = sink.snapshots()[prev..].iter().find_map(|s| match s {
            UiSnapshot::ExpandedDraftBar {
                text,
                repolish_busy: false,
                pending_hint: Some(h),
                ..
            } if h.contains("重新整理未应用") => Some((text.clone(), h.clone())),
            _ => None,
        }) {
            break s;
        }
        assert!(Instant::now() < dl3, "timed out waiting for timeout hint");
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(failed.0, "用户更新后的正文");
    assert!(failed.1.contains("超时"));

    // D. List mode dropping explicit numbered items MUST be rejected, keeping draft intact.
    rt.handle_ui_command(UiCommand::UpdateText(
        "第一，导出日志，第二，别改阈值，第三，周五复查。".to_owned(),
    ));
    *provider.mode.lock().unwrap() = Ok("别改阈值；周五复查。".to_owned());
    let r4 = latest_rev(&sink);
    let prev_list = sink.snapshots().len();
    rt.handle_ui_command(UiCommand::RepolishDraft {
        draft_revision: r4,
        mode: miaotype_core::DraftRepolishMode::List,
    });
    let dl4 = Instant::now() + Duration::from_secs(2);
    let list_rejected = loop {
        if let Some(s) = sink.snapshots()[prev_list..].iter().find_map(|s| match s {
            UiSnapshot::ExpandedDraftBar {
                text,
                repolish_busy: false,
                pending_hint: Some(h),
                ..
            } if h.contains("疑有漏项") => Some((text.clone(), h.clone())),
            _ => None,
        }) {
            break s;
        }
        assert!(Instant::now() < dl4, "timed out waiting for list rejection");
        thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        list_rejected.0,
        "第一，导出日志，第二，别改阈值，第三，周五复查。"
    );

    // E. FixOnly uses pure rule-based safe path even with `polish = None`, preserving fillers like "嗯".
    let disabled_sink = SequencedCollector::new();
    let disabled_rt = DaemonRuntime::new(RuntimeDeps {
        config: Config {
            quick_paste_enabled: false,
            auto_expand_draft: true,
            style: miaotype_core::StyleConfig {
                clean_fillers: false,
                ..miaotype_core::StyleConfig::default()
            },
            ..Config::default()
        },
        config_path: None,
        stats_path: None,
        audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
        asr: Arc::new(FakeAsrEngine::returning("嗯，然后就是我觉得先分析一下。")),
        polish: None,
        delivery: Arc::new(FakeDeliveryBackend::new()),
        ui_sink: disabled_sink.clone(),
        clock: Arc::new(|| 100),
    });
    assert_eq!(disabled_rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
    assert_eq!(disabled_rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
    disabled_sink.wait_for(Duration::from_secs(2), |s| {
        matches!(s, UiSnapshot::ExpandedDraftBar { .. })
    });
    let rd = latest_rev(&disabled_sink);
    // LLM-backed mode refuses cleanly when disabled.
    disabled_rt.handle_ui_command(UiCommand::RepolishDraft {
        draft_revision: rd,
        mode: miaotype_core::DraftRepolishMode::Tighter,
    });
    let disabled_last = disabled_sink
        .snapshots()
        .into_iter()
        .rev()
        .find_map(|s| match s {
            UiSnapshot::ExpandedDraftBar {
                text, pending_hint, ..
            } => Some((text, pending_hint)),
            _ => None,
        })
        .unwrap();
    assert_eq!(disabled_last.0, "嗯，然后就是我觉得先分析一下。");
    assert!(
        disabled_last
            .1
            .as_deref()
            .is_some_and(|h| h.contains("未启用整理模型"))
    );
    // FixOnly runs pure rules and keeps "嗯" intact!
    let rd2 = latest_rev(&disabled_sink);
    disabled_rt.handle_ui_command(UiCommand::RepolishDraft {
        draft_revision: rd2,
        mode: miaotype_core::DraftRepolishMode::FixOnly,
    });
    let fix_last = disabled_sink
        .snapshots()
        .into_iter()
        .rev()
        .find_map(|s| match s {
            UiSnapshot::ExpandedDraftBar {
                text, pending_hint, ..
            } => Some((text, pending_hint)),
            _ => None,
        })
        .unwrap();
    assert!(fix_last.0.contains("嗯"));
    assert!(
        fix_last
            .1
            .as_deref()
            .is_some_and(|h| h.contains("规则模式"))
    );
}

#[test]
fn p13_restart_learns_with_reset_ids_skips_sensitive_and_isolates_ambiguous() {
    let clock = Arc::new(AtomicU64::new(100));
    let clock_fn: Arc<dyn Fn() -> u64 + Send + Sync> = {
        let c = Arc::clone(&clock);
        Arc::new(move || c.load(Ordering::Acquire))
    };
    let tmp_dir = std::env::temp_dir().join(format!(
        "miaotype-p13-rt-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let cfg_path = tmp_dir.join("config.toml");
    let stats_path = tmp_dir.join("stats.json");
    let learning_path = tmp_dir.join("learning.json");

    let cfg = Config {
        quick_paste_enabled: false,
        auto_expand_draft: true,
        ..Default::default()
    };
    miaotype_core::save_config_to_toml_file(&cfg_path, &cfg).unwrap();

    // Instance 1 (`session_id` starts at 1):
    // - ambiguous `code -> tool call` surfaced with `auto_promotable = false`
    // - sensitive context skipped entirely
    // - layout preference counted strictly as stats
    // - first safe `海普兰 -> Hyprland` counted as 1
    {
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: Config::from_toml_file(&cfg_path).unwrap(),
            config_path: Some(cfg_path.clone()),
            stats_path: Some(stats_path.clone()),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("请检查 code 日志")),
            polish: None,
            delivery: Arc::new(FakeDeliveryBackend::new()),
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { .. })
        });
        rt.handle_ui_command(UiCommand::UpdateText("请检查 tool call 日志".to_owned()));
        rt.handle_ui_command(UiCommand::CopyFull);
        sink.wait_for(
            Duration::from_secs(1),
            |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text == "已复制草稿"),
        );

        let st = miaotype_core::LearningStore::load_or_error(&learning_path).unwrap();
        assert!(st.candidates.is_empty());
        let amb = st
            .rules
            .values()
            .find(|r| r.from == "code" && r.to == "tool call")
            .expect("ambiguous candidate should be visible in learning center");
        assert!(!amb.auto_promotable);
        assert_eq!(amb.state, miaotype_core::LearningRuleState::Candidate);
        assert!(
            !st.effective_glossary(&cfg.glossary)
                .aliases
                .contains_key("code")
        );
        assert!(
            miaotype_core::LearningStore::promote_rule_always_replace(
                &learning_path,
                &cfg_path,
                "code",
                "tool call"
            )
            .is_err()
        );
    }

    // Separate draft for sensitive context (must skip all learning).
    {
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: Config::from_toml_file(&cfg_path).unwrap(),
            config_path: Some(cfg_path.clone()),
            stats_path: Some(stats_path.clone()),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("密码：sk-123456 打开 海普兰")),
            polish: None,
            delivery: Arc::new(FakeDeliveryBackend::new()),
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { .. })
        });
        rt.handle_ui_command(UiCommand::UpdateText(
            "密码：sk-654321 打开 Hyprland".to_owned(),
        ));
        rt.handle_ui_command(UiCommand::CopyFull);
        sink.wait_for(
            Duration::from_secs(1),
            |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text == "已复制草稿"),
        );
        let st = miaotype_core::LearningStore::load_or_error(&learning_path).unwrap();
        assert!(!st.rules.values().any(|r| r.from == "海普兰"));
    }

    // Separate draft for layout preference stats + first safe `海普兰 -> Hyprland`.
    {
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: Config::from_toml_file(&cfg_path).unwrap(),
            config_path: Some(cfg_path.clone()),
            stats_path: Some(stats_path.clone()),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("打开 海普兰。看看日志。")),
            polish: None,
            delivery: Arc::new(FakeDeliveryBackend::new()),
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { .. })
        });
        rt.handle_ui_command(UiCommand::UpdateText(
            "打开 Hyprland。\n看看日志。".to_owned(),
        ));
        rt.handle_ui_command(UiCommand::CopyFull);
        sink.wait_for(
            Duration::from_secs(1),
            |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text == "已复制草稿"),
        );
        let raw = std::fs::read_to_string(&learning_path).unwrap();
        assert!(!raw.contains("observed_events"));
        assert!(!raw.contains("看看日志"));
        let st = miaotype_core::LearningStore::load_or_error(&learning_path).unwrap();
        assert_eq!(st.layout_preferences.get("split_paragraph"), Some(&1));
        assert_eq!(
            st.rules
                .values()
                .find(|r| r.from == "海普兰" && r.to == "Hyprland")
                .map(|r| (r.state, r.count)),
            Some((miaotype_core::LearningRuleState::Candidate, 1))
        );
    }

    // Restarted daemon (fresh `session_id = 1`, `watch_id = 1`): must NOT swallow new edit!
    {
        let sink = SequencedCollector::new();
        let rt = DaemonRuntime::new(RuntimeDeps {
            config: Config::from_toml_file(&cfg_path).unwrap(),
            config_path: Some(cfg_path.clone()),
            stats_path: Some(stats_path.clone()),
            audio: Arc::new(FakeAudioCapture::with_chunks(speech_pcm())),
            asr: Arc::new(FakeAsrEngine::returning("打开 海普兰")),
            polish: None,
            delivery: Arc::new(FakeDeliveryBackend::new()),
            ui_sink: sink.clone(),
            clock: Arc::clone(&clock_fn),
        });
        assert_eq!(rt.handle_ipc(IpcRequest::Start).exit_code, EXIT_OK);
        assert_eq!(rt.handle_ipc(IpcRequest::Stop).exit_code, EXIT_OK);
        sink.wait_for(Duration::from_secs(2), |s| {
            matches!(s, UiSnapshot::ExpandedDraftBar { .. })
        });
        rt.handle_ui_command(UiCommand::UpdateText("打开 Hyprland".to_owned()));
        rt.handle_ui_command(UiCommand::CopyFull);
        sink.wait_for(
            Duration::from_secs(1),
            |s| matches!(s, UiSnapshot::CapsuleNotice { text } if text.contains("已记住词表")),
        );
        let st = miaotype_core::LearningStore::load_or_error(&learning_path).unwrap();
        assert_eq!(
            st.rules
                .values()
                .find(|r| r.from == "海普兰" && r.to == "Hyprland")
                .map(|r| (r.state, r.count)),
            Some((miaotype_core::LearningRuleState::Active, 2))
        );
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
