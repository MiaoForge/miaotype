//! Batch 10: Isolated "试说一次" (try-once dictation) controller shared by GTK4 and Tauri.
//!
//! Safety guarantees:
//! - Strictly isolated from `DaemonRuntime`: NEVER delivers/pastes, NEVER writes
//!   `stats.json`, `learning.json`, or `config.toml`, NEVER triggers auto-learning,
//!   and NEVER invokes Layer 2 (LLM polishing) automatically.
//! - Reuses `miaotype-audio`, `miaotype-asr`, `select_hotwords`, `detect_hotword_list_echo`,
//!   and `apply_layer1_with_style` so results faithfully match the local dictation path.
//! - Explicit start only; hard auto-stop cap (`DEFAULT_TRY_DICTATE_MAX_MS`, 15s);
//!   cancellation immediately drops `CaptureHandle` to release the microphone and
//!   advances `generation` so late ASR results are discarded.
//! - Supports injecting fake audio capture, fake ASR engines, and synthetic 16kHz PCM
//!   for deterministic offline tests and real-model synthetic-WAV verification.

use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use miaotype_asr::{
    AsrEngine, SherpaQwen3AsrEngine, SherpaQwen3Config, inspect_qwen3_asr_model_dir,
};
use miaotype_audio::{
    AudioCapture, AudioError, AudioEvent, CaptureHandle, SilenceConfig, SystemAudioCapture,
    analyze_and_trim_audio,
};
use miaotype_core::{
    Config, DictationScene, LearningStore, apply_layer1_with_style, detect_hotword_list_echo,
    select_hotwords,
};
use serde::{Deserialize, Serialize};

/// Hard recording limit for try-once dictation (15 seconds).
pub const DEFAULT_TRY_DICTATE_MAX_MS: u64 = 15_000;

/// Injectable loader returning a local ASR engine configured with `hotwords`.
pub type TryAsrLoaderFn =
    Arc<dyn Fn(&Config, &[String]) -> Result<Arc<dyn AsrEngine>, String> + Send + Sync>;

/// Optional lock-screen predicate; returning `true` blocks capture and clears transcripts.
pub type TryLockCheckFn = Arc<dyn Fn() -> bool + Send + Sync>;

/// Lifecycle phase of the isolated try-once dictation session.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TryDictatePhase {
    Idle,
    Recording,
    Transcribing,
    Done,
    Cancelled,
    Error,
}

/// Privacy-safe UI snapshot for the try-once dictation panel.
/// `Debug` redacts transcript text so audio/text never leaks into logs.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct TryDictateSnapshot {
    pub phase: TryDictatePhase,
    pub generation: u64,
    pub elapsed_ms: u64,
    pub max_duration_ms: u64,
    pub level_rms: f32,
    pub asr_elapsed_ms: Option<u64>,
    pub original_text: Option<String>,
    pub layer1_text: Option<String>,
    pub hotword_echo_warning: bool,
    pub scene: DictationScene,
    pub hotword_count: usize,
    pub fell_back_to_default_mic: bool,
    pub error_message: Option<String>,
}

impl fmt::Debug for TryDictateSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TryDictateSnapshot")
            .field("phase", &self.phase)
            .field("generation", &self.generation)
            .field("elapsed_ms", &self.elapsed_ms)
            .field("max_duration_ms", &self.max_duration_ms)
            .field("asr_elapsed_ms", &self.asr_elapsed_ms)
            .field(
                "original_chars",
                &self.original_text.as_ref().map(|s| s.chars().count()),
            )
            .field(
                "layer1_chars",
                &self.layer1_text.as_ref().map(|s| s.chars().count()),
            )
            .field("hotword_echo_warning", &self.hotword_echo_warning)
            .field("scene", &self.scene)
            .field("hotword_count", &self.hotword_count)
            .field("has_error", &self.error_message.is_some())
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
struct CachedEngineKey {
    model_dir: Option<PathBuf>,
    runtime_lib: Option<PathBuf>,
    num_threads: u32,
    hotwords: Vec<String>,
}

struct CachedEngine {
    key: CachedEngineKey,
    engine: Arc<dyn AsrEngine>,
}

struct TryDictateInner {
    phase: TryDictatePhase,
    generation: u64,
    starting_gen: Option<u64>,
    started_at: Option<Instant>,
    level_rms: f32,
    asr_elapsed_ms: Option<u64>,
    original_text: Option<String>,
    layer1_text: Option<String>,
    hotword_echo_warning: bool,
    scene: DictationScene,
    hotword_count: usize,
    fell_back_to_default_mic: bool,
    error_message: Option<String>,
    capture: Option<CaptureHandle>,
    active_config: Option<Config>,
    active_learning: Option<LearningStore>,
    active_hotwords: Vec<String>,
    cached_engine: Option<CachedEngine>,
}

impl Default for TryDictateInner {
    fn default() -> Self {
        Self {
            phase: TryDictatePhase::Idle,
            generation: 0,
            starting_gen: None,
            started_at: None,
            level_rms: 0.0,
            asr_elapsed_ms: None,
            original_text: None,
            layer1_text: None,
            hotword_echo_warning: false,
            scene: DictationScene::default(),
            hotword_count: 0,
            fell_back_to_default_mic: false,
            error_message: None,
            capture: None,
            active_config: None,
            active_learning: None,
            active_hotwords: Vec::new(),
            cached_engine: None,
        }
    }
}

impl TryDictateInner {
    fn clear_results(&mut self) {
        self.started_at = None;
        self.level_rms = 0.0;
        self.asr_elapsed_ms = None;
        self.original_text = None;
        self.layer1_text = None;
        self.hotword_echo_warning = false;
        self.hotword_count = 0;
        self.fell_back_to_default_mic = false;
        self.error_message = None;
        self.active_config = None;
        self.active_learning = None;
        self.active_hotwords.clear();
    }

    fn snapshot(&self, max_duration_ms: u64) -> TryDictateSnapshot {
        let elapsed_ms = if self.phase == TryDictatePhase::Recording {
            self.started_at
                .map(|t| (t.elapsed().as_millis() as u64).min(max_duration_ms))
                .unwrap_or(0)
        } else {
            0
        };
        TryDictateSnapshot {
            phase: self.phase,
            generation: self.generation,
            elapsed_ms,
            max_duration_ms,
            level_rms: if self.phase == TryDictatePhase::Recording {
                self.level_rms.clamp(0.0, 1.0)
            } else {
                0.0
            },
            asr_elapsed_ms: self.asr_elapsed_ms,
            original_text: self.original_text.clone(),
            layer1_text: self.layer1_text.clone(),
            hotword_echo_warning: self.hotword_echo_warning,
            scene: self.scene,
            hotword_count: self.hotword_count,
            fell_back_to_default_mic: self.fell_back_to_default_mic,
            error_message: self.error_message.clone(),
        }
    }
}

/// Shared, thread-safe controller managing one isolated try-once dictation session.
///
/// Dropping this controller immediately cancels active capture and releases the mic.
pub struct TryDictateController {
    inner: Arc<Mutex<TryDictateInner>>,
    level_bits: Arc<AtomicU64>,
    audio: Arc<dyn AudioCapture>,
    asr_loader: TryAsrLoaderFn,
    validate_model_before_capture: bool,
    lock_check: Option<TryLockCheckFn>,
    max_duration: Duration,
}

impl TryDictateController {
    /// Production controller using `SystemAudioCapture` and dynamic `sherpa-onnx` Qwen3-ASR.
    pub fn system_default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(TryDictateInner::default())),
            level_bits: Arc::new(AtomicU64::new(0.0f32.to_bits() as u64)),
            audio: Arc::new(SystemAudioCapture::new()),
            asr_loader: Arc::new(load_local_sherpa_asr),
            validate_model_before_capture: true,
            lock_check: None,
            max_duration: Duration::from_millis(DEFAULT_TRY_DICTATE_MAX_MS),
        }
    }

    /// Test/custom controller with injected audio capture, ASR loader, and duration cap.
    pub fn with_deps(
        audio: Arc<dyn AudioCapture>,
        asr_loader: TryAsrLoaderFn,
        max_duration: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(TryDictateInner::default())),
            level_bits: Arc::new(AtomicU64::new(0.0f32.to_bits() as u64)),
            audio,
            asr_loader,
            validate_model_before_capture: false,
            lock_check: None,
            max_duration,
        }
    }

    /// Enable pre-capture model directory validation (enabled by default in production).
    pub fn with_model_validation(mut self, validate: bool) -> Self {
        self.validate_model_before_capture = validate;
        self
    }

    /// Attach a lock-screen predicate checked before start/stop and before publishing results.
    pub fn with_lock_check(mut self, lock_check: TryLockCheckFn) -> Self {
        self.lock_check = Some(lock_check);
        self
    }

    fn is_locked(&self) -> bool {
        self.lock_check.as_ref().is_some_and(|f| f())
    }

    fn max_duration_ms(&self) -> u64 {
        self.max_duration.as_millis() as u64
    }

    /// Return the latest privacy-safe snapshot.
    pub fn snapshot(&self) -> TryDictateSnapshot {
        let mut guard = self.inner.lock().unwrap();
        if self.is_locked() {
            let cap = guard.capture.take();
            if guard.phase != TryDictatePhase::Idle {
                guard.generation = guard.generation.wrapping_add(1);
                guard.clear_results();
                guard.phase = TryDictatePhase::Cancelled;
                guard.error_message = Some("屏幕已锁定，已取消试说并清空内容".to_owned());
            }
            let snap = guard.snapshot(self.max_duration_ms());
            drop(guard);
            drop(cap);
            return snap;
        }
        if guard.phase == TryDictatePhase::Recording {
            guard.level_rms =
                f32::from_bits(self.level_bits.load(Ordering::Acquire) as u32).clamp(0.0, 1.0);
        }
        guard.snapshot(self.max_duration_ms())
    }

    /// Reserve a monotonic start token synchronously **before** loading config from disk
    /// or opening audio hardware, so any racing `cancel()` / `clear()` / hide / lock
    /// prevents the delayed start from ever opening the microphone.
    pub fn reserve_start_ticket(&self) -> Result<u64, String> {
        if self.is_locked() {
            return Err("屏幕已锁定，无法开始试说".to_owned());
        }
        let mut guard = self.inner.lock().unwrap();
        if guard.starting_gen.is_some()
            || matches!(
                guard.phase,
                TryDictatePhase::Recording | TryDictatePhase::Transcribing
            )
        {
            return Err("试说正在进行中，请先停止或取消".to_owned());
        }
        guard.generation = guard.generation.wrapping_add(1);
        let ticket = guard.generation;
        guard.starting_gen = Some(ticket);
        guard.clear_results();
        Ok(ticket)
    }

    /// Release a reserved ticket if config/learning loading failed before `start_with_ticket`.
    pub fn abort_start_ticket(&self, ticket: u64, error_message: Option<String>) {
        let mut guard = self.inner.lock().unwrap();
        if guard.generation == ticket && guard.starting_gen == Some(ticket) {
            guard.starting_gen = None;
            if let Some(msg) = error_message {
                guard.phase = TryDictatePhase::Error;
                guard.error_message = Some(msg);
            } else {
                guard.phase = TryDictatePhase::Cancelled;
            }
        }
    }

    /// Explicitly start microphone capture for one try-once dictation session.
    /// Rejects duplicate concurrent starts and fails fast if model/mic is unavailable.
    pub fn start(
        self: &Arc<Self>,
        config: Config,
        learning: Option<LearningStore>,
    ) -> Result<TryDictateSnapshot, String> {
        let ticket = self.reserve_start_ticket()?;
        self.start_with_ticket(ticket, config, learning)
    }

    /// Complete a start initiated with [`Self::reserve_start_ticket`].
    /// If cancelled, cleared, locked, or superseded before or during device open,
    /// immediately drops any opened `CaptureHandle` and leaves the newer session untouched.
    pub fn start_with_ticket(
        self: &Arc<Self>,
        my_gen: u64,
        config: Config,
        learning: Option<LearningStore>,
    ) -> Result<TryDictateSnapshot, String> {
        if self.is_locked() {
            self.abort_start_ticket(my_gen, None);
            let mut guard = self.inner.lock().unwrap();
            if guard.generation == my_gen {
                guard.error_message = Some("屏幕已锁定，已取消试说并清空内容".to_owned());
            }
            return Err("屏幕已锁定，无法开始试说".to_owned());
        }

        if self.validate_model_before_capture
            && let Err(msg) = validate_local_asr_config(&config)
        {
            self.abort_start_ticket(my_gen, Some(msg.clone()));
            return Err(msg);
        }

        let hotwords = select_hotwords(
            &config.glossary,
            learning.as_ref(),
            config.glossary.scene,
            None,
            config.glossary.hotword_budget,
        );

        {
            let mut guard = self.inner.lock().unwrap();
            if guard.generation != my_gen || guard.starting_gen != Some(my_gen) {
                return Err("已取消试说".to_owned());
            }
            guard.scene = config.glossary.scene;
            guard.hotword_count = hotwords.len();
        }

        let level_bits = Arc::clone(&self.level_bits);
        level_bits.store(0.0f32.to_bits() as u64, Ordering::Release);
        let started = match self.audio.start_with_device(
            config.audio_input_device.as_deref(),
            config.audio_fallback_to_default,
            Box::new(move |ev| {
                if let AudioEvent::Level { rms } = ev {
                    level_bits.store(rms.clamp(0.0, 1.0).to_bits() as u64, Ordering::Release);
                }
            }),
        ) {
            Ok(s) => s,
            Err(err) => {
                let msg = format_audio_error(err);
                let mut guard = self.inner.lock().unwrap();
                if guard.generation == my_gen && guard.starting_gen == Some(my_gen) {
                    guard.starting_gen = None;
                    guard.phase = TryDictatePhase::Error;
                    guard.error_message = Some(msg.clone());
                }
                return Err(msg);
            }
        };

        let snap;
        {
            let mut guard = self.inner.lock().unwrap();
            // If cancelled, cleared, locked, or superseded while opening the mic,
            // drop the returned handle immediately without entering Recording.
            if self.is_locked() || guard.generation != my_gen || guard.starting_gen != Some(my_gen)
            {
                let locked = self.is_locked();
                if locked && guard.generation == my_gen {
                    guard.starting_gen = None;
                    guard.generation = guard.generation.wrapping_add(1);
                    guard.clear_results();
                    guard.phase = TryDictatePhase::Cancelled;
                    guard.error_message = Some("屏幕已锁定，已取消试说并清空内容".to_owned());
                }
                drop(guard);
                drop(started.handle);
                return Err(if locked {
                    "屏幕已锁定，无法开始试说".to_owned()
                } else {
                    "已取消试说".to_owned()
                });
            }
            guard.starting_gen = None;
            guard.phase = TryDictatePhase::Recording;
            guard.started_at = Some(Instant::now());
            guard.scene = config.glossary.scene;
            guard.hotword_count = hotwords.len();
            guard.fell_back_to_default_mic = started.fell_back_to_default;
            guard.capture = Some(started.handle);
            guard.active_config = Some(config);
            guard.active_learning = learning;
            guard.active_hotwords = hotwords;
            snap = guard.snapshot(self.max_duration_ms());
        }

        // Watchdog thread auto-stops recording once `max_duration` elapses.
        let ctrl = Arc::clone(self);
        let max_dur = self.max_duration;
        thread::spawn(move || {
            let poll = Duration::from_millis(50);
            let deadline = Instant::now() + max_dur;
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                thread::sleep(remaining.min(poll));
                let still_recording = {
                    let guard = ctrl.inner.lock().unwrap();
                    guard.generation == my_gen && guard.phase == TryDictatePhase::Recording
                };
                if !still_recording {
                    return;
                }
                if ctrl.is_locked() {
                    ctrl.cancel_if_generation_with_reason(
                        my_gen,
                        Some("屏幕已锁定，已取消试说并清空内容".to_owned()),
                    );
                    return;
                }
            }
            let _ = ctrl.stop_for_generation(Some(my_gen));
        });

        Ok(snap)
    }

    /// Stop active recording, immediately release the microphone, and transcribe locally
    /// in a background thread.
    pub fn stop_and_transcribe(self: &Arc<Self>) -> Result<TryDictateSnapshot, String> {
        self.stop_for_generation(None)
    }

    fn stop_for_generation(
        self: &Arc<Self>,
        expected_gen: Option<u64>,
    ) -> Result<TryDictateSnapshot, String> {
        if self.is_locked() {
            return Ok(self.cancel_with_reason(Some("屏幕已锁定，已取消试说并清空内容".to_owned())));
        }

        let (my_gen, capture, config, learning, hotwords, snap) = {
            let mut guard = self.inner.lock().unwrap();
            if let Some(exp) = expected_gen
                && guard.generation != exp
            {
                return Ok(guard.snapshot(self.max_duration_ms()));
            }
            if guard.phase != TryDictatePhase::Recording {
                return Err("当前未在录音中".to_owned());
            }
            let Some(cap) = guard.capture.take() else {
                guard.phase = TryDictatePhase::Error;
                guard.error_message = Some("录音句柄已失效，请重试".to_owned());
                return Err("录音句柄已失效，请重试".to_owned());
            };
            let Some(cfg) = guard.active_config.take() else {
                drop(cap);
                guard.phase = TryDictatePhase::Error;
                guard.error_message = Some("试说配置已失效，请重试".to_owned());
                return Err("试说配置已失效，请重试".to_owned());
            };
            let learning = guard.active_learning.take();
            let hotwords = std::mem::take(&mut guard.active_hotwords);
            guard.phase = TryDictatePhase::Transcribing;
            guard.started_at = None;
            guard.level_rms = 0.0;
            let snap = guard.snapshot(self.max_duration_ms());
            (guard.generation, cap, cfg, learning, hotwords, snap)
        };

        // Drain PCM and release microphone hardware immediately outside the mutex.
        let pcm = match capture.stop() {
            Ok(samples) => samples,
            Err(err) => {
                let msg = format_audio_error(err);
                self.finish_error(my_gen, msg.clone());
                return Err(msg);
            }
        };

        self.spawn_transcribe_worker(my_gen, pcm, config, learning, hotwords);
        Ok(snap)
    }

    /// Cancel active capture or in-flight transcription immediately.
    /// Drops `CaptureHandle` without draining so the microphone is released promptly,
    /// and advances `generation` so any late ASR result is silently discarded.
    pub fn cancel(&self) -> TryDictateSnapshot {
        self.cancel_with_reason(None)
    }

    /// Cancel ONLY if the current session matches `expected_gen`, so a late UI
    /// cleanup from an older `start()` can never cancel a newer try-dictate session.
    pub fn cancel_if_generation(&self, expected_gen: u64) -> TryDictateSnapshot {
        self.cancel_if_generation_with_reason(expected_gen, None)
    }

    fn cancel_if_generation_with_reason(
        &self,
        expected_gen: u64,
        reason: Option<String>,
    ) -> TryDictateSnapshot {
        let (cap, snap) = {
            let mut guard = self.inner.lock().unwrap();
            if guard.generation != expected_gen {
                return guard.snapshot(self.max_duration_ms());
            }
            let cap = guard.capture.take();
            guard.starting_gen = None;
            guard.generation = guard.generation.wrapping_add(1);
            guard.clear_results();
            guard.phase = TryDictatePhase::Cancelled;
            guard.error_message = reason;
            (cap, guard.snapshot(self.max_duration_ms()))
        };
        drop(cap);
        snap
    }

    /// Cancel ONLY when currently `Recording` or `Transcribing` so page switches /
    /// window hide events never overwrite an `Idle` or completed `Done` state with
    /// a spurious cancellation message.
    pub fn cancel_if_active(&self) -> TryDictateSnapshot {
        let (cap, snap) = {
            let mut guard = self.inner.lock().unwrap();
            if guard.starting_gen.is_none()
                && !matches!(
                    guard.phase,
                    TryDictatePhase::Recording | TryDictatePhase::Transcribing
                )
            {
                return guard.snapshot(self.max_duration_ms());
            }
            let cap = guard.capture.take();
            guard.starting_gen = None;
            guard.generation = guard.generation.wrapping_add(1);
            guard.clear_results();
            guard.phase = TryDictatePhase::Cancelled;
            (cap, guard.snapshot(self.max_duration_ms()))
        };
        drop(cap);
        snap
    }

    fn cancel_with_reason(&self, reason: Option<String>) -> TryDictateSnapshot {
        let (cap, snap) = {
            let mut guard = self.inner.lock().unwrap();
            let cap = guard.capture.take();
            guard.starting_gen = None;
            guard.generation = guard.generation.wrapping_add(1);
            guard.clear_results();
            guard.phase = TryDictatePhase::Cancelled;
            guard.error_message = reason;
            (cap, guard.snapshot(self.max_duration_ms()))
        };
        drop(cap);
        snap
    }

    /// Cancel any active session and reset state to `Idle`, clearing all displayed text.
    pub fn clear(&self) -> TryDictateSnapshot {
        let (cap, snap) = {
            let mut guard = self.inner.lock().unwrap();
            let cap = guard.capture.take();
            guard.starting_gen = None;
            guard.generation = guard.generation.wrapping_add(1);
            guard.clear_results();
            guard.phase = TryDictatePhase::Idle;
            (cap, guard.snapshot(self.max_duration_ms()))
        };
        drop(cap);
        snap
    }

    /// Inject synthetic 16kHz mono `f32` PCM and execute the exact same local ASR +
    /// hotword echo detection + Layer 1 pipeline asynchronously (cancellable via `cancel()`).
    pub fn run_with_pcm_async(
        self: &Arc<Self>,
        pcm_16k: Vec<f32>,
        config: Config,
        learning: Option<LearningStore>,
    ) -> Result<TryDictateSnapshot, String> {
        if self.is_locked() {
            return Err("屏幕已锁定，无法开始试说".to_owned());
        }
        let hotwords = select_hotwords(
            &config.glossary,
            learning.as_ref(),
            config.glossary.scene,
            None,
            config.glossary.hotword_budget,
        );
        let (my_gen, snap) = {
            let mut guard = self.inner.lock().unwrap();
            if matches!(
                guard.phase,
                TryDictatePhase::Recording | TryDictatePhase::Transcribing
            ) {
                return Err("试说正在进行中，请先停止或取消".to_owned());
            }
            guard.generation = guard.generation.wrapping_add(1);
            guard.clear_results();
            guard.phase = TryDictatePhase::Transcribing;
            guard.scene = config.glossary.scene;
            guard.hotword_count = hotwords.len();
            (guard.generation, guard.snapshot(self.max_duration_ms()))
        };
        self.spawn_transcribe_worker(my_gen, pcm_16k, config, learning, hotwords);
        Ok(snap)
    }

    /// Synchronously run synthetic 16kHz mono `f32` PCM through the exact same local
    /// try-once pipeline (ideal for tests and real-model synthetic-WAV verification).
    pub fn run_with_pcm(
        self: &Arc<Self>,
        pcm_16k: Vec<f32>,
        config: Config,
        learning: Option<LearningStore>,
    ) -> Result<TryDictateSnapshot, String> {
        if self.is_locked() {
            return Err("屏幕已锁定，无法开始试说".to_owned());
        }
        let hotwords = select_hotwords(
            &config.glossary,
            learning.as_ref(),
            config.glossary.scene,
            None,
            config.glossary.hotword_budget,
        );
        let my_gen = {
            let mut guard = self.inner.lock().unwrap();
            if matches!(
                guard.phase,
                TryDictatePhase::Recording | TryDictatePhase::Transcribing
            ) {
                return Err("试说正在进行中，请先停止或取消".to_owned());
            }
            guard.generation = guard.generation.wrapping_add(1);
            guard.clear_results();
            guard.phase = TryDictatePhase::Transcribing;
            guard.scene = config.glossary.scene;
            guard.hotword_count = hotwords.len();
            guard.generation
        };
        self.execute_transcribe(my_gen, pcm_16k, config, learning, hotwords);
        let snap = self.snapshot();
        if snap.phase == TryDictatePhase::Error {
            Err(snap
                .error_message
                .unwrap_or_else(|| "本地识别失败".to_owned()))
        } else {
            Ok(snap)
        }
    }

    fn spawn_transcribe_worker(
        self: &Arc<Self>,
        my_gen: u64,
        pcm: Vec<f32>,
        config: Config,
        learning: Option<LearningStore>,
        hotwords: Vec<String>,
    ) {
        let ctrl = Arc::clone(self);
        thread::spawn(move || {
            ctrl.execute_transcribe(my_gen, pcm, config, learning, hotwords);
        });
    }

    fn is_stale(&self, my_gen: u64) -> bool {
        self.is_locked() || {
            let guard = self.inner.lock().unwrap();
            guard.generation != my_gen || guard.phase != TryDictatePhase::Transcribing
        }
    }

    fn finish_error(&self, my_gen: u64, msg: String) {
        let mut guard = self.inner.lock().unwrap();
        if guard.generation == my_gen {
            guard.phase = TryDictatePhase::Error;
            guard.started_at = None;
            guard.level_rms = 0.0;
            guard.error_message = Some(msg);
        }
    }

    fn execute_transcribe(
        &self,
        my_gen: u64,
        pcm: Vec<f32>,
        config: Config,
        learning: Option<LearningStore>,
        hotwords: Vec<String>,
    ) {
        if self.is_stale(my_gen) {
            return;
        }
        let trimmed = analyze_and_trim_audio(&pcm, SilenceConfig::default());
        if trimmed.is_silence || trimmed.samples.is_empty() {
            self.finish_error(my_gen, "未检测到有效语音，请靠近麦克风重试".to_owned());
            return;
        }

        let cache_key = CachedEngineKey {
            model_dir: config.model_dir.clone(),
            runtime_lib: config.asr_runtime_lib.clone(),
            num_threads: config.asr_num_threads,
            hotwords: hotwords.clone(),
        };

        let cached = {
            let guard = self.inner.lock().unwrap();
            guard
                .cached_engine
                .as_ref()
                .filter(|c| c.key == cache_key)
                .map(|c| Arc::clone(&c.engine))
        };

        let engine = match cached {
            Some(eng) => eng,
            None => match (self.asr_loader)(&config, &hotwords) {
                Ok(eng) => {
                    if self.is_stale(my_gen) {
                        return;
                    }
                    let mut guard = self.inner.lock().unwrap();
                    if guard.generation == my_gen {
                        guard.cached_engine = Some(CachedEngine {
                            key: cache_key,
                            engine: Arc::clone(&eng),
                        });
                    }
                    eng
                }
                Err(err) => {
                    self.finish_error(my_gen, err);
                    return;
                }
            },
        };

        if self.is_stale(my_gen) {
            return;
        }

        let started = Instant::now();
        let raw_result = engine.transcribe(&trimmed.samples);
        let asr_elapsed_ms = started.elapsed().as_millis() as u64;

        if self.is_stale(my_gen) {
            return;
        }

        let raw_text = match raw_result {
            Ok(t) => t.trim().to_owned(),
            Err(err) => {
                self.finish_error(my_gen, format!("本地识别失败：{err}"));
                return;
            }
        };

        if raw_text.is_empty() {
            self.finish_error(my_gen, "未识别出文字，请重试".to_owned());
            return;
        }

        let hotword_echo_warning = detect_hotword_list_echo(&raw_text, &hotwords);
        let effective_glossary = match &learning {
            Some(store) => store.effective_glossary(&config.glossary),
            None => config.glossary.clone(),
        };
        let effective_style = match &learning {
            Some(store) => store.apply_style_adaptation(&config.style),
            None => config.style.clone(),
        };
        let layer1 = apply_layer1_with_style(&raw_text, &effective_glossary, &effective_style);

        let mut guard = self.inner.lock().unwrap();
        if guard.generation != my_gen || self.is_locked() {
            return;
        }
        guard.phase = TryDictatePhase::Done;
        guard.asr_elapsed_ms = Some(asr_elapsed_ms);
        guard.original_text = Some(raw_text);
        guard.layer1_text = Some(layer1.text);
        guard.hotword_echo_warning = hotword_echo_warning;
        guard.scene = config.glossary.scene;
        guard.hotword_count = hotwords.len();
        guard.error_message = None;
    }
}

impl Drop for TryDictateController {
    fn drop(&mut self) {
        let _ = self.cancel();
    }
}

fn validate_local_asr_config(config: &Config) -> Result<(), String> {
    let Some(dir) = config.model_dir.as_deref() else {
        return Err("尚未配置本地语音模型，请先在「本地模型」页面配置或下载".to_owned());
    };
    let report = inspect_qwen3_asr_model_dir(dir);
    if !report.valid {
        return Err(format!(
            "本地语音模型文件不完整（缺少：{}），请先在「本地模型」页面修复",
            report.missing.join("、")
        ));
    }
    Ok(())
}

/// Default production loader reusing `sherpa-onnx` Qwen3-ASR with explicit Chinese errors.
pub fn load_local_sherpa_asr(
    config: &Config,
    hotwords: &[String],
) -> Result<Arc<dyn AsrEngine>, String> {
    validate_local_asr_config(config)?;
    let dir = config.model_dir.clone().unwrap();
    SherpaQwen3AsrEngine::load(&SherpaQwen3Config {
        model_dir: dir,
        runtime_lib: config.asr_runtime_lib.clone(),
        num_threads: config.asr_num_threads,
        hotwords: hotwords.to_vec(),
    })
    .map(|e| Arc::new(e) as Arc<dyn AsrEngine>)
    .map_err(|err| format!("加载本地语音识别引擎失败：{err}"))
}

fn format_audio_error(err: AudioError) -> String {
    match err {
        AudioError::BackendUnavailable => {
            "未找到本地录音工具（pw-record / parecord），请安装 PipeWire 或 PulseAudio 后重试"
                .to_owned()
        }
        AudioError::DeviceUnavailable { device } => {
            format!("麦克风设备不可用（{device}），请在「通用」设置中检查输入设备")
        }
        AudioError::SpawnFailed { reason } => {
            format!("无法打开麦克风（可能缺少录音权限或音频服务未运行）：{reason}")
        }
        AudioError::CaptureFailed { reason } => {
            format!("录音中断（可能麦克风被占用或权限被拒）：{reason}")
        }
        AudioError::AlreadyStopped => "录音已结束".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use miaotype_asr::AsrError;
    use miaotype_audio::FakeAudioCapture;
    use miaotype_core::{FillerAdaptLevel, LearningSource};
    use std::sync::Barrier;
    use std::sync::atomic::AtomicBool;

    struct StaticAsr {
        text: String,
    }

    impl AsrEngine for StaticAsr {
        fn transcribe(&self, _pcm_16k: &[f32]) -> Result<String, AsrError> {
            Ok(self.text.clone())
        }
    }

    struct BlockingAsr {
        entered: Arc<Barrier>,
        release: Arc<Barrier>,
        text: String,
    }

    impl AsrEngine for BlockingAsr {
        fn transcribe(&self, _pcm_16k: &[f32]) -> Result<String, AsrError> {
            self.entered.wait();
            self.release.wait();
            Ok(self.text.clone())
        }
    }

    fn voiced_pcm() -> Vec<f32> {
        // 160ms of clear non-silent 16kHz PCM.
        (0..2560).map(|i| ((i as f32 * 0.1).sin()) * 0.4).collect()
    }

    #[test]
    fn start_stop_applies_hotwords_and_layer1_without_llm_or_side_effects() {
        let capture = Arc::new(FakeAudioCapture::with_chunks(vec![voiced_pcm()]));
        let seen_hotwords = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_hw_clone = Arc::clone(&seen_hotwords);
        let loader: TryAsrLoaderFn = Arc::new(move |_cfg, hw| {
            *seen_hw_clone.lock().unwrap() = hw.to_vec();
            Ok(Arc::new(StaticAsr {
                text: "呃，海普兰里这段 code 有三个 tool call".to_owned(),
            }))
        });

        let ctrl = Arc::new(TryDictateController::with_deps(
            capture.clone(),
            loader,
            Duration::from_secs(5),
        ));
        let mut cfg = Config::default();
        cfg.glossary.scene = DictationScene::AiCoding;
        cfg.glossary
            .aliases
            .insert("海普兰".to_owned(), "Hyprland".to_owned());

        let mut learning = LearningStore::default();
        learning.observe_removed_filler("就是");
        assert!(learning.adopt_filler_adaptation("就是", FillerAdaptLevel::Strong));

        let snap0 = ctrl.start(cfg.clone(), Some(learning)).unwrap();
        assert_eq!(snap0.phase, TryDictatePhase::Recording);
        assert_eq!(capture.active_streams(), 1);
        assert!(ctrl.start(cfg, None).is_err(), "duplicate start must fail");

        let _ = ctrl.stop_and_transcribe().unwrap();
        // Wait briefly for background transcription thread.
        let deadline = Instant::now() + Duration::from_secs(2);
        let done = loop {
            let s = ctrl.snapshot();
            if s.phase == TryDictatePhase::Done {
                break s;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for Done: {s:?}"
            );
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(capture.active_streams(), 0);
        assert!(!seen_hotwords.lock().unwrap().is_empty());
        assert_eq!(
            done.original_text.as_deref(),
            Some("呃，海普兰里这段 code 有三个 tool call")
        );
        assert_eq!(
            done.layer1_text.as_deref(),
            Some("Hyprland 里这段 code 有三个 tool call")
        );
        assert!(done.asr_elapsed_ms.is_some());
        assert!(!done.hotword_echo_warning);

        // Clear resets state completely with zero retained transcript text.
        let cleared = ctrl.clear();
        assert_eq!(cleared.phase, TryDictatePhase::Idle);
        assert_eq!(cleared.original_text, None);
        assert_eq!(cleared.layer1_text, None);
    }

    #[test]
    fn cancel_releases_mic_immediately_and_discards_late_asr_result() {
        let capture = Arc::new(FakeAudioCapture::with_chunks(vec![voiced_pcm()]));
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let loader: TryAsrLoaderFn = Arc::new({
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            move |_cfg, _hw| {
                Ok(Arc::new(BlockingAsr {
                    entered: Arc::clone(&entered),
                    release: Arc::clone(&release),
                    text: "迟到结果必须被丢弃".to_owned(),
                }))
            }
        });
        let ctrl = Arc::new(TryDictateController::with_deps(
            capture.clone(),
            loader,
            Duration::from_secs(5),
        ));

        // 1. Cancel while recording releases mic immediately.
        let _ = ctrl.start(Config::default(), None).unwrap();
        assert_eq!(capture.active_streams(), 1);
        let c1 = ctrl.cancel();
        assert_eq!(c1.phase, TryDictatePhase::Cancelled);
        assert_eq!(capture.active_streams(), 0);

        // 2. Cancel during inference discards late ASR transcript.
        let _ = ctrl
            .run_with_pcm_async(voiced_pcm(), Config::default(), None)
            .unwrap();
        entered.wait();
        let c2 = ctrl.cancel();
        assert_eq!(c2.phase, TryDictatePhase::Cancelled);
        release.wait();
        thread::sleep(Duration::from_millis(40));
        let after = ctrl.snapshot();
        assert_eq!(after.phase, TryDictatePhase::Cancelled);
        assert_eq!(after.original_text, None);
        assert_eq!(after.layer1_text, None);
    }

    #[test]
    fn auto_stops_when_max_duration_reached_and_detects_echo() {
        let capture = Arc::new(FakeAudioCapture::with_chunks(vec![voiced_pcm()]));
        let loader: TryAsrLoaderFn = Arc::new(|_cfg, _hw| {
            Ok(Arc::new(StaticAsr {
                text: "T3 Code code tool call".to_owned(),
            }))
        });
        let ctrl = Arc::new(TryDictateController::with_deps(
            capture.clone(),
            loader,
            Duration::from_millis(120),
        ));
        let mut cfg = Config::default();
        cfg.glossary.scene = DictationScene::AiCoding;

        let _ = ctrl.start(cfg, None).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let done = loop {
            let s = ctrl.snapshot();
            if s.phase == TryDictatePhase::Done {
                break s;
            }
            assert!(
                Instant::now() < deadline,
                "auto-stop did not complete: {s:?}"
            );
            thread::sleep(Duration::from_millis(15));
        };
        assert_eq!(capture.active_streams(), 0);
        assert!(done.hotword_echo_warning);
    }

    #[test]
    fn lock_screen_blocks_start_and_clears_transcript_and_errors_are_recoverable() {
        let locked = Arc::new(AtomicBool::new(false));
        let capture = Arc::new(FakeAudioCapture::with_chunks(vec![voiced_pcm()]));
        let loader: TryAsrLoaderFn = Arc::new(|_cfg, _hw| {
            Ok(Arc::new(StaticAsr {
                text: "私密试说文本".to_owned(),
            }))
        });
        let ctrl = Arc::new(
            TryDictateController::with_deps(capture, loader, Duration::from_secs(5))
                .with_lock_check(Arc::new({
                    let l = Arc::clone(&locked);
                    move || l.load(Ordering::Acquire)
                })),
        );

        let done = ctrl
            .run_with_pcm(voiced_pcm(), Config::default(), None)
            .unwrap();
        assert_eq!(done.original_text.as_deref(), Some("私密试说文本"));
        assert!(!format!("{done:?}").contains("私密试说文本"));

        // Lock clears displayed text immediately and rejects new starts.
        locked.store(true, Ordering::Release);
        let locked_snap = ctrl.snapshot();
        assert_eq!(locked_snap.phase, TryDictatePhase::Cancelled);
        assert_eq!(locked_snap.original_text, None);
        assert!(ctrl.start(Config::default(), None).is_err());

        // Missing model error is crisp and recoverable.
        locked.store(false, Ordering::Release);
        let prod_ctrl = Arc::new(TryDictateController::system_default());
        let err = prod_ctrl.start(Config::default(), None).unwrap_err();
        assert!(err.contains("尚未配置本地语音模型"));

        // Silence error transitions to Error and allows retrying cleanly.
        let err_sil = ctrl
            .run_with_pcm(vec![0.0; 1600], Config::default(), None)
            .unwrap_err();
        assert!(err_sil.contains("未检测到有效语音"));
        let retry = ctrl
            .run_with_pcm(voiced_pcm(), Config::default(), None)
            .unwrap();
        assert_eq!(retry.phase, TryDictatePhase::Done);
        // Keep LearningSource imported cleanly in tests.
        let _ = LearningSource::DraftEdit;
    }

    struct BlockingStartCapture {
        inner: FakeAudioCapture,
        entered: Arc<Barrier>,
        release: Arc<Barrier>,
    }

    impl AudioCapture for BlockingStartCapture {
        fn backend_kind(&self) -> miaotype_audio::AudioBackendKind {
            miaotype_audio::AudioBackendKind::Fake
        }

        fn start(
            &self,
            on_event: miaotype_audio::AudioEventCallback,
        ) -> Result<CaptureHandle, AudioError> {
            self.entered.wait();
            self.release.wait();
            self.inner.start(on_event)
        }
    }

    #[test]
    fn blocked_start_then_cancel_drops_handle_and_never_records() {
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let inner = FakeAudioCapture::with_chunks(vec![voiced_pcm()]);
        let active_ref = inner.clone();
        let capture = Arc::new(BlockingStartCapture {
            inner,
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        });
        let loader: TryAsrLoaderFn = Arc::new(|_cfg, _hw| {
            Ok(Arc::new(StaticAsr {
                text: "不应开始识别".to_owned(),
            }))
        });
        let ctrl = Arc::new(TryDictateController::with_deps(
            capture,
            loader,
            Duration::from_secs(5),
        ));

        let ctrl_bg = Arc::clone(&ctrl);
        let handle = thread::spawn(move || ctrl_bg.start(Config::default(), None));

        // Wait until `start()` is blocked inside `audio.start(...)`, then cancel!
        entered.wait();
        let cancelled = ctrl.cancel_if_active();
        assert_eq!(cancelled.phase, TryDictatePhase::Cancelled);
        // Release `audio.start(...)` to return a live CaptureHandle.
        release.wait();

        let start_res = handle.join().unwrap();
        assert!(start_res.is_err(), "cancelled start must return Err");
        assert_eq!(
            active_ref.active_streams(),
            0,
            "handle returned after cancel must be dropped immediately"
        );
        assert_eq!(ctrl.snapshot().phase, TryDictatePhase::Cancelled);
    }

    #[test]
    fn reserved_ticket_cancelled_before_start_never_opens_mic_and_cancel_if_gen_spares_newer() {
        let capture = Arc::new(FakeAudioCapture::with_chunks(vec![voiced_pcm()]));
        let loader: TryAsrLoaderFn = Arc::new(|_cfg, _hw| {
            Ok(Arc::new(StaticAsr {
                text: "测试".to_owned(),
            }))
        });
        let ctrl = Arc::new(TryDictateController::with_deps(
            capture.clone(),
            loader,
            Duration::from_secs(5),
        ));

        // 1. Ticket reserved, user clears before config finishes loading -> mic never opens!
        let stale_ticket = ctrl.reserve_start_ticket().unwrap();
        assert_eq!(ctrl.clear().phase, TryDictatePhase::Idle);
        assert!(
            ctrl.start_with_ticket(stale_ticket, Config::default(), None)
                .is_err()
        );
        assert_eq!(capture.active_streams(), 0);

        // 2. Newer session starts; late cancel_if_generation(stale_ticket) spares it!
        let newer = ctrl.start(Config::default(), None).unwrap();
        assert_eq!(newer.phase, TryDictatePhase::Recording);
        assert_eq!(capture.active_streams(), 1);
        let untouched = ctrl.cancel_if_generation(stale_ticket);
        assert_eq!(untouched.phase, TryDictatePhase::Recording);
        assert_eq!(untouched.generation, newer.generation);
        assert_eq!(capture.active_streams(), 1);

        // Matching generation cancels cleanly.
        let done = ctrl.cancel_if_generation(newer.generation);
        assert_eq!(done.phase, TryDictatePhase::Cancelled);
        assert_eq!(capture.active_streams(), 0);
    }
}
