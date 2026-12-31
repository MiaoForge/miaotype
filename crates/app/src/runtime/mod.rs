//! Daemon runtime orchestrating audio capture, ASR, optional polishing,
//! delivery preconditions, IPC commands, and GTK4 UI snapshots.

mod delivery;
mod session;
mod snapshot;
mod types;

pub use types::{
    AsrEngineStatus, AsrLoaderFn, ClockFn, DraftCapabilities, NoopUiSink, RuntimeDeps, UiCommand,
    UiSink, UiSnapshot, default_monotonic_clock,
};

use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

use crate::lock_screen::{LockScreenState, LockStateFlag};
use crate::mpris::{MprisController, NoopMprisController};
use miaotype_asr::AsrEngine;
use miaotype_audio::AudioCapture;
use miaotype_core::{
    Config, Event, Notice, SessionStateMachine, StateMachineConfig, UsageStats,
    save_config_to_toml_file,
};
use miaotype_delivery::DeliveryBackend;
use miaotype_ipc::{IpcRequest, IpcResponse};

use delivery::evaluate_draft_paste_permission;
use snapshot::{apply_notice_actions, build_polish_provider, build_ui_snapshot_inner};
use types::{ACCEPT_POLL_MS, DELAYED_PASTE_FOCUS_MS, NOTICE_DURATION_MS, RuntimeInner};

#[derive(Clone)]
pub struct DaemonRuntime {
    inner: Arc<Mutex<RuntimeInner>>,
    audio: Arc<dyn AudioCapture>,
    asr_slot: Arc<RwLock<(Arc<dyn AsrEngine>, AsrEngineStatus)>>,
    asr_loader: Option<AsrLoaderFn>,
    asr_reload_gen: Arc<AtomicU64>,
    delivery: Arc<dyn DeliveryBackend>,
    mpris: Arc<dyn MprisController>,
    ui_sink: Arc<dyn UiSink>,
    clock: ClockFn,
    live_rms_bits: Arc<AtomicU32>,
    open_settings_requested: Arc<AtomicBool>,
    lock_state: LockStateFlag,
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
        let initial_asr_status = AsrEngineStatus::Ready {
            model_dir: deps.config.model_dir.clone(),
        };
        let paste_trigger_ready = deps.delivery.probe_capabilities().quick_paste_ready;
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
                start_clipboard_fp: None,
                paste_trigger_ready,
                expanded: false,
                draft_initial_candidate: None,
                draft_custom_hint: None,
                draft_is_quick_ask: false,
                last_draft_edit_undo: None,
                next_watch_id: 1,
                post_paste_watch: None,
                learn_suggestion: None,
                transient_notice: None,
                dispatched_capsule_until_ms: None,
            })),
            audio: deps.audio,
            asr_slot: Arc::new(RwLock::new((deps.asr, initial_asr_status))),
            asr_loader: None,
            asr_reload_gen: Arc::new(AtomicU64::new(0)),
            delivery: deps.delivery,
            mpris: Arc::new(NoopMprisController),
            ui_sink: deps.ui_sink,
            clock: deps.clock,
            live_rms_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            open_settings_requested: Arc::new(AtomicBool::new(false)),
            lock_state: LockStateFlag::default(),
        }
    }

    /// Override the initial live [`AsrEngineStatus`] (used when startup ASR failed or is unconfigured).
    pub fn with_asr_status(self, status: AsrEngineStatus) -> Self {
        if let Ok(mut guard) = self.asr_slot.write() {
            guard.1 = status;
        }
        self
    }

    /// Attach a dynamic ASR loader invoked when `model_dir` / runtime / threads / glossary change.
    pub fn with_asr_loader(mut self, loader: AsrLoaderFn) -> Self {
        self.asr_loader = Some(loader);
        self
    }

    /// Return the current live [`AsrEngineStatus`].
    pub fn asr_engine_status(&self) -> AsrEngineStatus {
        self.asr_slot
            .read()
            .map(|g| g.1.clone())
            .unwrap_or_else(|_| AsrEngineStatus::LoadFailed("ASR 锁异常".to_owned()))
    }

    fn current_asr_engine(&self) -> (Arc<dyn AsrEngine>, AsrEngineStatus) {
        let g = self.asr_slot.read().unwrap();
        (Arc::clone(&g.0), g.1.clone())
    }

    /// Attach a custom [`MprisController`] (defaults to [`NoopMprisController`]).
    pub fn with_mpris(mut self, mpris: Arc<dyn MprisController>) -> Self {
        self.mpris = mpris;
        self
    }

    /// Share the lock-free tri-state session lock flag updated by the logind watcher.
    pub fn lock_state_flag(&self) -> LockStateFlag {
        self.lock_state.clone()
    }

    /// Convenience helper for tests/callers to toggle `Locked` / `Unlocked`.
    pub fn set_session_locked(&self, locked: bool) {
        self.lock_state.store(if locked {
            LockScreenState::Locked
        } else {
            LockScreenState::Unlocked
        });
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
        let paste_ready = self.delivery.probe_capabilities().quick_paste_ready;
        let now = self.now_ms();
        let (should_reload_asr, next_for_asr, snap) = {
            let mut inner = self.inner.lock().unwrap();
            let polish_cfg_changed = inner.config.polish != next.polish;
            let asr_cfg_changed = inner.config.model_dir != next.model_dir
                || inner.config.asr_runtime_lib != next.asr_runtime_lib
                || inner.config.asr_num_threads != next.asr_num_threads
                || inner.config.glossary.terms != next.glossary.terms;
            let asr_needs_init = !self.asr_engine_status().is_ready() && next.model_dir.is_some();
            let should_reload = self.asr_loader.is_some() && (asr_cfg_changed || asr_needs_init);
            let next_clone = if should_reload {
                Some(next.clone())
            } else {
                None
            };
            let next_polish = if polish_cfg_changed {
                Some(build_polish_provider(&next))
            } else {
                None
            };
            inner.state_machine.update_config(StateMachineConfig {
                recording_max_ms: next.recording_max_secs.saturating_mul(1_000),
                draft_ttl_ms: next.draft_ttl_secs.saturating_mul(1_000),
            });
            inner.config = next;
            if let Some(rebuilt) = next_polish {
                inner.polish = rebuilt;
            }
            inner.paste_trigger_ready = paste_ready;
            let snap = if inner.expanded {
                Some(self.build_ui_snapshot(&inner, now, self.current_rms()))
            } else {
                None
            };
            (should_reload, next_clone, snap)
        };
        if let Some(s) = snap {
            self.ui_sink.send(s);
        }
        if should_reload_asr
            && let (Some(loader), Some(cfg_for_asr)) = (self.asr_loader.clone(), next_for_asr)
        {
            let reload_gen = self.asr_reload_gen.fetch_add(1, Ordering::AcqRel) + 1;
            if let Ok(mut guard) = self.asr_slot.write() {
                guard.1 = AsrEngineStatus::Loading;
            }
            let slot = Arc::clone(&self.asr_slot);
            let gen_counter = Arc::clone(&self.asr_reload_gen);
            let _ = thread::Builder::new()
                .name("miaotype-asr-reload".to_owned())
                .spawn(move || {
                    let (engine, status) = loader(&cfg_for_asr);
                    if gen_counter.load(Ordering::Acquire) == reload_gen
                        && let Ok(mut guard) = slot.write()
                    {
                        *guard = (engine, status);
                    }
                });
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
            UiCommand::StopRecording => {
                let _ = self.trigger_stop();
            }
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
                    self.build_ui_snapshot(&inner, now, self.current_rms())
                };
                self.ui_sink.send(snap);
            }
            UiCommand::RequestDelayedPaste => {
                let now = self.now_ms();
                let paste_ready = self.delivery.probe_capabilities().quick_paste_ready;
                let decision = {
                    let mut inner = self.inner.lock().unwrap();
                    inner.paste_trigger_ready = paste_ready;
                    if inner.state_machine.pending_draft().is_none() {
                        None
                    } else if let Err(reason) =
                        evaluate_draft_paste_permission(&inner, &self.lock_state)
                    {
                        inner.draft_custom_hint = Some(reason.to_owned());
                        inner.expanded = true;
                        Some(Err(reason))
                    } else {
                        let _ = inner.state_machine.handle(Event::DraftSetEditing {
                            now_ms: now,
                            editing: false,
                        });
                        inner.expanded = false;
                        inner.transient_notice = None;
                        Some(Ok(()))
                    }
                };
                match decision {
                    None => return,
                    Some(Err(_)) => {
                        // Never hide the draft bar when explicit paste is not permitted;
                        // refresh inline feedback so the user can copy with Ctrl+C.
                        let snap = {
                            let inner = self.inner.lock().unwrap();
                            self.build_ui_snapshot(&inner, now, self.current_rms())
                        };
                        self.ui_sink.send(snap);
                        return;
                    }
                    Some(Ok(())) => {}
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
                    self.build_ui_snapshot(&inner, now, self.current_rms())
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
                    self.build_ui_snapshot(&inner, now, self.current_rms())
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
                    self.build_ui_snapshot(&inner, now, self.current_rms())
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
                    self.build_ui_snapshot(&inner, now, self.current_rms())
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
                    self.build_ui_snapshot(&inner, now, self.current_rms())
                };
                self.ui_sink.send(snap);
            }
            UiCommand::ToggleDraftVoiceEdit => {
                let _ = self.trigger_draft_voice_edit();
            }
            UiCommand::UndoDraftVoiceEdit => {
                self.trigger_undo_draft_voice_edit();
            }
            UiCommand::SensitiveOrLock => self.trigger_sensitive_or_lock(),
        }
    }

    /// Stop active capture, clear in-memory drafts, and hide the UI.
    pub fn shutdown(&self) {
        let handle = {
            let mut inner = self.inner.lock().unwrap();
            let _ = inner.state_machine.handle(Event::SensitiveOrLock {
                now_ms: self.now_ms(),
            });
            inner.clear_all_ephemeral()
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
            self.build_ui_snapshot(&inner, now, self.current_rms())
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

    fn build_ui_snapshot(&self, inner: &RuntimeInner, now_ms: u64, live_rms: f32) -> UiSnapshot {
        build_ui_snapshot_inner(inner, &self.lock_state, now_ms, live_rms)
    }
}
