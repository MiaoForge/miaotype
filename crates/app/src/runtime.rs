//! Headless daemon runtime orchestrator and Unix Domain Socket IPC server.
//!
//! Strictly decoupled from GTK4 so the entire recording -> ASR -> polish -> risk
//! -> delivery / pending draft lifecycle can be integration-tested offline.

use std::fmt;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::mpris::{MprisController, NoopMprisController, PausedPlayer};
use miaotype_asr::AsrEngine;
use miaotype_audio::{
    AudioCapture, AudioError, AudioEvent, CaptureHandle, SilenceConfig, analyze_and_trim_audio,
};
use miaotype_core::{
    Action, BlockedReason, Config, DeliveryPlan, Draft, Event, Notice, OpenAiCompatibleProvider,
    PolishProvider, RiskAssessment, SessionError, SessionId, SessionPhase, SessionStateMachine,
    StateMachineConfig, UsageStats, build_draft_edit_prompt, build_quick_ask_prompt,
    build_selection_command_prompt, extract_learned_alias, run_pipeline_with_options,
    sanitize_polish_output, save_config_to_toml_file, today_local_date_string,
    upsert_glossary_in_toml_file,
};
use miaotype_delivery::{DeliveryBackend, WindowRef};
use miaotype_ipc::{IpcRequest, IpcResponse};

const NOTICE_DURATION_MS: u64 = 2_200;
const DISPATCHED_CAPSULE_DURATION_MS: u64 = 4_000;
const POST_PASTE_WATCH_MS: u64 = 10_000;
const LEARN_SUGGESTION_DURATION_MS: u64 = 6_000;
const PREPARING_TIMEOUT_MS: u64 = 5_000;
const DELAYED_PASTE_FOCUS_MS: u64 = 90;
const ACCEPT_POLL_MS: u64 = 50;

/// Typed view state pushed from [`DaemonRuntime`] to the UI layer.
#[derive(Clone, PartialEq)]
pub enum UiSnapshot {
    Hidden,
    CapsuleRecording {
        elapsed_secs: u64,
        rms: f32,
        mode_label: Option<String>,
    },
    CapsuleProcessing,
    CapsuleDispatched {
        remaining_ttl_secs: u64,
    },
    /// Floating non-focus-stealing suggestion emitted after a 10s post-paste copy edit.
    CapsuleLearnSuggestion {
        from: String,
        to: String,
    },
    /// Strictly hides draft text until the user explicitly expands it.
    CapsulePending {
        remaining_ttl_secs: u64,
        risk_flagged: bool,
    },
    ExpandedDraftBar {
        text: String,
        original_text: String,
        showing_original: bool,
        risk_summaries: Vec<String>,
        pending_hint: Option<String>,
        suggested_alias: Option<(String, String)>,
        remaining_ttl_secs: u64,
        editing: bool,
        delivery_attempts: u8,
    },
    CapsuleNotice {
        text: String,
    },
}

impl fmt::Debug for UiSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hidden => f.write_str("Hidden"),
            Self::CapsuleRecording {
                elapsed_secs,
                rms,
                mode_label,
            } => f
                .debug_struct("CapsuleRecording")
                .field("elapsed_secs", elapsed_secs)
                .field("rms", rms)
                .field("has_mode_label", &mode_label.is_some())
                .finish(),
            Self::CapsuleProcessing => f.write_str("CapsuleProcessing"),
            Self::CapsuleDispatched { remaining_ttl_secs } => f
                .debug_struct("CapsuleDispatched")
                .field("remaining_ttl_secs", remaining_ttl_secs)
                .finish(),
            Self::CapsuleLearnSuggestion { from, to } => f
                .debug_struct("CapsuleLearnSuggestion")
                .field("from_chars", &from.chars().count())
                .field("to_chars", &to.chars().count())
                .finish(),
            Self::CapsulePending {
                remaining_ttl_secs,
                risk_flagged,
            } => f
                .debug_struct("CapsulePending")
                .field("remaining_ttl_secs", remaining_ttl_secs)
                .field("risk_flagged", risk_flagged)
                .finish(),
            Self::ExpandedDraftBar {
                text,
                original_text,
                showing_original,
                risk_summaries,
                pending_hint,
                suggested_alias,
                remaining_ttl_secs,
                editing,
                delivery_attempts,
            } => f
                .debug_struct("ExpandedDraftBar")
                .field("text_chars", &text.chars().count())
                .field("original_chars", &original_text.chars().count())
                .field("showing_original", showing_original)
                .field("risk_count", &risk_summaries.len())
                .field("has_pending_hint", &pending_hint.is_some())
                .field("has_suggested_alias", &suggested_alias.is_some())
                .field("remaining_ttl_secs", remaining_ttl_secs)
                .field("editing", editing)
                .field("delivery_attempts", delivery_attempts)
                .finish(),
            Self::CapsuleNotice { text } => f
                .debug_struct("CapsuleNotice")
                .field("text_chars", &text.chars().count())
                .finish(),
        }
    }
}

/// Sink receiving typed UI snapshots from the runtime (GTK4 bridge or headless test collector).
pub trait UiSink: Send + Sync {
    fn send(&self, snapshot: UiSnapshot);
}

/// No-op UI sink for pure headless daemon runs.
#[derive(Debug, Default)]
pub struct NoopUiSink;

impl UiSink for NoopUiSink {
    fn send(&self, _snapshot: UiSnapshot) {}
}

/// User actions sent from the UI back into [`DaemonRuntime`].
#[derive(Clone, PartialEq, Eq)]
pub enum UiCommand {
    Cancel,
    Show,
    /// Hide the expanded draft bar so the user can return to the target window and
    /// run `miaotype paste` (never sends Ctrl+V while the draft bar holds focus).
    CollapseForPaste,
    /// Hide the draft bar immediately, wait ~90ms for compositor focus to return to the
    /// previous window, then re-verify preconditions and attempt a single paste.
    RequestDelayedPaste,
    Discard,
    ToggleView,
    SetEditing(bool),
    UpdateText(String),
    CopySelection,
    CopyFull,
    LearnAlias {
        from: String,
        to: String,
    },
    DismissLearnSuggestion,
    ToggleDraftVoiceEdit,
    SensitiveOrLock,
}

#[derive(Clone)]
struct SavedBaseDraft {
    draft: Draft,
    start_window: Option<WindowRef>,
    custom_hint: Option<String>,
    is_quick_ask: bool,
    initial_candidate: Option<String>,
}

#[derive(Clone)]
enum CommandContext {
    Selection { selected_text: String },
    QuickAsk,
    DraftEdit(SavedBaseDraft),
}

impl CommandContext {
    fn mode_label(&self) -> &'static str {
        match self {
            Self::Selection { .. } => "划词指令",
            Self::QuickAsk => "本地快问",
            Self::DraftEdit(_) => "追说修改",
        }
    }
}

struct PostPasteWatch {
    pasted_text: String,
    baseline_clipboard: Option<String>,
    expires_at_ms: u64,
    tick_counter: u8,
}

/// Monotonic millisecond clock seam for deterministic tests.
pub type ClockFn = Arc<dyn Fn() -> u64 + Send + Sync>;

pub fn default_monotonic_clock() -> ClockFn {
    let origin = Instant::now();
    Arc::new(move || origin.elapsed().as_millis() as u64)
}

/// Dependencies bundled to construct a [`DaemonRuntime`].
pub struct RuntimeDeps {
    pub config: Config,
    pub config_path: Option<PathBuf>,
    pub stats_path: Option<PathBuf>,
    pub audio: Arc<dyn AudioCapture>,
    pub asr: Arc<dyn AsrEngine>,
    pub polish: Option<Arc<dyn PolishProvider>>,
    pub delivery: Arc<dyn DeliveryBackend>,
    pub ui_sink: Arc<dyn UiSink>,
    pub clock: ClockFn,
}

struct RuntimeInner {
    config: Config,
    config_path: Option<PathBuf>,
    stats_path: Option<PathBuf>,
    stats: UsageStats,
    polish: Option<Arc<dyn PolishProvider>>,
    state_machine: SessionStateMachine,
    active_capture: Option<(SessionId, CaptureHandle)>,
    active_command: Option<(SessionId, CommandContext)>,
    mpris_paused_players: Vec<PausedPlayer>,
    preparing_started_at: Option<(SessionId, u64)>,
    start_window: Option<WindowRef>,
    expanded: bool,
    draft_initial_candidate: Option<String>,
    draft_custom_hint: Option<String>,
    draft_is_quick_ask: bool,
    post_paste_watch: Option<PostPasteWatch>,
    learn_suggestion: Option<(String, String, u64)>,
    transient_notice: Option<(String, u64)>,
    /// Auto-hide deadline for the green `CapsuleDispatched` pill (shorter than 60s `recent_draft` TTL).
    dispatched_capsule_until_ms: Option<u64>,
}

/// Thread-safe runtime orchestrator driving `SessionStateMachine`, backends, IPC, and UI.
#[derive(Clone)]
pub struct DaemonRuntime {
    inner: Arc<Mutex<RuntimeInner>>,
    audio: Arc<dyn AudioCapture>,
    asr: Arc<dyn AsrEngine>,
    delivery: Arc<dyn DeliveryBackend>,
    mpris: Arc<dyn MprisController>,
    ui_sink: Arc<dyn UiSink>,
    clock: ClockFn,
    live_rms_bits: Arc<AtomicU32>,
    open_settings_requested: Arc<AtomicBool>,
    session_locked: Arc<AtomicBool>,
}

impl DaemonRuntime {
    pub fn new(deps: RuntimeDeps) -> Self {
        let sm_cfg = StateMachineConfig {
            recording_max_ms: deps.config.recording_max_secs.saturating_mul(1_000),
            draft_ttl_ms: deps.config.draft_ttl_secs.saturating_mul(1_000),
        };
        let stats = deps
            .stats_path
            .as_deref()
            .and_then(|p| UsageStats::load_from_file(p).ok())
            .unwrap_or_default();
        Self {
            inner: Arc::new(Mutex::new(RuntimeInner {
                config: deps.config,
                config_path: deps.config_path,
                stats_path: deps.stats_path,
                stats,
                polish: deps.polish,
                state_machine: SessionStateMachine::new(sm_cfg),
                active_capture: None,
                active_command: None,
                mpris_paused_players: Vec::new(),
                preparing_started_at: None,
                start_window: None,
                expanded: false,
                draft_initial_candidate: None,
                draft_custom_hint: None,
                draft_is_quick_ask: false,
                post_paste_watch: None,
                learn_suggestion: None,
                transient_notice: None,
                dispatched_capsule_until_ms: None,
            })),
            audio: deps.audio,
            asr: deps.asr,
            delivery: deps.delivery,
            mpris: Arc::new(NoopMprisController),
            ui_sink: deps.ui_sink,
            clock: deps.clock,
            live_rms_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            open_settings_requested: Arc::new(AtomicBool::new(false)),
            session_locked: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Attach a custom [`MprisController`] (defaults to [`NoopMprisController`]).
    pub fn with_mpris(mut self, mpris: Arc<dyn MprisController>) -> Self {
        self.mpris = mpris;
        self
    }

    /// Share the lock-free session-locked flag updated by the logind watcher.
    pub fn session_locked_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.session_locked)
    }

    fn resume_mpris_async(&self) {
        let players = {
            let mut inner = self.inner.lock().unwrap();
            std::mem::take(&mut inner.mpris_paused_players)
        };
        if !players.is_empty() {
            let mpris = Arc::clone(&self.mpris);
            let _ = thread::Builder::new()
                .name("miaotype-mpris-resume".to_owned())
                .spawn(move || {
                    mpris.resume_paused(&players);
                });
        }
    }

    /// Share the lock-free flag raised by [`IpcRequest::OpenSettings`].
    pub fn open_settings_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.open_settings_requested)
    }

    /// Consume and clear a pending request to open the settings window.
    pub fn take_open_settings_request(&self) -> bool {
        self.open_settings_requested.swap(false, Ordering::AcqRel)
    }

    /// Return a clone of the currently active [`Config`].
    pub fn current_config(&self) -> Config {
        self.inner.lock().unwrap().config.clone()
    }

    /// Return a clone of the privacy-safe aggregated [`UsageStats`].
    pub fn current_stats(&self) -> UsageStats {
        self.inner.lock().unwrap().stats.clone()
    }

    /// Reload full configuration from `config_path` and hot-rebuild the polish provider.
    pub fn reload_config_from_disk(&self) -> Result<(), String> {
        let config_path = {
            let inner = self.inner.lock().unwrap();
            inner.config_path.clone()
        };
        let Some(path) = config_path else {
            return Err("no config file path configured".to_owned());
        };
        let next = Config::from_toml_file(&path).map_err(|err| err.to_string())?;
        self.apply_config_in_memory(next);
        Ok(())
    }

    /// Validate, persist (when `config_path` is set), and hot-apply a new [`Config`].
    pub fn save_and_apply_config(&self, next: Config) -> Result<(), String> {
        next.validate().map_err(|err| err.to_string())?;
        let config_path = {
            let inner = self.inner.lock().unwrap();
            inner.config_path.clone()
        };
        if let Some(path) = config_path.as_deref() {
            save_config_to_toml_file(path, &next).map_err(|err| err.to_string())?;
        }
        self.apply_config_in_memory(next);
        Ok(())
    }

    fn apply_config_in_memory(&self, next: Config) {
        let next_polish = build_polish_provider(&next);
        let now = self.now_ms();
        let snap = {
            let mut inner = self.inner.lock().unwrap();
            inner.state_machine.update_config(StateMachineConfig {
                recording_max_ms: next.recording_max_secs.saturating_mul(1_000),
                draft_ttl_ms: next.draft_ttl_secs.saturating_mul(1_000),
            });
            inner.config = next;
            inner.polish = next_polish;
            if inner.expanded {
                Some(build_ui_snapshot(&inner, now, self.current_rms()))
            } else {
                None
            }
        };
        if let Some(s) = snap {
            self.ui_sink.send(s);
        }
    }

    /// Current monotonic timestamp in ms.
    fn now_ms(&self) -> u64 {
        (self.clock)()
    }

    /// Current live RMS energy in `[0.0, 1.0]`.
    fn current_rms(&self) -> f32 {
        f32::from_bits(self.live_rms_bits.load(Ordering::Acquire)).clamp(0.0, 1.0)
    }

    /// Share the lock-free atomic storing the latest captured PCM RMS bits (`f32::to_bits`).
    pub fn live_rms_atomic(&self) -> Arc<AtomicU32> {
        Arc::clone(&self.live_rms_bits)
    }

    /// Handle one IPC request and return a non-sensitive [`IpcResponse`].
    pub fn handle_ipc(&self, request: IpcRequest) -> IpcResponse {
        match request {
            IpcRequest::Ping => {
                let now = self.now_ms();
                let inner = self.inner.lock().unwrap();
                IpcResponse::ok_status(inner.state_machine.snapshot(now))
            }
            IpcRequest::Status => {
                // Run the unified tick path first so 60s limit/TTL side effects are never swallowed.
                self.tick();
                let now = self.now_ms();
                let inner = self.inner.lock().unwrap();
                let snap = inner.state_machine.snapshot(now);
                IpcResponse::ok_status(snap)
            }
            IpcRequest::Start => self.trigger_start(false),
            IpcRequest::Toggle => self.trigger_start(true),
            IpcRequest::CommandToggle => self.trigger_command_toggle(),
            IpcRequest::Stop => self.trigger_stop(),
            IpcRequest::Cancel => {
                self.trigger_cancel();
                let now = self.now_ms();
                let inner = self.inner.lock().unwrap();
                IpcResponse::ok_notice(Notice::Cancelled, Some(inner.state_machine.snapshot(now)))
            }
            IpcRequest::Show => self.trigger_show(),
            IpcRequest::Paste => self.trigger_paste(),
            IpcRequest::Discard => self.trigger_discard(),
            IpcRequest::ReloadGlossary => self.trigger_reload_glossary(),
            IpcRequest::ReloadConfig => match self.reload_config_from_disk() {
                Ok(()) => {
                    let now = self.now_ms();
                    let status = self.inner.lock().unwrap().state_machine.snapshot(now);
                    IpcResponse {
                        ok: true,
                        exit_code: miaotype_ipc::EXIT_OK,
                        notice: None,
                        message: Some("config reloaded".to_owned()),
                        status: Some(status),
                    }
                }
                Err(err) => IpcResponse::error(format!("failed to reload config: {err}")),
            },
            IpcRequest::OpenSettings => {
                self.open_settings_requested.store(true, Ordering::Release);
                let now = self.now_ms();
                let status = self.inner.lock().unwrap().state_machine.snapshot(now);
                IpcResponse {
                    ok: true,
                    exit_code: miaotype_ipc::EXIT_OK,
                    notice: None,
                    message: Some("settings requested".to_owned()),
                    status: Some(status),
                }
            }
        }
    }

    /// Handle a user action originated from the GTK4 UI or a test harness.
    pub fn handle_ui_command(&self, cmd: UiCommand) {
        match cmd {
            UiCommand::Cancel => self.trigger_cancel(),
            UiCommand::Show => {
                let _ = self.trigger_show();
            }
            UiCommand::CollapseForPaste => {
                let now = self.now_ms();
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    let _ = inner.state_machine.handle(Event::DraftSetEditing {
                        now_ms: now,
                        editing: false,
                    });
                    inner.expanded = false;
                    inner.transient_notice = Some((
                        "已收起草稿 · 切回目标后按 miaotype paste".to_owned(),
                        now.saturating_add(NOTICE_DURATION_MS),
                    ));
                    build_ui_snapshot(&inner, now, self.current_rms())
                };
                self.ui_sink.send(snap);
            }
            UiCommand::RequestDelayedPaste => {
                let now = self.now_ms();
                let (has_pending, is_quick_ask) = {
                    let mut inner = self.inner.lock().unwrap();
                    if inner.state_machine.pending_draft().is_none() {
                        (false, false)
                    } else if inner.draft_is_quick_ask {
                        (true, true)
                    } else {
                        let _ = inner.state_machine.handle(Event::DraftSetEditing {
                            now_ms: now,
                            editing: false,
                        });
                        inner.expanded = false;
                        inner.transient_notice = None;
                        (true, false)
                    }
                };
                if !has_pending {
                    return;
                }
                if is_quick_ask {
                    self.trigger_copy_full();
                    return;
                }
                // Hide the draft bar immediately so the compositor returns focus to the target window.
                self.ui_sink.send(UiSnapshot::Hidden);
                let rt = self.clone();
                thread::spawn(move || {
                    thread::sleep(Duration::from_millis(DELAYED_PASTE_FOCUS_MS));
                    let _ = rt.trigger_paste_with_mode(true);
                });
            }
            UiCommand::Discard => {
                let _ = self.trigger_discard();
            }
            UiCommand::ToggleView => {
                let now = self.now_ms();
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    let actions = inner
                        .state_machine
                        .handle(Event::DraftToggleView { now_ms: now });
                    apply_notice_actions(&mut inner, &actions, now);
                    build_ui_snapshot(&inner, now, self.current_rms())
                };
                self.ui_sink.send(snap);
            }
            UiCommand::SetEditing(editing) => {
                let now = self.now_ms();
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    let actions = inner.state_machine.handle(Event::DraftSetEditing {
                        now_ms: now,
                        editing,
                    });
                    apply_notice_actions(&mut inner, &actions, now);
                    build_ui_snapshot(&inner, now, self.current_rms())
                };
                self.ui_sink.send(snap);
            }
            UiCommand::UpdateText(text) => {
                let now = self.now_ms();
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    let actions = inner
                        .state_machine
                        .handle(Event::DraftUpdateText { now_ms: now, text });
                    apply_notice_actions(&mut inner, &actions, now);
                    build_ui_snapshot(&inner, now, self.current_rms())
                };
                self.ui_sink.send(snap);
            }
            UiCommand::CopySelection => {
                let now = self.now_ms();
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    let actions = inner
                        .state_machine
                        .handle(Event::DraftCopySelection { now_ms: now });
                    apply_notice_actions(&mut inner, &actions, now);
                    build_ui_snapshot(&inner, now, self.current_rms())
                };
                self.ui_sink.send(snap);
            }
            UiCommand::CopyFull => self.trigger_copy_full(),
            UiCommand::LearnAlias { from, to } => self.trigger_learn_alias(&from, &to),
            UiCommand::DismissLearnSuggestion => {
                let now = self.now_ms();
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    inner.learn_suggestion = None;
                    build_ui_snapshot(&inner, now, self.current_rms())
                };
                self.ui_sink.send(snap);
            }
            UiCommand::ToggleDraftVoiceEdit => {
                let _ = self.trigger_draft_voice_edit();
            }
            UiCommand::SensitiveOrLock => self.trigger_sensitive_or_lock(),
        }
    }

    /// Advance timers (60s recording limit, preparing timeout, 60s draft TTL, 10s post-paste watch, transient notices).
    pub fn tick(&self) {
        let now = self.now_ms();
        let (stop_capture, expired_preparing_handle, watch_probe, mut snap) = {
            let mut inner = self.inner.lock().unwrap();
            let mut expired_preparing_handle = None;
            if let Some((prep_sid, started_at)) = inner.preparing_started_at
                && now.saturating_sub(started_at) >= PREPARING_TIMEOUT_MS
            {
                let status = inner.state_machine.snapshot(now);
                if status.phase == SessionPhase::Preparing
                    && status.active_session_id == Some(prep_sid)
                {
                    let err_actions = inner.state_machine.handle(Event::RecordingError {
                        session_id: prep_sid,
                        now_ms: now,
                        error: SessionError::AudioDeviceError,
                    });
                    if let Some((cap_id, handle)) = inner.active_capture.take()
                        && cap_id == prep_sid
                    {
                        expired_preparing_handle = Some(handle);
                    }
                    inner.preparing_started_at = None;
                    inner.start_window = None;
                    if matches!(&inner.active_command, Some((sid, _)) if *sid == prep_sid)
                        && let Some((_, CommandContext::DraftEdit(base))) =
                            inner.active_command.take()
                    {
                        restore_saved_draft(&mut inner, base, now);
                    }
                    apply_notice_actions(&mut inner, &err_actions, now);
                } else {
                    inner.preparing_started_at = None;
                }
            }
            let actions = inner.state_machine.handle(Event::Tick { now_ms: now });
            let mut stop_capture = None;
            let mut start_proc = None;
            for action in &actions {
                match action {
                    Action::StopAudioCapture { session_id } => {
                        if let Some((cap_id, handle)) = inner.active_capture.take()
                            && cap_id == *session_id
                        {
                            stop_capture = Some((*session_id, handle));
                        }
                    }
                    Action::StartProcessing { session_id } => {
                        start_proc = Some(*session_id);
                    }
                    Action::ClearMemory => {
                        inner.expanded = false;
                        inner.start_window = None;
                        inner.preparing_started_at = None;
                        inner.draft_initial_candidate = None;
                        inner.draft_custom_hint = None;
                        inner.draft_is_quick_ask = false;
                        inner.dispatched_capsule_until_ms = None;
                    }
                    _ => {}
                }
            }
            if let Some((_, expires_at)) = &inner.transient_notice
                && now >= *expires_at
            {
                inner.transient_notice = None;
            }
            if let Some(until) = inner.dispatched_capsule_until_ms
                && now >= until
            {
                inner.dispatched_capsule_until_ms = None;
            }
            if let Some((_, _, expires_at)) = &inner.learn_suggestion
                && now >= *expires_at
            {
                inner.learn_suggestion = None;
            }
            let watch_probe = if inner.state_machine.phase() == SessionPhase::Idle {
                if let Some(watch) = &mut inner.post_paste_watch {
                    if now >= watch.expires_at_ms {
                        inner.post_paste_watch = None;
                        None
                    } else {
                        watch.tick_counter = watch.tick_counter.saturating_add(1);
                        if watch.tick_counter.is_multiple_of(3) {
                            Some((watch.pasted_text.clone(), watch.baseline_clipboard.clone()))
                        } else {
                            None
                        }
                    }
                } else {
                    None
                }
            } else {
                None
            };
            apply_notice_actions(&mut inner, &actions, now);
            let snap = build_ui_snapshot(&inner, now, self.current_rms());
            (
                (stop_capture, start_proc),
                expired_preparing_handle,
                watch_probe,
                snap,
            )
        };
        let expired_preparing_handle_stopped = expired_preparing_handle.is_some();
        drop(expired_preparing_handle);

        // Probe plain clipboard outside the lock only every 3rd tick during the 10s watch window.
        if let Some((pasted_text, baseline_clipboard)) = watch_probe
            && let Some(copied) = self.delivery.read_plain_clipboard_text()
            && copied != pasted_text
            && Some(&copied) != baseline_clipboard.as_ref()
            && let Some((from, to)) = extract_learned_alias(&pasted_text, &copied)
        {
            let mut inner = self.inner.lock().unwrap();
            let already_mapped =
                inner.config.glossary.aliases.get(&from).map(String::as_str) == Some(to.as_str());
            inner.post_paste_watch = None;
            if !already_mapped && inner.state_machine.phase() == SessionPhase::Idle {
                inner.learn_suggestion =
                    Some((from, to, now.saturating_add(LEARN_SUGGESTION_DURATION_MS)));
                snap = build_ui_snapshot(&inner, now, self.current_rms());
            }
        }

        self.ui_sink.send(snap);

        if let (Some((sid, handle)), Some(proc_sid)) = stop_capture {
            if sid == proc_sid {
                self.finish_capture_and_spawn_processing(sid, handle);
            } else {
                drop(handle);
                self.resume_mpris_async();
            }
        } else if let Some((_, handle)) = stop_capture.0 {
            drop(handle);
            self.resume_mpris_async();
        } else if expired_preparing_handle_stopped {
            self.resume_mpris_async();
        }
    }

    /// Stop active capture, clear in-memory drafts, and hide the UI.
    pub fn shutdown(&self) {
        let handle = {
            let mut inner = self.inner.lock().unwrap();
            let _ = inner.state_machine.handle(Event::SensitiveOrLock {
                now_ms: self.now_ms(),
            });
            inner.expanded = false;
            inner.start_window = None;
            inner.active_command = None;
            inner.preparing_started_at = None;
            inner.draft_initial_candidate = None;
            inner.draft_custom_hint = None;
            inner.draft_is_quick_ask = false;
            inner.post_paste_watch = None;
            inner.learn_suggestion = None;
            inner.transient_notice = None;
            inner.dispatched_capsule_until_ms = None;
            inner.active_capture.take().map(|(_, h)| h)
        };
        drop(handle);
        self.resume_mpris_async();
        self.live_rms_bits
            .store(0.0f32.to_bits(), Ordering::Release);
        self.ui_sink.send(UiSnapshot::Hidden);
    }

    /// Serve newline-delimited JSON IPC requests on a local Unix socket until `stop_flag` is set.
    pub fn serve_unix_socket(
        &self,
        socket_path: &Path,
        stop_flag: Arc<AtomicBool>,
    ) -> io::Result<()> {
        if let Some(parent) = socket_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let _ = std::fs::remove_file(socket_path);

        let listener = UnixListener::bind(socket_path)?;
        listener.set_nonblocking(true)?;

        while !stop_flag.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = self.handle_client_stream(stream);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(ACCEPT_POLL_MS));
                }
                Err(_) if stop_flag.load(Ordering::Acquire) => break,
                Err(err) => {
                    let _ = std::fs::remove_file(socket_path);
                    return Err(err);
                }
            }
        }

        let _ = std::fs::remove_file(socket_path);
        Ok(())
    }

    /// Emit the current [`UiSnapshot`] to the configured [`UiSink`] (used on startup/demo).
    pub fn emit_current_snapshot(&self) {
        let now = self.now_ms();
        let snap = {
            let inner = self.inner.lock().unwrap();
            build_ui_snapshot(&inner, now, self.current_rms())
        };
        self.ui_sink.send(snap);
    }

    fn handle_client_stream(&self, stream: UnixStream) -> io::Result<()> {
        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));

        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(());
        }
        let response = match serde_json::from_str::<IpcRequest>(line.trim_end()) {
            Ok(req) => self.handle_ipc(req),
            Err(err) => IpcResponse::error(format!("invalid ipc request: {err}")),
        };
        let mut payload = serde_json::to_vec(&response)?;
        payload.push(b'\n');
        let mut writer = &stream;
        writer.write_all(&payload)?;
        writer.flush()
    }

    fn trigger_command_toggle(&self) -> IpcResponse {
        let now = self.now_ms();
        let (phase, sel_enabled, ask_enabled, has_polish, polish_is_remote, status) = {
            let inner = self.inner.lock().unwrap();
            let remote = inner
                .config
                .polish
                .as_ref()
                .is_some_and(|p| p.enabled && !p.is_loopback_endpoint());
            (
                inner.state_machine.phase(),
                inner.config.features.selection_command_enabled,
                inner.config.features.offline_quick_ask_enabled,
                inner.polish.is_some(),
                remote,
                inner.state_machine.snapshot(now),
            )
        };

        if matches!(phase, SessionPhase::Recording | SessionPhase::Preparing) {
            return self.trigger_stop();
        }
        if self.session_locked.load(Ordering::Acquire) {
            return self.emit_notice_blocked(
                Notice::Blocked(BlockedReason::SensitiveOrLocked),
                "会话已锁定，已拒绝录音",
                status,
            );
        }
        if phase != SessionPhase::Idle {
            let notice = if phase == SessionPhase::PendingDraft {
                Notice::Blocked(BlockedReason::PendingDraftExists)
            } else {
                Notice::Blocked(BlockedReason::Busy)
            };
            return IpcResponse::blocked(notice, "cannot start command right now", Some(status));
        }

        if !sel_enabled && !ask_enabled {
            return self.emit_notice_blocked(
                Notice::Blocked(BlockedReason::SensitiveOrLocked),
                "划词指令未开启（可在设置中启用）",
                status,
            );
        }
        if polish_is_remote {
            return self.emit_notice_blocked(
                Notice::Blocked(BlockedReason::SensitiveOrLocked),
                "划词指令与本地快问仅支持本地回环模型（不允许发往远端）",
                status,
            );
        }
        if !has_polish {
            return self.emit_notice_blocked(
                Notice::Blocked(BlockedReason::ModelNotReady),
                "需要开启本地整理模型",
                status,
            );
        }

        let selection = self.delivery.read_primary_selection();
        let ctx = match selection {
            Some(selected_text) if sel_enabled => CommandContext::Selection { selected_text },
            _ if ask_enabled => CommandContext::QuickAsk,
            _ => {
                return self.emit_notice_blocked(
                    Notice::Blocked(BlockedReason::Busy),
                    "请先划选文本再按 右 Alt + Space",
                    status,
                );
            }
        };

        self.trigger_start_with_command(true, Some(ctx))
    }

    fn trigger_draft_voice_edit(&self) -> IpcResponse {
        let now = self.now_ms();
        let (phase, is_editing_voice, has_local_polish, saved_base, status) = {
            let inner = self.inner.lock().unwrap();
            let editing_voice = matches!(
                &inner.active_command,
                Some((_, CommandContext::DraftEdit(_)))
            );
            let local_polish = inner.polish.is_some()
                && inner
                    .config
                    .polish
                    .as_ref()
                    .is_some_and(|p| p.enabled && p.is_loopback_endpoint());
            let base = inner
                .state_machine
                .pending_draft()
                .cloned()
                .map(|draft| SavedBaseDraft {
                    draft,
                    start_window: inner.start_window,
                    custom_hint: inner.draft_custom_hint.clone(),
                    is_quick_ask: inner.draft_is_quick_ask,
                    initial_candidate: inner.draft_initial_candidate.clone(),
                });
            (
                inner.state_machine.phase(),
                editing_voice,
                local_polish,
                base,
                inner.state_machine.snapshot(now),
            )
        };

        if is_editing_voice && matches!(phase, SessionPhase::Recording | SessionPhase::Preparing) {
            return self.trigger_stop();
        }
        if phase != SessionPhase::PendingDraft {
            return IpcResponse::blocked(
                Notice::Blocked(BlockedReason::Busy),
                "no pending draft to revise",
                Some(status),
            );
        }
        let Some(base) = saved_base else {
            return IpcResponse::blocked(
                Notice::Blocked(BlockedReason::Busy),
                "no pending draft to revise",
                Some(status),
            );
        };
        if self.session_locked.load(Ordering::Acquire) {
            let snap = {
                let mut inner = self.inner.lock().unwrap();
                inner.draft_custom_hint = Some("会话已锁定，已拒绝录音".to_owned());
                build_ui_snapshot(&inner, now, 0.0)
            };
            self.ui_sink.send(snap);
            return IpcResponse::blocked(
                Notice::Blocked(BlockedReason::SensitiveOrLocked),
                "会话已锁定，已拒绝录音",
                Some(status),
            );
        }
        if !has_local_polish {
            let msg = "追说修改仅支持本地整理模型";
            let snap = {
                let mut inner = self.inner.lock().unwrap();
                inner.draft_custom_hint = Some(msg.to_owned());
                build_ui_snapshot(&inner, now, 0.0)
            };
            self.ui_sink.send(snap);
            return IpcResponse::blocked(
                Notice::Blocked(BlockedReason::ModelNotReady),
                msg,
                Some(status),
            );
        }

        // Discard current PendingDraft inside state machine so we can enter a clean new
        // recording session; `base` preserves the full draft for lossless rollback.
        {
            let mut inner = self.inner.lock().unwrap();
            let _ = inner
                .state_machine
                .handle(Event::DraftDiscard { now_ms: now });
            inner.expanded = false;
            inner.draft_custom_hint = None;
        }

        self.trigger_start_with_command(true, Some(CommandContext::DraftEdit(base)))
    }

    fn emit_notice_blocked(
        &self,
        notice: Notice,
        message: &str,
        status: miaotype_core::StatusSnapshot,
    ) -> IpcResponse {
        let now = self.now_ms();
        let snap = {
            let mut inner = self.inner.lock().unwrap();
            inner.transient_notice =
                Some((message.to_owned(), now.saturating_add(NOTICE_DURATION_MS)));
            build_ui_snapshot(&inner, now, 0.0)
        };
        self.ui_sink.send(snap);
        IpcResponse::blocked(notice, message, Some(status))
    }

    fn trigger_start(&self, is_toggle: bool) -> IpcResponse {
        self.trigger_start_with_command(is_toggle, None)
    }

    fn trigger_start_with_command(
        &self,
        is_toggle: bool,
        command_ctx: Option<CommandContext>,
    ) -> IpcResponse {
        // Capture starting window reference outside the lock.
        let win_ref = self.delivery.capture_window_ref();
        let now = self.now_ms();

        let (actions, status_after, snap) = {
            let mut inner = self.inner.lock().unwrap();
            // Check session_locked under the SAME lock as the state transition to close
            // any race with concurrent lock-screen signals.
            let preflight = if self.session_locked.load(Ordering::Acquire) {
                Err(BlockedReason::SensitiveOrLocked)
            } else {
                Ok(())
            };
            let ev = if is_toggle {
                Event::Toggle {
                    now_ms: now,
                    preflight,
                }
            } else {
                Event::Start {
                    now_ms: now,
                    preflight,
                }
            };
            let actions = inner.state_machine.handle(ev);
            let expanded_existing_draft = is_toggle
                && command_ctx.is_none()
                && !inner.expanded
                && actions.iter().any(|a| {
                    matches!(
                        a,
                        Action::Notify(Notice::Blocked(BlockedReason::PendingDraftExists))
                    )
                });
            if expanded_existing_draft {
                inner.expanded = true;
                inner.transient_notice = None;
            } else {
                if let Some(Action::StartAudioCapture { session_id }) = actions
                    .iter()
                    .find(|a| matches!(a, Action::StartAudioCapture { .. }))
                {
                    inner.start_window = win_ref;
                    inner.active_command = command_ctx.map(|ctx| (*session_id, ctx));
                    inner.preparing_started_at = Some((*session_id, now));
                    inner.expanded = false;
                    inner.draft_initial_candidate = None;
                    inner.draft_custom_hint = None;
                    inner.draft_is_quick_ask = false;
                    inner.post_paste_watch = None;
                    inner.learn_suggestion = None;
                    inner.transient_notice = None;
                    self.live_rms_bits
                        .store(0.0f32.to_bits(), Ordering::Release);
                }
                apply_notice_actions(&mut inner, &actions, now);
            }
            let snap = build_ui_snapshot(&inner, now, self.current_rms());
            (actions, inner.state_machine.snapshot(now), snap)
        };
        self.ui_sink.send(snap);

        // If toggle stopped an active recording, finish capture & spawn worker.
        if actions
            .iter()
            .any(|a| matches!(a, Action::StopAudioCapture { .. }))
        {
            let stopped = {
                let mut inner = self.inner.lock().unwrap();
                inner.active_capture.take()
            };
            if let Some((sid, handle)) = stopped {
                self.finish_capture_and_spawn_processing(sid, handle);
            }
            return IpcResponse::ok_notice(Notice::Processing, Some(status_after));
        }

        // If start was blocked (Busy / PendingDraftExists / etc.), return EXIT_BLOCKED.
        if let Some(Action::Notify(notice @ Notice::Blocked(reason))) = actions
            .iter()
            .find(|a| matches!(a, Action::Notify(Notice::Blocked(_))))
        {
            let msg = match reason {
                BlockedReason::Busy => "busy: another session is active",
                BlockedReason::PendingDraftExists => {
                    "pending draft exists: show, copy, or discard it first"
                }
                BlockedReason::SensitiveOrLocked => "blocked: sensitive context or locked session",
                BlockedReason::ModelNotReady => "blocked: ASR model not ready",
                BlockedReason::AudioUnavailable => "blocked: audio capture unavailable",
            };
            return IpcResponse::blocked(*notice, msg, Some(status_after));
        }

        // Otherwise, start audio capture if requested.
        if let Some(Action::StartAudioCapture { session_id }) = actions
            .iter()
            .find(|a| matches!(a, Action::StartAudioCapture { .. }))
        {
            let session_id = *session_id;
            let (audio_device, audio_fallback, mpris_enabled) = {
                let inner = self.inner.lock().unwrap();
                (
                    inner.config.audio_input_device.clone(),
                    inner.config.audio_fallback_to_default,
                    inner.config.features.mpris_pause_enabled,
                )
            };
            let rt_cb = self.clone();
            let rms_bits = Arc::clone(&self.live_rms_bits);
            let start_res = self.audio.start_with_device(
                audio_device.as_deref(),
                audio_fallback,
                Box::new(move |event| match event {
                    AudioEvent::FirstFrame => {
                        let frame_now = rt_cb.now_ms();
                        let snap = {
                            let mut inner = rt_cb.inner.lock().unwrap();
                            if matches!(inner.preparing_started_at, Some((sid, _)) if sid == session_id)
                            {
                                inner.preparing_started_at = None;
                            }
                            let _ = inner.state_machine.handle(Event::FirstAudioFrame {
                                session_id,
                                now_ms: frame_now,
                            });
                            build_ui_snapshot(&inner, frame_now, rt_cb.current_rms())
                        };
                        rt_cb.ui_sink.send(snap);
                    }
                    AudioEvent::Level { rms } => {
                        rms_bits.store(rms.clamp(0.0, 1.0).to_bits(), Ordering::Release);
                    }
                }),
            );

            match start_res {
                Ok(started) => {
                    let handle = started.handle;
                    let fell_back = started.fell_back_to_default;
                    let mut stale_handle = None;
                    let mut fallback_snap = None;
                    let mut should_pause_mpris = false;
                    {
                        let mut inner = self.inner.lock().unwrap();
                        let snap = inner.state_machine.snapshot(self.now_ms());
                        if snap.active_session_id == Some(session_id)
                            && matches!(
                                snap.phase,
                                SessionPhase::Preparing | SessionPhase::Recording
                            )
                        {
                            inner.active_capture = Some((session_id, handle));
                            should_pause_mpris = mpris_enabled;
                            if fell_back {
                                let fb_now = self.now_ms();
                                inner.transient_notice = Some((
                                    "指定麦克风不可用，已切换默认麦克风".to_owned(),
                                    fb_now.saturating_add(NOTICE_DURATION_MS),
                                ));
                                fallback_snap =
                                    Some(build_ui_snapshot(&inner, fb_now, self.current_rms()));
                            }
                        } else {
                            stale_handle = Some(handle);
                        }
                    }
                    drop(stale_handle);
                    if let Some(s) = fallback_snap {
                        self.ui_sink.send(s);
                    }
                    if should_pause_mpris {
                        let paused = self.mpris.pause_playing();
                        if !paused.is_empty() {
                            let still_active = {
                                let mut inner = self.inner.lock().unwrap();
                                let snap = inner.state_machine.snapshot(self.now_ms());
                                if snap.active_session_id == Some(session_id)
                                    && matches!(
                                        snap.phase,
                                        SessionPhase::Preparing | SessionPhase::Recording
                                    )
                                {
                                    inner.mpris_paused_players = paused.clone();
                                    true
                                } else {
                                    false
                                }
                            };
                            if !still_active {
                                self.mpris.resume_paused(&paused);
                            }
                        }
                    }
                    let now2 = self.now_ms();
                    let inner = self.inner.lock().unwrap();
                    return IpcResponse::ok_notice(
                        Notice::Preparing,
                        Some(inner.state_machine.snapshot(now2)),
                    );
                }
                Err(err) => {
                    let is_device_missing = matches!(err, AudioError::DeviceUnavailable { .. });
                    let err_now = self.now_ms();
                    let (snap, status) = {
                        let mut inner = self.inner.lock().unwrap();
                        let err_actions = inner.state_machine.handle(Event::RecordingError {
                            session_id,
                            now_ms: err_now,
                            error: SessionError::AudioDeviceError,
                        });
                        inner.start_window = None;
                        inner.preparing_started_at = None;
                        if let Some((_, CommandContext::DraftEdit(base))) =
                            inner.active_command.take()
                        {
                            restore_saved_draft(&mut inner, base, err_now);
                            if is_device_missing {
                                inner.draft_custom_hint = Some("指定麦克风不可用".to_owned());
                            }
                        } else {
                            inner.active_command = None;
                            apply_notice_actions(&mut inner, &err_actions, err_now);
                            if is_device_missing {
                                inner.transient_notice = Some((
                                    "指定麦克风不可用".to_owned(),
                                    err_now.saturating_add(NOTICE_DURATION_MS),
                                ));
                            }
                        }
                        (
                            build_ui_snapshot(&inner, err_now, 0.0),
                            inner.state_machine.snapshot(err_now),
                        )
                    };
                    self.ui_sink.send(snap);
                    return IpcResponse::blocked(
                        Notice::SessionError(SessionError::AudioDeviceError),
                        if is_device_missing {
                            "configured audio input device unavailable"
                        } else {
                            "audio capture failed to start"
                        },
                        Some(status),
                    );
                }
            }
        }

        IpcResponse::ok_status(status_after)
    }

    fn trigger_stop(&self) -> IpcResponse {
        let now = self.now_ms();
        let (handle_opt, status, snap) = {
            let mut inner = self.inner.lock().unwrap();
            let actions = inner.state_machine.handle(Event::Stop { now_ms: now });
            let mut handle_opt = None;
            if let Some(Action::StopAudioCapture { session_id }) = actions
                .iter()
                .find(|a| matches!(a, Action::StopAudioCapture { .. }))
                && let Some((cap_id, handle)) = inner.active_capture.take()
                && cap_id == *session_id
            {
                handle_opt = Some((*session_id, handle));
            }
            if handle_opt.is_some() {
                inner.preparing_started_at = None;
            }
            apply_notice_actions(&mut inner, &actions, now);
            (
                handle_opt,
                inner.state_machine.snapshot(now),
                build_ui_snapshot(&inner, now, 0.0),
            )
        };
        self.ui_sink.send(snap);

        if let Some((sid, handle)) = handle_opt {
            self.finish_capture_and_spawn_processing(sid, handle);
            return IpcResponse::ok_notice(Notice::Processing, Some(status));
        }

        IpcResponse::ok_status(status)
    }

    fn trigger_cancel(&self) {
        let now = self.now_ms();
        let (handle, snap) = {
            let mut inner = self.inner.lock().unwrap();
            let actions = inner.state_machine.handle(Event::Cancel { now_ms: now });
            let handle = inner.active_capture.take().map(|(_, h)| h);
            inner.preparing_started_at = None;
            inner.post_paste_watch = None;
            inner.learn_suggestion = None;
            if let Some((_, CommandContext::DraftEdit(base))) = inner.active_command.take() {
                restore_saved_draft(&mut inner, base, now);
            } else {
                inner.expanded = false;
                inner.start_window = None;
                inner.active_command = None;
                inner.draft_initial_candidate = None;
                inner.draft_custom_hint = None;
                inner.draft_is_quick_ask = false;
                apply_notice_actions(&mut inner, &actions, now);
            }
            (handle, build_ui_snapshot(&inner, now, 0.0))
        };
        drop(handle);
        self.resume_mpris_async();
        self.live_rms_bits
            .store(0.0f32.to_bits(), Ordering::Release);
        self.ui_sink.send(snap);
    }

    fn trigger_sensitive_or_lock(&self) {
        let now = self.now_ms();
        let (handle, snap) = {
            let mut inner = self.inner.lock().unwrap();
            let actions = inner
                .state_machine
                .handle(Event::SensitiveOrLock { now_ms: now });
            let handle = inner.active_capture.take().map(|(_, h)| h);
            inner.expanded = false;
            inner.start_window = None;
            inner.active_command = None;
            // On screen lock, drop paused player list without auto-resuming playback!
            inner.mpris_paused_players.clear();
            inner.preparing_started_at = None;
            inner.draft_initial_candidate = None;
            inner.draft_custom_hint = None;
            inner.draft_is_quick_ask = false;
            inner.post_paste_watch = None;
            inner.learn_suggestion = None;
            inner.transient_notice = None;
            inner.dispatched_capsule_until_ms = None;
            apply_notice_actions(&mut inner, &actions, now);
            (handle, UiSnapshot::Hidden)
        };
        drop(handle);
        self.live_rms_bits
            .store(0.0f32.to_bits(), Ordering::Release);
        self.ui_sink.send(snap);
    }

    fn trigger_show(&self) -> IpcResponse {
        // Run unified tick path first so 60s limit/TTL actions are never swallowed.
        self.tick();
        let now = self.now_ms();
        let (resp, snap) = {
            let mut inner = self.inner.lock().unwrap();
            if let Some(draft) = inner.state_machine.pending_draft() {
                if inner.draft_initial_candidate.is_none() {
                    inner.draft_initial_candidate = Some(draft.candidate_text.clone());
                }
                inner.expanded = true;
                inner.transient_notice = None;
                let snap = build_ui_snapshot(&inner, now, 0.0);
                let status = inner.state_machine.snapshot(now);
                (IpcResponse::ok_status(status), Some(snap))
            } else if inner.state_machine.recent_draft().is_some() {
                let actions = inner
                    .state_machine
                    .handle(Event::OpenRecentDraft { now_ms: now });
                if let Some(draft) = inner.state_machine.pending_draft() {
                    inner.draft_initial_candidate = Some(draft.candidate_text.clone());
                    inner.expanded = true;
                    inner.transient_notice = None;
                    let snap = build_ui_snapshot(&inner, now, 0.0);
                    let status = inner.state_machine.snapshot(now);
                    (IpcResponse::ok_status(status), Some(snap))
                } else {
                    apply_notice_actions(&mut inner, &actions, now);
                    let status = inner.state_machine.snapshot(now);
                    let snap = build_ui_snapshot(&inner, now, 0.0);
                    (
                        IpcResponse::blocked(
                            Notice::DraftExpired,
                            "recent draft expired",
                            Some(status),
                        ),
                        Some(snap),
                    )
                }
            } else {
                let status = inner.state_machine.snapshot(now);
                (
                    IpcResponse::blocked(Notice::DraftDiscarded, "no draft to show", Some(status)),
                    None,
                )
            }
        };
        if let Some(snap) = snap {
            self.ui_sink.send(snap);
        }
        resp
    }

    fn trigger_discard(&self) -> IpcResponse {
        let now = self.now_ms();
        let (resp, snap) = {
            let mut inner = self.inner.lock().unwrap();
            if inner.state_machine.pending_draft().is_none() {
                let status = inner.state_machine.snapshot(now);
                (
                    IpcResponse::blocked(
                        Notice::DraftDiscarded,
                        "no pending draft to discard",
                        Some(status),
                    ),
                    None,
                )
            } else {
                let actions = inner
                    .state_machine
                    .handle(Event::DraftDiscard { now_ms: now });
                inner.expanded = false;
                inner.start_window = None;
                inner.draft_initial_candidate = None;
                inner.draft_custom_hint = None;
                inner.draft_is_quick_ask = false;
                apply_notice_actions(&mut inner, &actions, now);
                let status = inner.state_machine.snapshot(now);
                let snap = build_ui_snapshot(&inner, now, 0.0);
                (
                    IpcResponse::ok_notice(Notice::DraftDiscarded, Some(status)),
                    Some(snap),
                )
            }
        };
        if let Some(snap) = snap {
            self.ui_sink.send(snap);
        }
        resp
    }

    fn trigger_copy_full(&self) {
        let text_opt = {
            let inner = self.inner.lock().unwrap();
            inner
                .state_machine
                .pending_draft()
                .map(|d| d.active_text().to_owned())
        };
        let Some(text) = text_opt else {
            return;
        };
        let copy_res = self.delivery.copy_to_clipboard(&text);
        let now = self.now_ms();
        let snap = {
            let mut inner = self.inner.lock().unwrap();
            let ev = if copy_res.is_ok() {
                Event::DraftCopyFullSucceeded { now_ms: now }
            } else {
                Event::DraftCopyFullFailed { now_ms: now }
            };
            let actions = inner.state_machine.handle(ev);
            if copy_res.is_ok() {
                inner.expanded = false;
                inner.start_window = None;
                inner.draft_initial_candidate = None;
                inner.draft_custom_hint = None;
                inner.draft_is_quick_ask = false;
            }
            apply_notice_actions(&mut inner, &actions, now);
            build_ui_snapshot(&inner, now, 0.0)
        };
        self.ui_sink.send(snap);
    }

    fn trigger_learn_alias(&self, from: &str, to: &str) {
        let from_clean = from.trim();
        let to_clean = to.trim();
        if from_clean.is_empty() || to_clean.is_empty() || from_clean == to_clean {
            return;
        }
        let now = self.now_ms();
        let (config_path, was_floating_suggestion) = {
            let mut inner = self.inner.lock().unwrap();
            inner
                .config
                .glossary
                .aliases
                .insert(from_clean.to_owned(), to_clean.to_owned());
            if !inner.config.glossary.terms.iter().any(|t| t == to_clean) {
                inner.config.glossary.terms.push(to_clean.to_owned());
            }
            let from_pill = inner.learn_suggestion.take().is_some();
            (inner.config_path.clone(), from_pill)
        };

        let persist_err = if let Some(path) = config_path.as_deref() {
            upsert_glossary_in_toml_file(path, Some((from_clean, to_clean)), Some(to_clean)).err()
        } else {
            None
        };

        let snap = {
            let mut inner = self.inner.lock().unwrap();
            if persist_err.is_some() {
                inner.transient_notice = Some((
                    "记词已生效，但写入配置失败".to_owned(),
                    now.saturating_add(NOTICE_DURATION_MS),
                ));
            } else if was_floating_suggestion {
                // Hide the prior "dispatched" capsule so the confirmation notice is visible.
                inner.dispatched_capsule_until_ms = None;
                inner.transient_notice = Some((
                    "已记住词表修正".to_owned(),
                    now.saturating_add(NOTICE_DURATION_MS),
                ));
            }
            build_ui_snapshot(&inner, now, self.current_rms())
        };
        self.ui_sink.send(snap);
    }

    fn trigger_reload_glossary(&self) -> IpcResponse {
        let config_path = {
            let inner = self.inner.lock().unwrap();
            inner.config_path.clone()
        };
        let Some(path) = config_path else {
            return IpcResponse::error("no config file path configured");
        };
        let cfg = match Config::from_toml_file(&path) {
            Ok(c) => c,
            Err(err) => {
                return IpcResponse::error(format!("failed to reload glossary: {err}"));
            }
        };
        let now = self.now_ms();
        let (status, snap) = {
            let mut inner = self.inner.lock().unwrap();
            inner.config.glossary = cfg.glossary;
            let status = inner.state_machine.snapshot(now);
            let snap = if inner.expanded {
                Some(build_ui_snapshot(&inner, now, self.current_rms()))
            } else {
                None
            };
            (status, snap)
        };
        if let Some(s) = snap {
            self.ui_sink.send(s);
        }
        IpcResponse {
            ok: true,
            exit_code: miaotype_ipc::EXIT_OK,
            notice: None,
            message: Some("glossary reloaded".to_owned()),
            status: Some(status),
        }
    }

    fn trigger_paste(&self) -> IpcResponse {
        self.trigger_paste_with_mode(false)
    }

    fn trigger_paste_with_mode(&self, explicit_user_paste: bool) -> IpcResponse {
        let (quick_paste_enabled, start_window) = {
            let inner = self.inner.lock().unwrap();
            if inner.state_machine.pending_draft().is_none() {
                let status = inner.state_machine.snapshot(self.now_ms());
                return IpcResponse::blocked(
                    Notice::DraftDiscarded,
                    "no pending draft to paste",
                    Some(status),
                );
            }
            (inner.config.quick_paste_enabled, inner.start_window)
        };

        // Re-check target window & clipboard outside the lock before single paste attempt.
        let mut plan = self
            .delivery
            .evaluate_preconditions(quick_paste_enabled, start_window.as_ref());
        // Explicit click on `粘贴 ↵` may overwrite a stale non-text clipboard (without restoring it),
        // while still strictly honoring terminal/focus/lock/quick_paste_enabled checks.
        if explicit_user_paste
            && matches!(
                plan.clipboard_state,
                miaotype_core::ClipboardState::NonText | miaotype_core::ClipboardState::Uncertain
            )
        {
            plan.clipboard_state = miaotype_core::ClipboardState::SafePlainText;
        }
        let now = self.now_ms();
        let (paste_cmd, blocked_notice, status, snap) = {
            let mut inner = self.inner.lock().unwrap();
            let actions = inner.state_machine.handle(Event::DraftRequestPaste {
                now_ms: now,
                delivery_plan: plan,
            });
            let paste_cmd = actions.iter().find_map(|a| match a {
                Action::AttemptSinglePaste { session_id, text } => {
                    Some((*session_id, text.clone()))
                }
                _ => None,
            });
            let blocked_notice = actions.iter().find_map(|a| match a {
                Action::Notify(n @ Notice::PasteBlockedKeptDraft(_)) => Some(*n),
                _ => None,
            });
            if paste_cmd.is_some() {
                inner.expanded = false;
            }
            apply_notice_actions(&mut inner, &actions, now);
            (
                paste_cmd,
                blocked_notice,
                inner.state_machine.snapshot(now),
                build_ui_snapshot(&inner, now, 0.0),
            )
        };
        self.ui_sink.send(snap);

        if let Some((session_id, text)) = paste_cmd {
            let outcome = if explicit_user_paste {
                self.delivery.attempt_explicit_paste(&text)
            } else {
                self.delivery.attempt_single_paste(&text)
            };
            let done_now = self.now_ms();
            let (final_notice, final_status, final_snap) = {
                let mut inner = self.inner.lock().unwrap();
                let done_actions = inner.state_machine.handle(Event::DeliveryFinished {
                    session_id,
                    now_ms: done_now,
                    outcome,
                });
                if matches!(outcome, miaotype_core::DeliveryOutcome::Dispatched) {
                    inner.dispatched_capsule_until_ms =
                        Some(done_now.saturating_add(DISPATCHED_CAPSULE_DURATION_MS));
                }
                if inner.state_machine.phase() == SessionPhase::Idle {
                    inner.start_window = None;
                    inner.draft_initial_candidate = None;
                    inner.draft_custom_hint = None;
                    inner.draft_is_quick_ask = false;
                }
                apply_notice_actions(&mut inner, &done_actions, done_now);
                let final_notice = done_actions.iter().find_map(|a| match a {
                    Action::Notify(n) => Some(*n),
                    _ => None,
                });
                (
                    final_notice,
                    inner.state_machine.snapshot(done_now),
                    build_ui_snapshot(&inner, done_now, 0.0),
                )
            };
            self.ui_sink.send(final_snap);
            return match final_notice {
                Some(n) => IpcResponse::ok_notice(n, Some(final_status)),
                None => IpcResponse::ok_status(final_status),
            };
        }

        if let Some(notice) = blocked_notice {
            return IpcResponse::blocked(
                notice,
                "paste preconditions not met; draft kept",
                Some(status),
            );
        }

        IpcResponse::ok_status(status)
    }

    fn finish_capture_and_spawn_processing(&self, session_id: SessionId, handle: CaptureHandle) {
        let rt = self.clone();
        thread::spawn(move || {
            let raw_pcm = match handle.stop() {
                Ok(samples) => {
                    // Resume MPRIS asynchronously only AFTER audio capture has fully stopped.
                    rt.resume_mpris_async();
                    samples
                }
                Err(_) => {
                    rt.resume_mpris_async();
                    let now = rt.now_ms();
                    let snap = {
                        let mut inner = rt.inner.lock().unwrap();
                        if let Some((_, CommandContext::DraftEdit(base))) =
                            take_matching_draft_edit(&mut inner, session_id)
                        {
                            let _ = inner.state_machine.handle(Event::ProcessingFailed {
                                session_id,
                                now_ms: now,
                                error: SessionError::AudioDeviceError,
                            });
                            restore_saved_draft(&mut inner, base, now);
                        } else {
                            let actions = inner.state_machine.handle(Event::ProcessingFailed {
                                session_id,
                                now_ms: now,
                                error: SessionError::AudioDeviceError,
                            });
                            apply_notice_actions(&mut inner, &actions, now);
                        }
                        build_ui_snapshot(&inner, now, 0.0)
                    };
                    rt.ui_sink.send(snap);
                    return;
                }
            };

            let trimmed = analyze_and_trim_audio(&raw_pcm, SilenceConfig::default());
            if trimmed.is_silence {
                let now = rt.now_ms();
                let snap = {
                    let mut inner = rt.inner.lock().unwrap();
                    if let Some((_, CommandContext::DraftEdit(base))) =
                        take_matching_draft_edit(&mut inner, session_id)
                    {
                        let _ = inner.state_machine.handle(Event::ProcessingFailed {
                            session_id,
                            now_ms: now,
                            error: SessionError::NoSpeechDetected,
                        });
                        restore_saved_draft(&mut inner, base, now);
                        inner.draft_custom_hint = Some("未检测到人声，已保留原草稿".to_owned());
                    } else {
                        let actions = inner.state_machine.handle(Event::ProcessingFailed {
                            session_id,
                            now_ms: now,
                            error: SessionError::NoSpeechDetected,
                        });
                        apply_notice_actions(&mut inner, &actions, now);
                    }
                    build_ui_snapshot(&inner, now, 0.0)
                };
                rt.ui_sink.send(snap);
                return;
            }

            if !rt.is_active_processing(session_id) {
                return;
            }

            let asr_text = match rt.asr.transcribe(&trimmed.samples) {
                Ok(text) => text,
                Err(_) => {
                    let now = rt.now_ms();
                    let snap = {
                        let mut inner = rt.inner.lock().unwrap();
                        if let Some((_, CommandContext::DraftEdit(base))) =
                            take_matching_draft_edit(&mut inner, session_id)
                        {
                            let _ = inner.state_machine.handle(Event::ProcessingFailed {
                                session_id,
                                now_ms: now,
                                error: SessionError::ModelError,
                            });
                            restore_saved_draft(&mut inner, base, now);
                            inner.draft_custom_hint = Some("识别失败，已保留原草稿".to_owned());
                        } else {
                            let actions = inner.state_machine.handle(Event::ProcessingFailed {
                                session_id,
                                now_ms: now,
                                error: SessionError::ModelError,
                            });
                            apply_notice_actions(&mut inner, &actions, now);
                        }
                        build_ui_snapshot(&inner, now, 0.0)
                    };
                    rt.ui_sink.send(snap);
                    return;
                }
            };

            if !rt.is_active_processing(session_id) {
                return;
            }

            let audio_ms = (trimmed.samples.len() as u64).saturating_mul(1_000) / 16_000;
            let now_chk = rt.now_ms();
            let (
                active_command,
                draft_edit_base_text,
                glossary,
                style,
                polish,
                polish_is_loopback,
                quick_paste_enabled,
                clipboard_learn_enabled,
                start_window,
            ) = {
                let mut inner = rt.inner.lock().unwrap();
                let snap = inner.state_machine.snapshot(now_chk);
                // Atomically verify session identity under one lock.
                // Keep `CommandContext::DraftEdit` INSIDE `inner.active_command` during
                // LLM inference so `trigger_cancel` can still restore it losslessly while
                // `SensitiveOrLock` clears it cleanly.
                if snap.phase != SessionPhase::Processing
                    || snap.active_session_id != Some(session_id)
                {
                    return;
                }
                let (cmd_ctx, edit_text) = match inner.active_command.as_ref() {
                    Some((sid, CommandContext::DraftEdit(base))) if *sid == session_id => {
                        (None, Some(base.draft.active_text().to_owned()))
                    }
                    Some((sid, _)) if *sid == session_id => {
                        (inner.active_command.take().map(|(_, ctx)| ctx), None)
                    }
                    _ => (None, None),
                };
                let is_loopback = inner
                    .config
                    .polish
                    .as_ref()
                    .is_none_or(|p| p.is_loopback_endpoint());
                (
                    cmd_ctx,
                    edit_text,
                    inner.config.glossary.clone(),
                    inner.config.style.clone(),
                    inner.polish.clone(),
                    is_loopback,
                    inner.config.quick_paste_enabled,
                    inner.config.features.clipboard_learn_enabled,
                    inner.start_window,
                )
            };

            // Separate track for follow-up draft voice edits:
            // rollback context stays under lock in `inner.active_command` until completion/cancel/lock.
            if let Some(base_text) = draft_edit_base_text {
                if !polish_is_loopback || polish.is_none() {
                    let now = rt.now_ms();
                    let snap = {
                        let mut inner = rt.inner.lock().unwrap();
                        let s = inner.state_machine.snapshot(now);
                        if s.phase != SessionPhase::Processing
                            || s.active_session_id != Some(session_id)
                        {
                            return;
                        }
                        let Some((_, CommandContext::DraftEdit(base))) =
                            take_matching_draft_edit(&mut inner, session_id)
                        else {
                            return;
                        };
                        let _ = inner.state_machine.handle(Event::ProcessingFailed {
                            session_id,
                            now_ms: now,
                            error: SessionError::ModelError,
                        });
                        restore_saved_draft(&mut inner, base, now);
                        inner.draft_custom_hint = Some("追说修改仅支持本地整理模型".to_owned());
                        build_ui_snapshot(&inner, now, 0.0)
                    };
                    rt.ui_sink.send(snap);
                    return;
                }
                let provider = polish.unwrap();
                let (sys_prompt, user_content) = build_draft_edit_prompt(&base_text, &asr_text);
                let cleaned = provider
                    .run_chat(&sys_prompt, &user_content)
                    .ok()
                    .and_then(|resp| sanitize_polish_output(&resp.text, &base_text));

                let done_now = rt.now_ms();
                let snap = {
                    let mut inner = rt.inner.lock().unwrap();
                    let s = inner.state_machine.snapshot(done_now);
                    if s.phase != SessionPhase::Processing
                        || s.active_session_id != Some(session_id)
                    {
                        return;
                    }
                    let Some((_, CommandContext::DraftEdit(base))) =
                        take_matching_draft_edit(&mut inner, session_id)
                    else {
                        return;
                    };
                    if let Some(revised_text) = cleaned {
                        let mut updated = base.draft;
                        // Preserve original_text (for Tab) and delivery_attempts (at-most-once auto paste).
                        updated.candidate_text = revised_text;
                        updated.showing_original = false;
                        updated.editing = false;
                        inner.state_machine.restore_pending_draft(updated, done_now);
                        inner.start_window = base.start_window;
                        inner.draft_custom_hint = base.custom_hint;
                        inner.draft_is_quick_ask = base.is_quick_ask;
                        inner.draft_initial_candidate = base.initial_candidate;
                        inner.expanded = true;
                    } else {
                        let _ = inner.state_machine.handle(Event::ProcessingFailed {
                            session_id,
                            now_ms: done_now,
                            error: SessionError::ModelError,
                        });
                        restore_saved_draft(&mut inner, base, done_now);
                        inner.draft_custom_hint = Some("修订失败，已保留原草稿".to_owned());
                    }
                    build_ui_snapshot(&inner, done_now, 0.0)
                };
                rt.ui_sink.send(snap);
                return;
            }

            // Separate track for selection voice commands and offline quick-ask:
            // strictly loopback-only and NEVER auto-pastes or overwrites user selections blindly.
            if let Some(cmd_ctx) = active_command {
                if !polish_is_loopback {
                    let now = rt.now_ms();
                    let snap = {
                        let mut inner = rt.inner.lock().unwrap();
                        let actions = inner.state_machine.handle(Event::ProcessingFailed {
                            session_id,
                            now_ms: now,
                            error: SessionError::ModelError,
                        });
                        inner.transient_notice = Some((
                            "划词指令与本地快问仅支持本地回环模型（不允许发往远端）".to_owned(),
                            now.saturating_add(NOTICE_DURATION_MS),
                        ));
                        apply_notice_actions(&mut inner, &actions, now);
                        build_ui_snapshot(&inner, now, 0.0)
                    };
                    rt.ui_sink.send(snap);
                    return;
                }
                let Some(provider) = polish else {
                    let now = rt.now_ms();
                    let snap = {
                        let mut inner = rt.inner.lock().unwrap();
                        let actions = inner.state_machine.handle(Event::ProcessingFailed {
                            session_id,
                            now_ms: now,
                            error: SessionError::ModelError,
                        });
                        inner.transient_notice = Some((
                            "需要开启本地整理模型".to_owned(),
                            now.saturating_add(NOTICE_DURATION_MS),
                        ));
                        apply_notice_actions(&mut inner, &actions, now);
                        build_ui_snapshot(&inner, now, 0.0)
                    };
                    rt.ui_sink.send(snap);
                    return;
                };

                let (sys_prompt, user_content, original_text, hint, is_quick_ask) = match cmd_ctx {
                    CommandContext::Selection { selected_text } => {
                        let (sys, user) = build_selection_command_prompt(&selected_text, &asr_text);
                        (
                            sys,
                            user,
                            selected_text,
                            "划词结果 · Enter 替换".to_owned(),
                            false,
                        )
                    }
                    CommandContext::QuickAsk => {
                        let (sys, user) = build_quick_ask_prompt(&asr_text);
                        (sys, user, asr_text, "本地快问 · ^C 复制".to_owned(), true)
                    }
                    CommandContext::DraftEdit(_) => unreachable!("handled above"),
                };

                let cleaned = provider
                    .run_chat(&sys_prompt, &user_content)
                    .ok()
                    .and_then(|resp| sanitize_polish_output(&resp.text, ""));

                if !rt.is_active_processing(session_id) {
                    return;
                }

                let Some(result_text) = cleaned else {
                    let now = rt.now_ms();
                    let snap = {
                        let mut inner = rt.inner.lock().unwrap();
                        if let Some((_, CommandContext::DraftEdit(base))) =
                            take_matching_draft_edit(&mut inner, session_id)
                        {
                            let _ = inner.state_machine.handle(Event::ProcessingFailed {
                                session_id,
                                now_ms: now,
                                error: SessionError::ModelError,
                            });
                            restore_saved_draft(&mut inner, base, now);
                            inner.draft_custom_hint = Some("识别失败，已保留原草稿".to_owned());
                        } else {
                            let actions = inner.state_machine.handle(Event::ProcessingFailed {
                                session_id,
                                now_ms: now,
                                error: SessionError::ModelError,
                            });
                            apply_notice_actions(&mut inner, &actions, now);
                        }
                        build_ui_snapshot(&inner, now, 0.0)
                    };
                    rt.ui_sink.send(snap);
                    return;
                };

                let done_now = rt.now_ms();
                let snap = {
                    let mut inner = rt.inner.lock().unwrap();
                    let actions = inner.state_machine.handle(Event::ProcessingCompleted {
                        session_id,
                        now_ms: done_now,
                        original_text,
                        candidate_text: result_text,
                        risk: RiskAssessment::Clear,
                        degrade_reason: None,
                        delivery_plan: DeliveryPlan::manual_only(),
                    });
                    let accepted = actions
                        .iter()
                        .any(|a| matches!(a, Action::Notify(Notice::DraftReady { .. })));
                    if accepted && inner.state_machine.phase() == SessionPhase::PendingDraft {
                        inner.expanded = true;
                        inner.draft_initial_candidate = None;
                        inner.draft_custom_hint = Some(hint);
                        inner.draft_is_quick_ask = is_quick_ask;
                    }
                    apply_notice_actions(&mut inner, &actions, done_now);
                    build_ui_snapshot(&inner, done_now, 0.0)
                };
                rt.ui_sink.send(snap);
                return;
            }

            let pipeline = run_pipeline_with_options(
                &asr_text,
                &glossary,
                polish.as_deref(),
                &style,
                polish_is_loopback,
            );
            let delivery_plan = rt
                .delivery
                .evaluate_preconditions(quick_paste_enabled, start_window.as_ref());

            let done_now = rt.now_ms();
            let candidate_chars = pipeline.candidate_text.chars().count() as u64;
            let has_candidate = !pipeline.candidate_text.trim().is_empty();
            let (paste_cmd, stats_to_save, snap) = {
                let mut inner = rt.inner.lock().unwrap();
                let actions = inner.state_machine.handle(Event::ProcessingCompleted {
                    session_id,
                    now_ms: done_now,
                    original_text: pipeline.original_text,
                    candidate_text: pipeline.candidate_text,
                    risk: pipeline.risk,
                    degrade_reason: pipeline.degrade_reason,
                    delivery_plan,
                });
                let paste_cmd = actions.iter().find_map(|a| match a {
                    Action::AttemptSinglePaste { session_id, text } => {
                        Some((*session_id, text.clone()))
                    }
                    _ => None,
                });
                let completed_valid = actions.iter().any(|a| {
                    matches!(
                        a,
                        Action::AttemptSinglePaste { .. }
                            | Action::Notify(Notice::DraftReady { .. })
                    )
                });
                let stats_to_save = if completed_valid && has_candidate {
                    let today = today_local_date_string();
                    inner
                        .stats
                        .record_dictation(&today, candidate_chars, audio_ms);
                    inner
                        .stats_path
                        .clone()
                        .map(|path| (path, inner.stats.clone()))
                } else {
                    None
                };
                if completed_valid && let Some(draft) = inner.state_machine.pending_draft() {
                    inner.draft_initial_candidate = Some(draft.candidate_text.clone());
                    inner.draft_custom_hint = None;
                    inner.draft_is_quick_ask = false;
                    if inner.config.auto_expand_draft {
                        inner.expanded = true;
                    }
                }
                apply_notice_actions(&mut inner, &actions, done_now);
                (
                    paste_cmd,
                    stats_to_save,
                    build_ui_snapshot(&inner, done_now, 0.0),
                )
            };
            rt.ui_sink.send(snap);
            if let Some((path, snapshot)) = stats_to_save {
                let _ = snapshot.save_to_file_atomic(&path);
            }

            if let Some((sid, text)) = paste_cmd {
                // Re-verify the session is still active in Delivering state before touching clipboard or sending Ctrl+v.
                let still_delivering = {
                    let inner = rt.inner.lock().unwrap();
                    let snap = inner.state_machine.snapshot(rt.now_ms());
                    snap.active_session_id == Some(sid) && snap.phase == SessionPhase::Delivering
                };
                if !still_delivering {
                    return;
                }
                let baseline_clipboard = if clipboard_learn_enabled {
                    rt.delivery.read_plain_clipboard_text()
                } else {
                    None
                };
                let outcome = rt.delivery.attempt_single_paste(&text);
                let fin_now = rt.now_ms();
                let fin_snap = {
                    let mut inner = rt.inner.lock().unwrap();
                    let actions = inner.state_machine.handle(Event::DeliveryFinished {
                        session_id: sid,
                        now_ms: fin_now,
                        outcome,
                    });
                    let accepted = !actions.is_empty()
                        && !actions.iter().any(|a| {
                            matches!(a, Action::Notify(Notice::StaleResultDiscarded { .. }))
                        });
                    if accepted && matches!(outcome, miaotype_core::DeliveryOutcome::Dispatched) {
                        inner.dispatched_capsule_until_ms =
                            Some(fin_now.saturating_add(DISPATCHED_CAPSULE_DURATION_MS));
                        if clipboard_learn_enabled {
                            inner.post_paste_watch = Some(PostPasteWatch {
                                pasted_text: text,
                                baseline_clipboard,
                                expires_at_ms: fin_now.saturating_add(POST_PASTE_WATCH_MS),
                                tick_counter: 0,
                            });
                        }
                    }
                    if accepted && inner.state_machine.phase() == SessionPhase::Idle {
                        inner.start_window = None;
                        inner.draft_initial_candidate = None;
                        inner.draft_custom_hint = None;
                        inner.draft_is_quick_ask = false;
                    }
                    apply_notice_actions(&mut inner, &actions, fin_now);
                    build_ui_snapshot(&inner, fin_now, 0.0)
                };
                rt.ui_sink.send(fin_snap);
            }
        });
    }

    fn is_active_processing(&self, session_id: SessionId) -> bool {
        let now = self.now_ms();
        let inner = self.inner.lock().unwrap();
        let snap = inner.state_machine.snapshot(now);
        snap.phase == SessionPhase::Processing && snap.active_session_id == Some(session_id)
    }
}

fn take_matching_draft_edit(
    inner: &mut RuntimeInner,
    session_id: SessionId,
) -> Option<(SessionId, CommandContext)> {
    if matches!(
        &inner.active_command,
        Some((sid, CommandContext::DraftEdit(_))) if *sid == session_id
    ) {
        inner.active_command.take()
    } else {
        None
    }
}

fn restore_saved_draft(inner: &mut RuntimeInner, base: SavedBaseDraft, now_ms: u64) {
    inner
        .state_machine
        .restore_pending_draft(base.draft, now_ms);
    inner.start_window = base.start_window;
    inner.draft_custom_hint = base.custom_hint;
    inner.draft_is_quick_ask = base.is_quick_ask;
    inner.draft_initial_candidate = base.initial_candidate;
    inner.expanded = true;
    inner.preparing_started_at = None;
}

fn build_polish_provider(config: &Config) -> Option<Arc<dyn PolishProvider>> {
    let pc = config.polish.as_ref()?;
    if !pc.enabled {
        return None;
    }
    OpenAiCompatibleProvider::from_config(pc)
        .ok()
        .map(|p| Arc::new(p) as Arc<dyn PolishProvider>)
}

fn apply_notice_actions(inner: &mut RuntimeInner, actions: &[Action], now_ms: u64) {
    for action in actions {
        let Action::Notify(notice) = action else {
            continue;
        };
        let msg = match notice {
            Notice::Cancelled => Some("已取消"),
            Notice::Blocked(BlockedReason::Busy) => Some("处理中 · 请稍候"),
            Notice::Blocked(BlockedReason::PendingDraftExists) => {
                Some("存在待取草稿 · 请先处理或丢弃")
            }
            Notice::Blocked(BlockedReason::SensitiveOrLocked) => Some("敏感场景已阻止"),
            Notice::Blocked(BlockedReason::ModelNotReady) => Some("模型未就绪"),
            Notice::Blocked(BlockedReason::AudioUnavailable) => Some("音频不可用"),
            Notice::SessionError(SessionError::NoSpeechDetected) => Some("未检测到人声"),
            Notice::SessionError(SessionError::AudioDeviceError) => Some("麦克风设备异常"),
            Notice::SessionError(SessionError::ModelError) => Some("本地识别失败"),
            Notice::RecordingLimitReached => Some("已达 60s 上限 · 转为待取草稿"),
            Notice::DraftCopyFailedRetained => Some("复制失败 · 草稿已保留"),
            Notice::SelectionCopiedRetained => Some("已复制选区 · 草稿保留"),
            Notice::PasteUnknownNeedsCheck(_) => Some("粘贴状态未知 · 请确认或查看草稿"),
            Notice::PasteBlockedKeptDraft(_) => Some("未满足粘贴条件 · 草稿已保留"),
            Notice::DraftCopied => Some("已复制草稿"),
            Notice::DraftDiscarded => Some("已丢弃草稿"),
            Notice::DraftExpired => Some("草稿已到期清理"),
            Notice::ClearedForPrivacy => None,
            _ => None,
        };
        if let Some(text) = msg {
            inner.transient_notice =
                Some((text.to_owned(), now_ms.saturating_add(NOTICE_DURATION_MS)));
        }
    }
}

fn build_ui_snapshot(inner: &RuntimeInner, now_ms: u64, live_rms: f32) -> UiSnapshot {
    let status = inner.state_machine.snapshot(now_ms);

    // 1. Expanded draft bar takes precedence while a pending draft is open.
    if inner.expanded
        && let Some(draft) = inner.state_machine.pending_draft()
    {
        let risk_summaries: Vec<String> = draft
            .risk
            .findings()
            .iter()
            .map(|f| f.summary().to_owned())
            .collect();
        let pending_hint = if risk_summaries.is_empty() {
            inner
                .draft_custom_hint
                .clone()
                .or_else(|| pending_reason_hint(draft.pending_reason).map(str::to_owned))
        } else {
            None
        };
        let suggested_alias = if !draft.showing_original {
            inner
                .draft_initial_candidate
                .as_deref()
                .and_then(|initial| extract_learned_alias(initial, &draft.candidate_text))
                .filter(|(from, to)| {
                    inner.config.glossary.aliases.get(from).map(String::as_str) != Some(to.as_str())
                })
        } else {
            None
        };
        let delivery_attempts = if inner.draft_is_quick_ask {
            draft.delivery_attempts.max(1)
        } else {
            draft.delivery_attempts
        };
        return UiSnapshot::ExpandedDraftBar {
            text: draft.active_text().to_owned(),
            original_text: draft.original_text.clone(),
            showing_original: draft.showing_original,
            risk_summaries,
            pending_hint,
            suggested_alias,
            remaining_ttl_secs: draft.remaining_ttl_ms.div_ceil(1_000),
            editing: draft.editing,
            delivery_attempts,
        };
    }

    // 2. Active session capsules.
    match status.phase {
        // PRD §3.2: never show "recording" before the first audio frame arrives.
        SessionPhase::Preparing => UiSnapshot::CapsuleNotice {
            text: "准备中…".to_owned(),
        },
        SessionPhase::Recording => UiSnapshot::CapsuleRecording {
            elapsed_secs: status.recording_elapsed_ms.unwrap_or(0) / 1_000,
            rms: live_rms,
            mode_label: inner
                .active_command
                .as_ref()
                .filter(|(sid, _)| Some(*sid) == status.active_session_id)
                .map(|(_, c)| c.mode_label().to_owned()),
        },
        SessionPhase::Processing | SessionPhase::Delivering => UiSnapshot::CapsuleProcessing,
        SessionPhase::PendingDraft => {
            if let Some(draft) = inner.state_machine.pending_draft() {
                UiSnapshot::CapsulePending {
                    remaining_ttl_secs: draft.remaining_ttl_ms.div_ceil(1_000),
                    risk_flagged: draft.risk.is_flagged(),
                }
            } else {
                UiSnapshot::Hidden
            }
        }
        SessionPhase::Idle => {
            if let Some((from, to, expires_at)) = &inner.learn_suggestion
                && now_ms < *expires_at
            {
                return UiSnapshot::CapsuleLearnSuggestion {
                    from: from.clone(),
                    to: to.clone(),
                };
            }
            if let Some(recent) = inner.state_machine.recent_draft()
                && inner
                    .dispatched_capsule_until_ms
                    .is_some_and(|until| now_ms < until)
            {
                return UiSnapshot::CapsuleDispatched {
                    remaining_ttl_secs: recent.remaining_ttl_ms.div_ceil(1_000),
                };
            }
            if let Some((text, expires_at)) = &inner.transient_notice
                && now_ms < *expires_at
            {
                return UiSnapshot::CapsuleNotice { text: text.clone() };
            }
            UiSnapshot::Hidden
        }
    }
}

fn pending_reason_hint(reason: miaotype_core::NotSentReason) -> Option<&'static str> {
    use miaotype_core::NotSentReason;
    match reason {
        NotSentReason::NonTextClipboard => Some("剪贴板含图片/文件"),
        NotSentReason::ClipboardUncertain => Some("剪贴板不确定"),
        NotSentReason::TerminalTarget => Some("终端保护"),
        NotSentReason::FocusChanged => Some("焦点已切换"),
        NotSentReason::UncertainTarget => Some("目标未知"),
        NotSentReason::RecordingLimitReached => Some("已达 60s 上限"),
        NotSentReason::PolishDegraded => Some("整理已降级"),
        NotSentReason::AlreadyAttempted => Some("已发出粘贴"),
        NotSentReason::QuickPasteDisabled | NotSentReason::RiskFlagged => None,
    }
}
