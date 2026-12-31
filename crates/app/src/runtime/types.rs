//! Core runtime types, UI snapshots/commands, and centralized state-ownership containers.

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crate::mpris::PausedPlayer;
use miaotype_asr::AsrEngine;
use miaotype_audio::{AudioCapture, CaptureHandle};
use miaotype_core::{Config, Draft, PolishProvider, SessionId, SessionStateMachine, UsageStats};
use miaotype_delivery::{DeliveryBackend, WindowRef};

pub(super) const NOTICE_DURATION_MS: u64 = 2_200;
pub(super) const DISPATCHED_CAPSULE_DURATION_MS: u64 = 4_000;
pub(super) const POST_PASTE_WATCH_MS: u64 = 10_000;
pub(super) const LEARN_SUGGESTION_DURATION_MS: u64 = 6_000;
pub(super) const PREPARING_TIMEOUT_MS: u64 = 5_000;
pub(super) const DELAYED_PASTE_FOCUS_MS: u64 = 90;
pub(super) const ACCEPT_POLL_MS: u64 = 50;

/// Explicit permissions and block reasons for an expanded draft bar (replaces overloading
/// `delivery_attempts` to infer UI button availability).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftCapabilities {
    pub can_copy: bool,
    pub can_paste: bool,
    pub paste_blocked_reason: Option<String>,
    pub can_voice_edit: bool,
    pub voice_edit_blocked_reason: Option<String>,
    pub can_undo_voice_edit: bool,
}

impl Default for DraftCapabilities {
    fn default() -> Self {
        Self {
            can_copy: true,
            can_paste: true,
            paste_blocked_reason: None,
            can_voice_edit: true,
            voice_edit_blocked_reason: None,
            can_undo_voice_edit: false,
        }
    }
}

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
        capabilities: DraftCapabilities,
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
                capabilities,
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
                .field("can_paste", &capabilities.can_paste)
                .field("can_voice_edit", &capabilities.can_voice_edit)
                .field("can_undo_voice_edit", &capabilities.can_undo_voice_edit)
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
    StopRecording,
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
    UndoDraftVoiceEdit,
    SensitiveOrLock,
}

#[derive(Clone)]
pub(super) struct SavedBaseDraft {
    pub(super) draft: Draft,
    pub(super) start_window: Option<WindowRef>,
    pub(super) custom_hint: Option<String>,
    pub(super) is_quick_ask: bool,
    pub(super) initial_candidate: Option<String>,
}

#[derive(Clone)]
pub(super) enum CommandContext {
    Selection { selected_text: String },
    QuickAsk,
    DraftEdit(SavedBaseDraft),
}

impl CommandContext {
    pub(super) fn mode_label(&self) -> &'static str {
        match self {
            Self::Selection { .. } => "划词指令",
            Self::QuickAsk => "本地快问",
            Self::DraftEdit(_) => "追说修改",
        }
    }
}

/// Live runtime status of the local ASR engine (distinguishes real loaded engine
/// from unconfigured, missing files, loading, or runtime library errors).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsrEngineStatus {
    Ready { model_dir: Option<PathBuf> },
    Loading,
    Unconfigured,
    MissingFiles(Vec<String>),
    LoadFailed(String),
}

impl AsrEngineStatus {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    pub fn short_label(&self) -> String {
        match self {
            Self::Ready { .. } => "已就绪".to_owned(),
            Self::Loading => "加载中…".to_owned(),
            Self::Unconfigured => "未配置".to_owned(),
            Self::MissingFiles(_) => "缺少文件".to_owned(),
            Self::LoadFailed(_) => "加载失败".to_owned(),
        }
    }

    pub fn blocked_notice(&self) -> String {
        match self {
            Self::Ready { .. } => String::new(),
            Self::Loading => "语音模型加载中，请稍候".to_owned(),
            Self::Unconfigured => "尚未配置语音模型 · 请打开设置下载".to_owned(),
            Self::MissingFiles(missing) => {
                format!("语音模型文件不完整（缺少 {}）", missing.join(", "))
            }
            Self::LoadFailed(reason) => format!("语音引擎未就绪：{reason}"),
        }
    }
}

/// Factory function invoked when ASR-related config changes (e.g. after first model download).
pub type AsrLoaderFn = Arc<dyn Fn(&Config) -> (Arc<dyn AsrEngine>, AsrEngineStatus) + Send + Sync>;

pub(super) struct PostPasteWatch {
    pub(super) watch_id: u64,
    pub(super) pasted_text: String,
    pub(super) baseline_clipboard: Option<String>,
    pub(super) expires_at_ms: u64,
    pub(super) tick_counter: u8,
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

pub(super) struct RuntimeInner {
    pub(super) config: Config,
    pub(super) config_path: Option<PathBuf>,
    pub(super) stats_path: Option<PathBuf>,
    pub(super) stats: UsageStats,
    pub(super) polish: Option<Arc<dyn PolishProvider>>,
    pub(super) state_machine: SessionStateMachine,
    pub(super) active_capture: Option<(SessionId, CaptureHandle)>,
    pub(super) active_command: Option<(SessionId, CommandContext)>,
    pub(super) mpris_paused_players: Vec<PausedPlayer>,
    pub(super) preparing_started_at: Option<(SessionId, u64)>,
    pub(super) start_window: Option<WindowRef>,
    /// Privacy-safe fingerprint of the clipboard when recording started (`None` = unreadable).
    pub(super) start_clipboard_fp: Option<Option<u64>>,
    /// Cached desktop paste trigger availability (`wl-copy` + `wl-paste` + `hyprctl`/`wtype`).
    pub(super) paste_trigger_ready: bool,
    pub(super) expanded: bool,
    pub(super) draft_initial_candidate: Option<String>,
    pub(super) draft_custom_hint: Option<String>,
    pub(super) draft_is_quick_ask: bool,
    /// Most recent pre-edit draft snapshot allowing one-click undo of a follow-up voice edit.
    pub(super) last_draft_edit_undo: Option<SavedBaseDraft>,
    pub(super) next_watch_id: u64,
    pub(super) post_paste_watch: Option<PostPasteWatch>,
    pub(super) learn_suggestion: Option<(String, String, u64)>,
    pub(super) transient_notice: Option<(String, u64)>,
    /// Auto-hide deadline for the green `CapsuleDispatched` pill (shorter than 60s `recent_draft` TTL).
    pub(super) dispatched_capsule_until_ms: Option<u64>,
}

impl RuntimeInner {
    /// Centralized reset of active session capture/command/window metadata.
    pub(super) fn clear_session_context(&mut self) -> Option<CaptureHandle> {
        let handle = self.active_capture.take().map(|(_, h)| h);
        self.active_command = None;
        self.preparing_started_at = None;
        self.start_window = None;
        self.start_clipboard_fp = None;
        handle
    }

    /// Centralized reset of draft presentation state (expansion, hints, quick-ask, undo, pill TTL).
    pub(super) fn clear_draft_presentation(&mut self) {
        self.expanded = false;
        self.draft_initial_candidate = None;
        self.draft_custom_hint = None;
        self.draft_is_quick_ask = false;
        self.last_draft_edit_undo = None;
        self.dispatched_capsule_until_ms = None;
    }

    /// Centralized reset invoked on lock-screen / shutdown / hard memory clear.
    pub(super) fn clear_all_ephemeral(&mut self) -> Option<CaptureHandle> {
        let handle = self.clear_session_context();
        self.clear_draft_presentation();
        self.post_paste_watch = None;
        self.learn_suggestion = None;
        self.transient_notice = None;
        handle
    }
}
