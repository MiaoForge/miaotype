//! Platform-neutral daemon runtime orchestrating audio capture, ASR, optional
//! polishing, delivery preconditions, IPC request dispatch, and typed UI snapshots.
//!
//! Contains zero GUI (`gtk4` / `tauri`) and zero Linux-desktop (`zbus` / `ksni` /
//! `signal-hook` / Unix socket) dependencies.

mod capabilities;
mod delivery;
pub mod overlay;
mod platform;
mod session;
pub mod settings_window;
mod snapshot;
pub mod try_dictate;
mod types;

pub use capabilities::{
    CapabilityEntry, CapabilityStatus, FocusScope, OverlaySupport, PermissionState,
    PlatformCapabilityInput, PlatformCapabilityReport, SelectionProbe, ShortcutState,
    evaluate_platform_capabilities,
};
pub use platform::{
    FocusedTextObservation, FocusedTextObserver, LockScreenState, LockStateFlag, MprisController,
    NoopFocusedTextObserver, NoopMprisController, PausedPlayer,
};
pub use try_dictate::{
    DEFAULT_TRY_DICTATE_MAX_MS, TryAsrLoaderFn, TryDictateController, TryDictatePhase,
    TryDictateSnapshot, TryLockCheckFn, load_local_sherpa_asr,
};
pub use types::{
    AsrEngineStatus, AsrLoaderFn, ClockFn, DraftCapabilities, NoopUiSink, RuntimeDeps, UiCommand,
    UiSink, UiSnapshot, default_monotonic_clock,
};

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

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
use types::{DELAYED_PASTE_FOCUS_MS, NOTICE_DURATION_MS, RuntimeInner};

type AsrSlot = Arc<RwLock<(Arc<dyn AsrEngine>, AsrEngineStatus, Vec<String>)>>;

#[derive(Clone)]
pub struct DaemonRuntime {
    inner: Arc<Mutex<RuntimeInner>>,
    learning_io_lock: Arc<Mutex<()>>,
    audio: Arc<dyn AudioCapture>,
    asr_slot: AsrSlot,
    asr_loader: Option<AsrLoaderFn>,
    asr_reload_gen: Arc<AtomicU64>,
    delivery: Arc<dyn DeliveryBackend>,
    mpris: Arc<dyn MprisController>,
    focused_text: Arc<dyn FocusedTextObserver>,
    ui_sink: Arc<dyn UiSink>,
    clock: ClockFn,
    live_rms_bits: Arc<AtomicU32>,
    snapshot_seq: Arc<AtomicU64>,
    open_settings_requested: Arc<AtomicBool>,
    lock_state: LockStateFlag,
}

/// After any learning management operation (reload / revoke / ignore / clear),
/// prune ephemeral context clues and suppress any in-flight `pending_disambig_clicks`
/// whose rule was invalidated so a subsequent `CopyFull` can never resurrect it.
fn reconcile_in_memory_disambig_after_learning_change(inner: &mut crate::types::RuntimeInner) {
    let manual_glossary = inner.config.glossary.clone();
    inner
        .context_prefs
        .retain_learning_store(&inner.learning, &manual_glossary);
    let learning = &inner.learning;
    let mut suppressed = Vec::new();
    inner.pending_disambig_clicks.retain(|click| {
        let nf = miaotype_core::normalize_learning_key(&click.from);
        let still_valid = learning.rules.values().any(|r| {
            r.state == miaotype_core::LearningRuleState::Candidate
                && !r.auto_promotable
                && miaotype_core::normalize_learning_key(&r.from) == nf
                && r.to.trim() == click.chosen_to.trim()
                && !learning.is_ignored(&r.from, &r.to)
                && !learning.is_source_blocked(&r.from)
        });
        if !still_valid {
            suppressed.push((nf, click.chosen_to.trim().to_owned()));
        }
        still_valid
    });
    for pair in suppressed {
        inner.clicked_disambig_pairs.insert(pair);
    }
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
        let learning_path = deps
            .stats_path
            .as_deref()
            .and_then(|p| p.parent())
            .map(|dir| dir.join("learning.json"));
        let (mut learning, learning_disk_raw, learning_load_failed) = match learning_path.as_deref()
        {
            Some(path) => match miaotype_core::LearningStore::read_raw_optional(path) {
                Ok(None) => (miaotype_core::LearningStore::default(), None, false),
                Ok(Some(raw)) => match miaotype_core::LearningStore::from_json_bytes(&raw) {
                    Ok(store) => (store, Some(raw), false),
                    Err(_) => {
                        // Fail closed: pause auto-observation and never overwrite the corrupt file
                        // while keeping normal dictation and manual config.toml fully usable.
                        let safe = miaotype_core::LearningStore {
                            paused: true,
                            ..Default::default()
                        };
                        (safe, Some(raw), true)
                    }
                },
                Err(_) => {
                    let safe = miaotype_core::LearningStore {
                        paused: true,
                        ..Default::default()
                    };
                    (safe, None, true)
                }
            },
            None => (miaotype_core::LearningStore::default(), None, false),
        };
        if !learning_load_failed {
            let _ = learning.reconcile_with_manual(&deps.config.glossary, None);
        }
        let last_asr_hotwords = miaotype_core::select_hotwords(
            &deps.config.glossary,
            Some(&learning),
            deps.config.glossary.scene,
            None,
            deps.config.glossary.hotword_budget,
        );
        let last_asr_hotwords_for_slot = last_asr_hotwords.clone();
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
                learning_path,
                learning,
                context_prefs: miaotype_core::ContextPreferenceCache::new(),
                learning_gen: 0,
                learning_disk_raw,
                learning_load_failed,
                last_asr_hotwords,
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
                clicked_disambig_pairs: std::collections::BTreeSet::new(),
                pending_disambig_clicks: Vec::new(),
                last_draft_edit_undo: None,
                active_repolish: None,
                next_repolish_gen: 0,
                next_snapshot_seq: 0,
                next_watch_id: 1,
                seen_learning_events: Vec::new(),
                post_paste_watch: None,
                learn_suggestion: None,
                transient_notice: None,
                dispatched_capsule_until_ms: None,
            })),
            learning_io_lock: Arc::new(Mutex::new(())),
            audio: deps.audio,
            asr_slot: Arc::new(RwLock::new((
                deps.asr,
                initial_asr_status,
                last_asr_hotwords_for_slot,
            ))),
            asr_loader: None,
            asr_reload_gen: Arc::new(AtomicU64::new(0)),
            delivery: deps.delivery,
            mpris: Arc::new(NoopMprisController),
            focused_text: Arc::new(NoopFocusedTextObserver),
            ui_sink: deps.ui_sink,
            clock: deps.clock,
            live_rms_bits: Arc::new(AtomicU32::new(0.0f32.to_bits())),
            snapshot_seq: Arc::new(AtomicU64::new(0)),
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

    pub(crate) fn current_asr_engine_with_hotwords(
        &self,
    ) -> (Arc<dyn AsrEngine>, AsrEngineStatus, Vec<String>) {
        let g = self.asr_slot.read().unwrap();
        (Arc::clone(&g.0), g.1.clone(), g.2.clone())
    }

    /// Attach a custom [`MprisController`] (defaults to [`NoopMprisController`]).
    pub fn with_mpris(mut self, mpris: Arc<dyn MprisController>) -> Self {
        self.mpris = mpris;
        self
    }

    /// Attach an opt-in [`FocusedTextObserver`] (e.g. Linux AT-SPI2) for post-paste
    /// in-place edit learning without requiring `Ctrl+C`.
    pub fn with_focused_text_observer(mut self, observer: Arc<dyn FocusedTextObserver>) -> Self {
        self.focused_text = observer;
        self
    }

    /// Share the lock-free tri-state session lock flag updated by the host session monitor.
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

    pub(crate) fn allocate_snapshot_seq(&self, inner: &mut RuntimeInner) -> u64 {
        inner.next_snapshot_seq = inner.next_snapshot_seq.saturating_add(1);
        let seq = inner.next_snapshot_seq;
        self.snapshot_seq.store(seq, Ordering::Release);
        seq
    }

    pub(crate) fn emit_snapshot(&self, sequenced: (u64, UiSnapshot)) {
        self.ui_sink.send_sequenced(sequenced.0, sequenced.1);
    }

    /// Latest allocated snapshot sequence number (`0` before any snapshot is emitted).
    pub fn snapshot_seq(&self) -> u64 {
        self.snapshot_seq.load(Ordering::Acquire)
    }

    pub(crate) fn resume_mpris_async(&self) {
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

    /// Return the currently selected ASR hotword list within `glossary.hotword_budget`.
    pub fn selected_asr_hotwords(&self) -> Vec<String> {
        self.inner.lock().unwrap().last_asr_hotwords.clone()
    }

    /// Resolve the effective dictation scene using only the manual choice and (when
    /// explicitly opted in via `auto_scene_enabled`) the coarse target window class.
    /// Never reads window titles or body text.
    pub fn resolve_scene_for_window(
        manual: miaotype_core::DictationScene,
        auto_enabled: bool,
        window: Option<&miaotype_delivery::WindowRef>,
    ) -> miaotype_core::DictationScene {
        if !auto_enabled {
            return manual;
        }
        if manual != miaotype_core::DictationScene::General {
            return manual;
        }
        match window.map(|w| w.class) {
            Some(miaotype_delivery::WindowClass::Terminal) => miaotype_core::DictationScene::Linux,
            _ => manual,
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

    /// Evaluate a conservative live capability report by combining host probe facts
    /// with the runtime's authoritative lock state, config switches, and delivery probe.
    pub fn platform_capabilities(
        &self,
        mut input: PlatformCapabilityInput,
    ) -> PlatformCapabilityReport {
        let caps = self.delivery.probe_capabilities();
        let (
            quick_paste_enabled,
            window_level_paste,
            global_shortcuts_enabled,
            media_pause_enabled,
        ) = {
            let inner = self.inner.lock().unwrap();
            (
                inner.config.quick_paste_enabled,
                inner.config.window_level_paste,
                inner.config.features.global_shortcuts_portal_enabled,
                inner.config.features.mpris_pause_enabled,
            )
        };
        input.lock_monitor_state = self.lock_state.load();
        input.quick_paste_enabled = quick_paste_enabled;
        input.window_level_paste_enabled = window_level_paste;
        input.global_shortcuts_enabled = global_shortcuts_enabled;
        input.media_pause_enabled = media_pause_enabled;
        if !caps.wayland_display {
            input.display_session_available = false;
        }
        if !caps.quick_paste_ready {
            input.paste_trigger_available = false;
        }
        if !caps.wl_copy_available || !caps.wl_paste_available {
            input.clipboard_tools_available = false;
        }
        evaluate_platform_capabilities(&input)
    }

    /// Return a cloned snapshot of the current in-memory [`LearningStore`].
    pub fn learning_snapshot(&self) -> miaotype_core::LearningStore {
        self.inner.lock().unwrap().learning.clone()
    }

    /// Return the resolved `learning.json` path backing this daemon, if configured.
    pub fn learning_path(&self) -> Option<std::path::PathBuf> {
        self.inner.lock().unwrap().learning_path.clone()
    }

    /// Return the resolved `config.toml` path backing this daemon, if configured.
    pub fn config_path(&self) -> Option<std::path::PathBuf> {
        self.inner.lock().unwrap().config_path.clone()
    }

    /// Return `true` if `learning.json` failed to parse on startup and is frozen
    /// until repaired and reloaded via [`Self::reload_learning_from_disk`].
    pub fn is_learning_corrupted(&self) -> bool {
        self.inner.lock().unwrap().learning_load_failed
    }

    /// Commit an automatic learning update only if `learning_gen` still matches
    /// `expected_gen`, preventing stale observations from overwriting newer CLI/UI
    /// changes. Persists `learning.json` before mutating memory so write failures
    /// never report success or leave memory ahead of disk.
    ///
    /// Returns `Ok(true)` if persisted & committed, `Ok(false)` if skipped as stale or externally updated.
    pub(crate) fn commit_learning_update(
        &self,
        expected_gen: u64,
        next: miaotype_core::LearningStore,
    ) -> Result<bool, String> {
        let _io_guard = self.learning_io_lock.lock().unwrap();
        let (current_gen, learning_path, load_failed, expected_raw) = {
            let inner = self.inner.lock().unwrap();
            (
                inner.learning_gen,
                inner.learning_path.clone(),
                inner.learning_load_failed,
                inner.learning_disk_raw.clone(),
            )
        };
        if load_failed || current_gen != expected_gen {
            return Ok(false);
        }
        let Some(path) = learning_path.as_deref() else {
            let mut inner = self.inner.lock().unwrap();
            if inner.learning_load_failed || inner.learning_gen != expected_gen {
                return Ok(false);
            }
            inner.learning = next;
            inner.learning_gen = inner.learning_gen.wrapping_add(1);
            return Ok(true);
        };

        enum CommitOutcome {
            Saved(Vec<u8>),
            ExternalUpdated {
                store: Box<miaotype_core::LearningStore>,
                raw: Option<Vec<u8>>,
            },
            ExternalCorrupted {
                raw: Option<Vec<u8>>,
            },
        }

        let outcome = miaotype_core::LearningStore::with_file_lock(path, || {
            let disk_raw = miaotype_core::LearningStore::read_raw_optional(path)?;
            if disk_raw != expected_raw {
                return match disk_raw {
                    None => Ok(CommitOutcome::ExternalUpdated {
                        store: Box::default(),
                        raw: None,
                    }),
                    Some(bytes) => match miaotype_core::LearningStore::from_json_bytes(&bytes) {
                        Ok(store) => Ok(CommitOutcome::ExternalUpdated {
                            store: Box::new(store),
                            raw: Some(bytes),
                        }),
                        Err(_) => Ok(CommitOutcome::ExternalCorrupted { raw: Some(bytes) }),
                    },
                };
            }
            let saved_bytes = next.save_atomic_bytes(path)?;
            Ok(CommitOutcome::Saved(saved_bytes))
        })?;

        let now = self.now_ms();
        match outcome {
            CommitOutcome::Saved(saved_bytes) => {
                let mut inner = self.inner.lock().unwrap();
                if inner.learning_load_failed || inner.learning_gen != expected_gen {
                    return Ok(false);
                }
                inner.learning = next;
                inner.learning_disk_raw = Some(saved_bytes);
                inner.learning_gen = inner.learning_gen.wrapping_add(1);
                Ok(true)
            }
            CommitOutcome::ExternalUpdated { mut store, raw } => {
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    let _ = store.reconcile_with_manual(&inner.config.glossary, None);
                    let paused = store.paused;
                    inner.learning = *store;
                    inner.learning_disk_raw = raw;
                    inner.learning_load_failed = false;
                    inner.learning_gen = inner.learning_gen.wrapping_add(1);
                    if paused {
                        inner.post_paste_watch = None;
                        inner.learn_suggestion = None;
                    }
                    if inner.expanded || paused {
                        Some(self.build_ui_snapshot(&mut inner, now, self.current_rms()))
                    } else {
                        None
                    }
                };
                if let Some(s) = snap {
                    self.emit_snapshot(s);
                }
                Ok(false)
            }
            CommitOutcome::ExternalCorrupted { raw } => {
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    inner.learning = miaotype_core::LearningStore {
                        paused: true,
                        ..Default::default()
                    };
                    inner.learning_disk_raw = raw;
                    inner.learning_load_failed = true;
                    inner.learning_gen = inner.learning_gen.wrapping_add(1);
                    inner.post_paste_watch = None;
                    inner.learn_suggestion = None;
                    if inner.expanded {
                        Some(self.build_ui_snapshot(&mut inner, now, self.current_rms()))
                    } else {
                        None
                    }
                };
                if let Some(s) = snap {
                    self.emit_snapshot(s);
                }
                Ok(false)
            }
        }
    }

    /// Reconcile automatic learning rules against the current manual glossary and
    /// persist `learning.json` if any rule was superseded or frozen to `Conflict`.
    pub(crate) fn reconcile_learning_with_manual_glossary(&self) {
        let _io_guard = self.learning_io_lock.lock().unwrap();
        let (fallback, learning_path, manual_glossary, load_failed, expected_raw) = {
            let inner = self.inner.lock().unwrap();
            (
                inner.learning.clone(),
                inner.learning_path.clone(),
                inner.config.glossary.clone(),
                inner.learning_load_failed,
                inner.learning_disk_raw.clone(),
            )
        };
        if load_failed {
            return;
        }
        let Some(path) = learning_path.as_deref() else {
            let mut candidate = fallback;
            if candidate.reconcile_with_manual(&manual_glossary, Some(miaotype_core::unix_now_ms()))
            {
                let mut inner = self.inner.lock().unwrap();
                if !inner.learning_load_failed {
                    inner.learning = candidate;
                    inner.learning_gen = inner.learning_gen.wrapping_add(1);
                }
            }
            return;
        };

        enum ReconcileOutcome {
            Updated {
                store: Box<miaotype_core::LearningStore>,
                raw: Option<Vec<u8>>,
            },
            Corrupted {
                raw: Option<Vec<u8>>,
            },
            Unchanged,
        }

        let Ok(outcome) = miaotype_core::LearningStore::with_file_lock(path, || {
            let disk_raw = miaotype_core::LearningStore::read_raw_optional(path)?;
            let external = disk_raw != expected_raw;
            let mut candidate = if external {
                match disk_raw.as_deref() {
                    Some(bytes) => match miaotype_core::LearningStore::from_json_bytes(bytes) {
                        Ok(store) => store,
                        Err(_) => {
                            return Ok(ReconcileOutcome::Corrupted { raw: disk_raw });
                        }
                    },
                    None => miaotype_core::LearningStore::default(),
                }
            } else {
                fallback
            };
            let dirty = candidate
                .reconcile_with_manual(&manual_glossary, Some(miaotype_core::unix_now_ms()));
            if !dirty && !external {
                return Ok(ReconcileOutcome::Unchanged);
            }
            let next_raw = if dirty {
                match candidate.save_atomic_bytes(path) {
                    Ok(bytes) => Some(bytes),
                    Err(_) if !external => return Ok(ReconcileOutcome::Unchanged),
                    Err(_) => disk_raw,
                }
            } else {
                disk_raw
            };
            Ok(ReconcileOutcome::Updated {
                store: Box::new(candidate),
                raw: next_raw,
            })
        }) else {
            return;
        };

        let now = self.now_ms();
        let snap = match outcome {
            ReconcileOutcome::Unchanged => None,
            ReconcileOutcome::Updated { store, raw } => {
                let mut inner = self.inner.lock().unwrap();
                let paused = store.paused;
                inner.learning = *store;
                inner.learning_disk_raw = raw;
                inner.learning_load_failed = false;
                inner.learning_gen = inner.learning_gen.wrapping_add(1);
                if paused {
                    inner.post_paste_watch = None;
                    inner.learn_suggestion = None;
                }
                if inner.expanded || paused {
                    Some(self.build_ui_snapshot(&mut inner, now, self.current_rms()))
                } else {
                    None
                }
            }
            ReconcileOutcome::Corrupted { raw } => {
                let mut inner = self.inner.lock().unwrap();
                inner.learning = miaotype_core::LearningStore {
                    paused: true,
                    ..Default::default()
                };
                inner.learning_disk_raw = raw;
                inner.learning_load_failed = true;
                inner.learning_gen = inner.learning_gen.wrapping_add(1);
                inner.post_paste_watch = None;
                inner.learn_suggestion = None;
                if inner.expanded {
                    Some(self.build_ui_snapshot(&mut inner, now, self.current_rms()))
                } else {
                    None
                }
            }
        };
        if let Some(s) = snap {
            self.emit_snapshot(s);
        }
    }

    /// Reload `learning.json` strictly from disk (failing closed on corrupted JSON),
    /// reconcile against manual `config.toml`, and clear active watches if paused.
    pub fn reload_learning_from_disk(&self) -> Result<(), String> {
        let _io_guard = self.learning_io_lock.lock().unwrap();
        let (learning_path, manual_glossary) = {
            let inner = self.inner.lock().unwrap();
            (inner.learning_path.clone(), inner.config.glossary.clone())
        };
        let Some(path) = learning_path else {
            return Err("no learning store path configured".to_owned());
        };
        let (loaded, saved_raw) = miaotype_core::LearningStore::with_file_lock(&path, || {
            let disk_raw = miaotype_core::LearningStore::read_raw_optional(&path)?;
            let mut loaded = match disk_raw.as_deref() {
                None => miaotype_core::LearningStore::default(),
                Some(bytes) => miaotype_core::LearningStore::from_json_bytes(bytes)?,
            };
            let reconciled =
                loaded.reconcile_with_manual(&manual_glossary, Some(miaotype_core::unix_now_ms()));
            let next_raw = if reconciled {
                Some(loaded.save_atomic_bytes(&path)?)
            } else {
                disk_raw
            };
            Ok((loaded, next_raw))
        })?;
        let now = self.now_ms();
        let snap = {
            let mut inner = self.inner.lock().unwrap();
            let paused = loaded.paused;
            inner.learning = loaded;
            reconcile_in_memory_disambig_after_learning_change(&mut inner);
            inner.learning_disk_raw = saved_raw;
            inner.learning_load_failed = false;
            inner.learning_gen = inner.learning_gen.wrapping_add(1);
            if paused {
                inner.post_paste_watch = None;
                inner.learn_suggestion = None;
            }
            if inner.expanded || paused {
                Some(self.build_ui_snapshot(&mut inner, now, self.current_rms()))
            } else {
                None
            }
        };
        if let Some(s) = snap {
            self.emit_snapshot(s);
        }
        Ok(())
    }

    fn mutate_learning_locked<F>(
        &self,
        clear_suggestion_on_change: bool,
        clear_watch_if_paused: bool,
        mutate: F,
    ) -> Result<bool, String>
    where
        F: FnOnce(&mut miaotype_core::LearningStore) -> bool,
    {
        let _io_guard = self.learning_io_lock.lock().unwrap();
        let (fallback_store, learning_path, load_failed, expected_raw) = {
            let inner = self.inner.lock().unwrap();
            (
                inner.learning.clone(),
                inner.learning_path.clone(),
                inner.learning_load_failed,
                inner.learning_disk_raw.clone(),
            )
        };
        if load_failed {
            return Err("learning.json is corrupted; repair it and reload first".to_owned());
        }
        let (changed, next, saved_raw) = match learning_path.as_deref() {
            Some(path) => miaotype_core::LearningStore::with_file_lock(path, || {
                let disk_raw = miaotype_core::LearningStore::read_raw_optional(path)?;
                let mut store = if disk_raw != expected_raw {
                    match disk_raw.as_deref() {
                        Some(bytes) => miaotype_core::LearningStore::from_json_bytes(bytes)?,
                        None => miaotype_core::LearningStore::default(),
                    }
                } else {
                    fallback_store
                };
                if !mutate(&mut store) {
                    return Ok((false, store, disk_raw));
                }
                let saved = store.save_atomic_bytes(path)?;
                Ok((true, store, Some(saved)))
            })?,
            None => {
                let mut store = fallback_store;
                if !mutate(&mut store) {
                    return Ok(false);
                }
                (true, store, None)
            }
        };
        let now = self.now_ms();
        let snap = {
            let mut inner = self.inner.lock().unwrap();
            if changed || saved_raw != expected_raw {
                let paused = next.paused;
                inner.learning = next;
                reconcile_in_memory_disambig_after_learning_change(&mut inner);
                inner.learning_disk_raw = saved_raw;
                inner.learning_gen = inner.learning_gen.wrapping_add(1);
                if clear_suggestion_on_change || (clear_watch_if_paused && paused) {
                    inner.learn_suggestion = None;
                }
                if clear_watch_if_paused && paused {
                    inner.post_paste_watch = None;
                }
                if clear_watch_if_paused && (inner.expanded || paused) {
                    Some(self.build_ui_snapshot(&mut inner, now, self.current_rms()))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(s) = snap {
            self.emit_snapshot(s);
        }
        Ok(changed)
    }

    /// Pause or resume automatic learning. Pausing immediately clears active
    /// post-paste watches and floating suggestions; manual glossary additions stay usable.
    pub fn set_learning_paused(&self, paused: bool) -> Result<(), String> {
        let _ = self.mutate_learning_locked(false, true, |store| {
            store.paused = paused;
            true
        })?;
        Ok(())
    }

    /// Revoke matching non-ignored automatic rule(s) without adding to the permanent ignore list
    /// and without modifying manual `config.toml`.
    pub fn revoke_auto_rule(&self, from: &str, to: Option<&str>) -> Result<bool, String> {
        self.mutate_learning_locked(false, false, |store| store.revoke_rule(from, to))
    }

    /// Permanently ignore `(from -> to)` in `learning.json` without touching manual `config.toml`.
    pub fn ignore_auto_rule(&self, from: &str, to: &str) -> Result<bool, String> {
        self.mutate_learning_locked(true, false, |store| {
            store.ignore_rule(from, to, Some(miaotype_core::unix_now_ms()))
        })
    }

    /// Clear all automatic learning records while preserving `paused` and manual `config.toml`.
    pub fn clear_auto_learning(&self) -> Result<(), String> {
        let _ = self.mutate_learning_locked(true, false, |store| {
            store.clear_auto_data();
            true
        })?;
        Ok(())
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
        self.reconcile_learning_with_manual_glossary();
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
        self.reconcile_learning_with_manual_glossary();
        Ok(())
    }

    fn apply_config_in_memory(&self, next: Config) {
        let paste_ready = self.delivery.probe_capabilities().quick_paste_ready;
        let now = self.now_ms();
        let (should_reload_asr, next_for_asr, snap) = {
            let mut inner = self.inner.lock().unwrap();
            let polish_cfg_changed = inner.config.polish != next.polish;
            let next_hotwords = miaotype_core::select_hotwords(
                &next.glossary,
                Some(&inner.learning),
                next.glossary.scene,
                None,
                next.glossary.hotword_budget,
            );
            let asr_cfg_changed = inner.config.model_dir != next.model_dir
                || inner.config.asr_runtime_lib != next.asr_runtime_lib
                || inner.config.asr_num_threads != next.asr_num_threads
                || inner.last_asr_hotwords != next_hotwords;
            let asr_needs_init = !self.asr_engine_status().is_ready() && next.model_dir.is_some();
            let should_reload = self.asr_loader.is_some() && (asr_cfg_changed || asr_needs_init);
            let next_clone = if should_reload {
                Some((next.clone(), next_hotwords.clone()))
            } else {
                None
            };
            inner.last_asr_hotwords = next_hotwords;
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
                Some(self.build_ui_snapshot(&mut inner, now, self.current_rms()))
            } else {
                None
            };
            (should_reload, next_clone, snap)
        };
        if let Some(s) = snap {
            self.emit_snapshot(s);
        }
        if should_reload_asr && let Some((cfg_for_asr, hotwords_for_asr)) = next_for_asr {
            self.spawn_asr_reload(cfg_for_asr, hotwords_for_asr);
        }
    }

    pub(crate) fn spawn_asr_reload(&self, cfg_for_asr: Config, hotwords_for_asr: Vec<String>) {
        let Some(loader) = self.asr_loader.clone() else {
            return;
        };
        let reload_gen = self.asr_reload_gen.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.asr_slot.write() {
            guard.1 = AsrEngineStatus::Loading;
        }
        let slot = Arc::clone(&self.asr_slot);
        let gen_counter = Arc::clone(&self.asr_reload_gen);
        let _ = thread::Builder::new()
            .name("miaotype-asr-reload".to_owned())
            .spawn(move || {
                let (engine, status) = loader(&cfg_for_asr, &hotwords_for_asr);
                if gen_counter.load(Ordering::Acquire) == reload_gen
                    && let Ok(mut guard) = slot.write()
                {
                    *guard = (engine, status, hotwords_for_asr);
                }
            });
    }

    /// Current monotonic timestamp in ms.
    pub(crate) fn now_ms(&self) -> u64 {
        (self.clock)()
    }

    /// Current live RMS energy in `[0.0, 1.0]`.
    pub(crate) fn current_rms(&self) -> f32 {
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
                let snapshot = self.inner.lock().unwrap().state_machine.snapshot(now);
                IpcResponse {
                    asr_ready: Some(self.asr_engine_status().is_ready()),
                    ..IpcResponse::ok_status(snapshot)
                }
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
                        asr_ready: None,
                        ok: true,
                        exit_code: miaotype_ipc::EXIT_OK,
                        notice: None,
                        message: Some("config reloaded".to_owned()),
                        status: Some(status),
                    }
                }
                Err(err) => IpcResponse::error(format!("failed to reload config: {err}")),
            },
            IpcRequest::ReloadLearning => match self.reload_learning_from_disk() {
                Ok(()) => {
                    let now = self.now_ms();
                    let status = self.inner.lock().unwrap().state_machine.snapshot(now);
                    IpcResponse {
                        asr_ready: None,
                        ok: true,
                        exit_code: miaotype_ipc::EXIT_OK,
                        notice: None,
                        message: Some("learning reloaded".to_owned()),
                        status: Some(status),
                    }
                }
                Err(err) => IpcResponse::error(format!("failed to reload learning: {err}")),
            },
            IpcRequest::OpenSettings => {
                self.open_settings_requested.store(true, Ordering::Release);
                let now = self.now_ms();
                let status = self.inner.lock().unwrap().state_machine.snapshot(now);
                IpcResponse {
                    asr_ready: None,
                    ok: true,
                    exit_code: miaotype_ipc::EXIT_OK,
                    notice: None,
                    message: Some("settings requested".to_owned()),
                    status: Some(status),
                }
            }
        }
    }

    /// Handle a user action originated from a UI surface or test harness.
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
                    self.build_ui_snapshot(&mut inner, now, self.current_rms())
                };
                self.emit_snapshot(snap);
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
                        Some(Err(self.build_ui_snapshot(
                            &mut inner,
                            now,
                            self.current_rms(),
                        )))
                    } else {
                        let _ = inner.state_machine.handle(Event::DraftSetEditing {
                            now_ms: now,
                            editing: false,
                        });
                        inner.expanded = false;
                        inner.transient_notice = None;
                        Some(Ok(self.allocate_snapshot_seq(&mut inner)))
                    }
                };
                let hide_seq = match decision {
                    None => return,
                    Some(Err(snap)) => {
                        // Never hide the draft bar when explicit paste is not permitted;
                        // refresh inline feedback so the user can copy with Ctrl+C.
                        self.emit_snapshot(snap);
                        return;
                    }
                    Some(Ok(seq)) => seq,
                };
                // Hide the draft bar immediately so the compositor returns focus to the target window.
                self.emit_snapshot((hide_seq, UiSnapshot::Hidden));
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
                    self.build_ui_snapshot(&mut inner, now, self.current_rms())
                };
                self.emit_snapshot(snap);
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
                    self.build_ui_snapshot(&mut inner, now, self.current_rms())
                };
                self.emit_snapshot(snap);
            }
            UiCommand::UpdateText(text) => {
                let now = self.now_ms();
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    // Cancel any in-flight repolish immediately so `repolish_busy` never sticks
                    // after the user manually edits the draft.
                    if let Some((_, _, _, flag)) = inner.active_repolish.take() {
                        flag.store(true, Ordering::Release);
                    }
                    let actions = inner
                        .state_machine
                        .handle(Event::DraftUpdateText { now_ms: now, text });
                    // Recompute per-occurrence disambiguation options against edited text so
                    // stale byte offsets from before the manual edit can never apply.
                    if let Some(draft) = inner.state_machine.pending_draft().cloned() {
                        let eff = inner.learning.effective_glossary(&inner.config.glossary);
                        let scene = Self::resolve_scene_for_window(
                            inner.config.glossary.scene,
                            inner.config.glossary.auto_scene_enabled,
                            inner.start_window.as_ref(),
                        );
                        let next_opts = miaotype_core::find_disambiguation_options_with_context(
                            &draft.candidate_text,
                            &eff,
                            scene,
                            Some(&inner.learning),
                            Some(&inner.context_prefs),
                        );
                        inner.state_machine.set_draft_p11_meta(
                            draft.session_id,
                            draft.manual_baseline_text,
                            next_opts,
                        );
                    }
                    apply_notice_actions(&mut inner, &actions, now);
                    self.build_ui_snapshot(&mut inner, now, self.current_rms())
                };
                self.emit_snapshot(snap);
            }
            UiCommand::ApplyDisambiguation {
                draft_revision,
                byte_start,
                byte_end,
                original,
                replacement,
            } => {
                let now = self.now_ms();
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    if let Some(draft) = inner.state_machine.pending_draft().cloned()
                        && !draft.showing_original
                        && draft.draft_revision == draft_revision
                        && let Some(opt) = draft.disambiguations.iter().find(|o| {
                            o.byte_start == byte_start
                                && o.byte_end == byte_end
                                && o.original == original
                        })
                        && let Some(next_text) = miaotype_core::apply_disambiguation_option(
                            &draft.candidate_text,
                            opt,
                            &replacement,
                        )
                    {
                        let next_risk =
                            miaotype_core::assess_risk(&draft.manual_baseline_text, &next_text);
                        let eff = inner.learning.effective_glossary(&inner.config.glossary);
                        let scene = Self::resolve_scene_for_window(
                            inner.config.glossary.scene,
                            inner.config.glossary.auto_scene_enabled,
                            inner.start_window.as_ref(),
                        );
                        // Defer persistence of clicked candidate until the user confirms the draft
                        // (`CopyFull` / paste) so explicitly overriding A -> orig or A -> B weakens
                        // the wrong scene preference and records only final confirmed feedback.
                        if !inner.learning.paused && !inner.learning_load_failed {
                            let all_cands = opt.candidates.clone();
                            let pre_text = draft.candidate_text.clone();
                            // If the user clicked the same span earlier in this session and switched
                            // away from A to B, replace the pending entry so A is not confirmed.
                            inner.pending_disambig_clicks.retain(|p| {
                                !(p.session_id == draft.session_id
                                    && p.from == original
                                    && p.byte_start == byte_start)
                            });
                            inner.pending_disambig_clicks.push(
                                crate::types::PendingDisambigClick {
                                    session_id: draft.session_id,
                                    from: original.clone(),
                                    chosen_to: replacement.clone(),
                                    all_candidates: all_cands,
                                    scene,
                                    byte_start,
                                    byte_end,
                                    pre_click_text: pre_text,
                                },
                            );
                            inner.clicked_disambig_pairs.insert((
                                miaotype_core::normalize_learning_key(&original),
                                replacement.trim().to_owned(),
                            ));
                        }
                        let next_opts = miaotype_core::find_disambiguation_options_with_context(
                            &next_text,
                            &eff,
                            scene,
                            Some(&inner.learning),
                            Some(&inner.context_prefs),
                        );
                        inner
                            .state_machine
                            .update_pending_draft_candidate(next_text, next_risk, next_opts);
                    }
                    self.build_ui_snapshot(&mut inner, now, self.current_rms())
                };
                self.emit_snapshot(snap);
            }
            UiCommand::CopySelection => {
                let now = self.now_ms();
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    let actions = inner
                        .state_machine
                        .handle(Event::DraftCopySelection { now_ms: now });
                    apply_notice_actions(&mut inner, &actions, now);
                    self.build_ui_snapshot(&mut inner, now, self.current_rms())
                };
                self.emit_snapshot(snap);
            }
            UiCommand::CopyFull => self.trigger_copy_full(),
            UiCommand::LearnAlias { from, to } => self.trigger_learn_alias(&from, &to),
            UiCommand::DismissLearnSuggestion => {
                let now = self.now_ms();
                let snap = {
                    let mut inner = self.inner.lock().unwrap();
                    inner.learn_suggestion = None;
                    self.build_ui_snapshot(&mut inner, now, self.current_rms())
                };
                self.emit_snapshot(snap);
            }
            UiCommand::ToggleDraftVoiceEdit => {
                let _ = self.trigger_draft_voice_edit();
            }
            UiCommand::UndoDraftVoiceEdit => {
                self.trigger_undo_draft_voice_edit();
            }
            UiCommand::RepolishDraft {
                draft_revision,
                mode,
            } => {
                self.trigger_repolish_draft(draft_revision, mode);
            }
            UiCommand::CancelRepolish { draft_revision } => {
                self.trigger_cancel_repolish(draft_revision);
            }
            UiCommand::UndoRepolish { draft_revision } => {
                self.trigger_undo_repolish(draft_revision);
            }
            UiCommand::SensitiveOrLock => self.trigger_sensitive_or_lock(),
        }
    }

    /// Cancel any active draft repolish request matching `expected_revision` while keeping the draft intact.
    pub(crate) fn trigger_cancel_repolish(&self, expected_revision: u64) {
        let now = self.now_ms();
        let snap = {
            let mut inner = self.inner.lock().unwrap();
            let draft_matches = inner
                .state_machine
                .pending_draft()
                .is_some_and(|d| d.draft_revision == expected_revision);
            if !draft_matches {
                return;
            }
            if let Some((_, _, _, flag)) = inner.active_repolish.take() {
                flag.store(true, Ordering::Release);
                inner.draft_custom_hint = Some("已取消重新整理 · 已保留当前草稿".to_owned());
            }
            self.build_ui_snapshot(&mut inner, now, self.current_rms())
        };
        self.emit_snapshot(snap);
    }

    /// Undo the latest draft repolish or restore-original action matching `expected_revision`,
    /// restoring the learning baseline (`draft_initial_candidate`) alongside the text.
    pub(crate) fn trigger_undo_repolish(&self, expected_revision: u64) {
        let now = self.now_ms();
        let snap = {
            let mut inner = self.inner.lock().unwrap();
            let draft_matches = inner
                .state_machine
                .pending_draft()
                .is_some_and(|d| d.draft_revision == expected_revision);
            if !draft_matches {
                return;
            }
            if let Some((_, _, _, flag)) = inner.active_repolish.take() {
                flag.store(true, Ordering::Release);
            }
            if let Some(prev_initial) = inner
                .state_machine
                .undo_pending_draft_repolish(expected_revision)
            {
                inner.draft_initial_candidate = prev_initial;
                inner.draft_custom_hint = Some("已撤销上次重新整理".to_owned());
            }
            self.build_ui_snapshot(&mut inner, now, self.current_rms())
        };
        self.emit_snapshot(snap);
    }

    /// Re-polish the active draft's **current edited text** using `mode`.
    ///
    /// - `RestoreOriginal` restores raw ASR verbatim while preserving echo warning flags.
    /// - `FixOnly` uses a pure rule-based safe path (`apply_layer1_fix_only`) with zero LLM call,
    ///   never deleting fillers or reordering clauses.
    /// - `List` enforces `validate_list_repolish_output` so missing/collapsed items never overwrite
    ///   the current draft.
    /// - Updates `draft_initial_candidate` (restored on Undo) so Copy/Paste never learns model edits.
    /// - Never writes `learning.json`, `config.toml`, or `stats.json`, and never auto-pastes.
    pub(crate) fn trigger_repolish_draft(
        &self,
        expected_revision: u64,
        mode: miaotype_core::DraftRepolishMode,
    ) {
        let now = self.now_ms();
        if mode == miaotype_core::DraftRepolishMode::RestoreOriginal {
            let snap = {
                let mut inner = self.inner.lock().unwrap();
                let Some(draft) = inner.state_machine.pending_draft().cloned() else {
                    return;
                };
                if draft.draft_revision != expected_revision {
                    return;
                }
                if let Some((_, _, _, flag)) = inner.active_repolish.take() {
                    flag.store(true, Ordering::Release);
                }
                let restored = draft.original_text.clone();
                let prev_initial = inner.draft_initial_candidate.clone();
                let eff = inner.learning.effective_glossary(&inner.config.glossary);
                let scene = Self::resolve_scene_for_window(
                    inner.config.glossary.scene,
                    inner.config.glossary.auto_scene_enabled,
                    inner.start_window.as_ref(),
                );
                let next_opts = miaotype_core::find_disambiguation_options_with_context(
                    &restored,
                    &eff,
                    scene,
                    Some(&inner.learning),
                    Some(&inner.context_prefs),
                );
                let next_risk = if draft.hotword_echo_suspected {
                    draft.risk.clone()
                } else {
                    miaotype_core::RiskAssessment::Clear
                };
                if inner.state_machine.apply_pending_draft_repolish(
                    draft.session_id,
                    draft.draft_revision,
                    restored.clone(),
                    prev_initial,
                    next_risk,
                    None,
                    None,
                    next_opts,
                ) {
                    inner.draft_initial_candidate = Some(restored);
                    inner.draft_custom_hint = Some(if draft.hotword_echo_suspected {
                        "已恢复说话原文（仍保留热词回显警示）".to_owned()
                    } else {
                        "已恢复说话原文 · 可点击撤销整理".to_owned()
                    });
                }
                self.build_ui_snapshot(&mut inner, now, self.current_rms())
            };
            self.emit_snapshot(snap);
            return;
        }

        // Pure rule-based safe path for `FixOnly`: never calls LLM, never deletes fillers.
        if mode == miaotype_core::DraftRepolishMode::FixOnly {
            let snap = {
                let mut inner = self.inner.lock().unwrap();
                let Some(draft) = inner.state_machine.pending_draft().cloned() else {
                    return;
                };
                if draft.draft_revision != expected_revision {
                    return;
                }
                if let Some((_, _, _, flag)) = inner.active_repolish.take() {
                    flag.store(true, Ordering::Release);
                }
                let eff = inner.learning.effective_glossary(&inner.config.glossary);
                let fixed = miaotype_core::apply_layer1_fix_only(&draft.candidate_text, &eff);
                let prev_initial = inner.draft_initial_candidate.clone();
                let scene = Self::resolve_scene_for_window(
                    inner.config.glossary.scene,
                    inner.config.glossary.auto_scene_enabled,
                    inner.start_window.as_ref(),
                );
                let next_opts = miaotype_core::find_disambiguation_options_with_context(
                    &fixed.text,
                    &eff,
                    scene,
                    Some(&inner.learning),
                    Some(&inner.context_prefs),
                );
                let next_risk = if draft.hotword_echo_suspected {
                    draft.risk.clone()
                } else {
                    miaotype_core::assess_risk(&draft.manual_baseline_text, &fixed.text)
                };
                if inner.state_machine.apply_pending_draft_repolish(
                    draft.session_id,
                    draft.draft_revision,
                    fixed.text.clone(),
                    prev_initial,
                    next_risk,
                    Some(if fixed.text == draft.candidate_text {
                        miaotype_core::PolishStatus::Unchanged
                    } else {
                        miaotype_core::PolishStatus::Polished
                    }),
                    None,
                    next_opts,
                ) {
                    inner.draft_initial_candidate = Some(fixed.text);
                    inner.draft_custom_hint = Some(
                        "已按「只纠错」处理（规则模式：仅修正词表、标点与空格，不删口癖）"
                            .to_owned(),
                    );
                }
                self.build_ui_snapshot(&mut inner, now, self.current_rms())
            };
            self.emit_snapshot(snap);
            return;
        }

        let engine_hotwords = self.current_asr_engine_with_hotwords().2;
        let setup = {
            let mut inner = self.inner.lock().unwrap();
            let Some(draft) = inner.state_machine.pending_draft().cloned() else {
                return;
            };
            if draft.draft_revision != expected_revision {
                return;
            }
            if let Some((_, _, _, prev_flag)) = inner.active_repolish.take() {
                prev_flag.store(true, Ordering::Release);
            }
            let Some(provider) = inner.polish.clone() else {
                inner.draft_custom_hint = Some("未启用整理模型，无法重新整理".to_owned());
                return self.emit_snapshot(self.build_ui_snapshot(
                    &mut inner,
                    now,
                    self.current_rms(),
                ));
            };
            let is_remote = inner.config.polish.as_ref().is_some_and(|p| p.is_remote());
            if is_remote && !inner.config.polish.as_ref().is_some_and(|p| p.allow_remote) {
                inner.draft_custom_hint = Some("远端整理未获授权，已保留当前草稿".to_owned());
                return self.emit_snapshot(self.build_ui_snapshot(
                    &mut inner,
                    now,
                    self.current_rms(),
                ));
            }
            let base_text = draft.candidate_text.clone();
            if draft.hotword_echo_suspected
                || miaotype_core::detect_hotword_list_echo(&base_text, &engine_hotwords)
            {
                inner.draft_custom_hint =
                    Some("疑似热词表回显 · 已跳过重新整理以防外发".to_owned());
                return self.emit_snapshot(self.build_ui_snapshot(
                    &mut inner,
                    now,
                    self.current_rms(),
                ));
            }
            let mut repolish_style = miaotype_core::build_repolish_style(&inner.config.style, mode);
            if is_remote {
                repolish_style = miaotype_core::sanitize_style_for_remote(&repolish_style);
            }
            let manual_glossary = inner.config.glossary.clone();
            let effective_glossary = if is_remote {
                manual_glossary.clone()
            } else {
                inner.learning.effective_glossary(&manual_glossary)
            };
            let learning_snap = (!is_remote).then(|| inner.learning.clone());
            let context_prefs_snap = (!is_remote).then(|| inner.context_prefs.clone());
            let scene = Self::resolve_scene_for_window(
                inner.config.glossary.scene,
                inner.config.glossary.auto_scene_enabled,
                inner.start_window.as_ref(),
            );
            inner.next_repolish_gen = inner.next_repolish_gen.wrapping_add(1);
            let req_gen = inner.next_repolish_gen;
            let cancel_flag = Arc::new(AtomicBool::new(false));
            inner.active_repolish = Some((
                draft.session_id,
                req_gen,
                draft.draft_revision,
                Arc::clone(&cancel_flag),
            ));
            inner.draft_custom_hint = Some(if is_remote {
                format!("正在远端「{}」（不含个人记录）…", mode.label())
            } else {
                format!("正在「{}」…", mode.label())
            });
            let snap = self.build_ui_snapshot(&mut inner, now, self.current_rms());
            (
                snap,
                draft,
                base_text,
                manual_glossary,
                effective_glossary,
                learning_snap,
                context_prefs_snap,
                scene,
                repolish_style,
                provider,
                is_remote,
                req_gen,
                cancel_flag,
            )
        };
        let (
            busy_snap,
            draft,
            base_text,
            manual_glossary,
            effective_glossary,
            learning_snap,
            context_prefs_snap,
            scene,
            repolish_style,
            provider,
            is_remote,
            req_gen,
            cancel_flag,
        ) = setup;
        self.emit_snapshot(busy_snap);

        let rt = self.clone();
        let _ = thread::Builder::new()
            .name("miaotype-repolish".to_owned())
            .spawn(move || {
                let res = miaotype_core::run_pipeline_with_context_prefs(
                    &base_text,
                    &manual_glossary,
                    &effective_glossary,
                    learning_snap.as_ref(),
                    context_prefs_snap.as_ref(),
                    scene,
                    Some(provider.as_ref()),
                    &repolish_style,
                    !is_remote,
                );
                if cancel_flag.load(Ordering::Acquire) {
                    return;
                }
                let done_now = rt.now_ms();
                let maybe_snap = {
                    let mut inner = rt.inner.lock().unwrap();
                    let still_active =
                        inner
                            .active_repolish
                            .as_ref()
                            .is_some_and(|(sid, g, rev, _)| {
                                *sid == draft.session_id
                                    && *g == req_gen
                                    && *rev == draft.draft_revision
                            });
                    if !still_active {
                        return;
                    }
                    let current_draft_matches =
                        inner.state_machine.pending_draft().is_some_and(|d| {
                            d.session_id == draft.session_id
                                && d.draft_revision == draft.draft_revision
                        });
                    inner.active_repolish = None;
                    if !current_draft_matches {
                        return;
                    }
                    if let Some(reason) = res.degrade_reason {
                        let short =
                            miaotype_core::PolishStatus::from_pipeline(Some(reason), "", "")
                                .short_label();
                        inner.draft_custom_hint =
                            Some(format!("重新整理未应用（{short}）· 已保留当前草稿"));
                    } else if mode == miaotype_core::DraftRepolishMode::List
                        && !miaotype_core::validate_list_repolish_output(
                            &base_text,
                            &res.candidate_text,
                        )
                    {
                        inner.draft_custom_hint =
                            Some("列清单结果疑有漏项 · 已保留当前草稿".to_owned());
                    } else {
                        let prev_initial = inner.draft_initial_candidate.clone();
                        let new_text = res.candidate_text.clone();
                        // Risk check compares against the draft's manual baseline (original ASR + manual aliases).
                        let risk =
                            miaotype_core::assess_risk(&draft.manual_baseline_text, &new_text);
                        if inner.state_machine.apply_pending_draft_repolish(
                            draft.session_id,
                            draft.draft_revision,
                            new_text.clone(),
                            prev_initial,
                            risk,
                            Some(res.polish_status),
                            res.degrade_reason,
                            res.disambiguations,
                        ) {
                            // Advance learning baseline so subsequent Copy/Paste NEVER learns model edits as user edits.
                            inner.draft_initial_candidate = Some(new_text);
                            inner.draft_custom_hint =
                                Some(format!("已按「{}」整理 · 原文与撤销均保留", mode.label()));
                        }
                    }
                    Some(rt.build_ui_snapshot(&mut inner, done_now, rt.current_rms()))
                };
                if let Some(s) = maybe_snap {
                    rt.emit_snapshot(s);
                }
            });
    }

    /// Stop active capture, clear in-memory drafts, and hide the UI.
    pub fn shutdown(&self) {
        let (handle, hide_seq) = {
            let mut inner = self.inner.lock().unwrap();
            let _ = inner.state_machine.handle(Event::SensitiveOrLock {
                now_ms: self.now_ms(),
            });
            let handle = inner.clear_all_ephemeral();
            let seq = self.allocate_snapshot_seq(&mut inner);
            (handle, seq)
        };
        drop(handle);
        self.resume_mpris_async();
        self.live_rms_bits
            .store(0.0f32.to_bits(), Ordering::Release);
        self.emit_snapshot((hide_seq, UiSnapshot::Hidden));
    }

    /// Emit the current [`UiSnapshot`] to the configured [`UiSink`] (used on startup/demo).
    pub fn emit_current_snapshot(&self) {
        let now = self.now_ms();
        let snap = {
            let mut inner = self.inner.lock().unwrap();
            self.build_ui_snapshot(&mut inner, now, self.current_rms())
        };
        self.emit_snapshot(snap);
    }

    /// Build a UI snapshot AND allocate its monotonic sequence number under the `inner` lock,
    /// guaranteeing snapshot sequence strictly matches state-transition order.
    pub(crate) fn build_ui_snapshot(
        &self,
        inner: &mut RuntimeInner,
        now_ms: u64,
        live_rms: f32,
    ) -> (u64, UiSnapshot) {
        let seq = self.allocate_snapshot_seq(inner);
        let snap = build_ui_snapshot_inner(inner, &self.lock_state, now_ms, live_rms);
        (seq, snap)
    }
}
