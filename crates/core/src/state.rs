//! Pure, event-driven session state machine with an injected monotonic clock.
//!
//! Enforces PRD R01–R09 invariants without performing any I/O, audio, or UI work:
//! - Monotonic unique `SessionId`; single active session (no queuing).
//! - Idempotent `Start` / `Stop` handling.
//! - Immediate cancellation invalidating `SessionId` so late results are discarded.
//! - `PendingDraft` blocks new recordings instead of silently overwriting drafts.
//! - An optional recording limit forces `PendingDraft` (never quick-pastes).
//! - 60s draft TTL pauses while `editing = true` and resumes afterward.
//! - Lock screen / logout / explicit sensitive signal clears everything even while editing.
//! - Selection copy retains the draft; full copy clears only on success; failure retains draft.
//! - `Dispatched` and `Unknown` delivery outcomes never retry or silently switch backends.
//! - At most one automatic delivery attempt per session.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::config::{DEFAULT_DRAFT_TTL_SECS, DEFAULT_RECORDING_MAX_SECS};
use crate::polish::{PolishDegradeReason, PolishStatus};
use crate::risk::RiskAssessment;
use crate::scene::DisambiguationOption;

/// Monotonically increasing unique identifier for a dictation session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SessionId(pub u64);

/// Observable high-level phase (contains no transcript or window title data).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionPhase {
    Idle,
    Preparing,
    Recording,
    Processing,
    Delivering,
    PendingDraft,
}

/// Trust classification for the target application/focus before delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TargetTrust {
    TrustedRegular,
    Terminal,
    FocusChanged,
    Uncertain,
}

/// Clipboard safety classification before automatic paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClipboardState {
    SafePlainText,
    NonText,
    Uncertain,
}

/// Pre-delivery safety evaluation supplied when processing finishes or paste is requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryPlan {
    pub quick_paste_enabled: bool,
    pub target_trust: TargetTrust,
    pub clipboard_state: ClipboardState,
    pub sensitive: bool,
}

impl DeliveryPlan {
    pub fn manual_only() -> Self {
        Self {
            quick_paste_enabled: false,
            target_trust: TargetTrust::Uncertain,
            clipboard_state: ClipboardState::Uncertain,
            sensitive: false,
        }
    }
}

/// Reason why a delivery precondition was not met (`NotSent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotSentReason {
    QuickPasteDisabled,
    TerminalTarget,
    UncertainTarget,
    FocusChanged,
    NonTextClipboard,
    ClipboardUncertain,
    RiskFlagged,
    RecordingLimitReached,
    PolishDegraded,
    AlreadyAttempted,
}

/// Reason why a delivery outcome could not be determined (`Unknown`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnknownReason {
    NoConfirmation,
    BackendError,
}

/// Explicit delivery outcome model (never treat `Dispatched` or `Unknown` as confirmed or retryable).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeliveryOutcome {
    Dispatched,
    Confirmed,
    NotSent(NotSentReason),
    Unknown(UnknownReason),
}

/// Reason a new session trigger was blocked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockedReason {
    Busy,
    PendingDraftExists,
    SensitiveOrLocked,
    ModelNotReady,
    AudioUnavailable,
}

/// Operational error during capture or inference (never pasted as text).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionError {
    NoSpeechDetected,
    AudioDeviceError,
    ModelError,
}

/// Snapshot saved before applying a single-draft repolish so the user can undo in one click.
#[derive(Clone, PartialEq, Eq)]
pub struct DraftRepolishUndo {
    pub candidate_text: String,
    pub initial_candidate: Option<String>,
    pub risk: RiskAssessment,
    pub polish_status: Option<PolishStatus>,
    pub degrade_reason: Option<PolishDegradeReason>,
    pub disambiguations: Vec<DisambiguationOption>,
}

/// In-memory pending draft (at most one at any time).
///
/// `Debug` omits transcript contents to prevent accidental logging.
#[derive(Clone, PartialEq, Eq)]
pub struct Draft {
    pub session_id: SessionId,
    /// Monotonic revision unique across drafts and bumped on every edit/disambiguation/repolish.
    pub draft_revision: u64,
    pub original_text: String,
    pub manual_baseline_text: String,
    pub candidate_text: String,
    pub risk: RiskAssessment,
    pub polish_status: Option<PolishStatus>,
    pub degrade_reason: Option<PolishDegradeReason>,
    pub disambiguations: Vec<DisambiguationOption>,
    /// Preserved from initial ASR check so switching scenes later cannot bypass echo protection.
    pub hotword_echo_suspected: bool,
    /// One-click undo snapshot for the latest repolish or restore-original action.
    pub repolish_undo: Option<DraftRepolishUndo>,
    pub pending_reason: NotSentReason,
    pub created_at_ms: u64,
    pub remaining_ttl_ms: u64,
    pub last_tick_ms: u64,
    pub editing: bool,
    pub showing_original: bool,
    pub delivery_attempts: u8,
}

impl Draft {
    pub fn active_text(&self) -> &str {
        if self.showing_original {
            &self.original_text
        } else {
            &self.candidate_text
        }
    }
}

impl fmt::Debug for Draft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Draft")
            .field("session_id", &self.session_id)
            .field("original_chars", &self.original_text.chars().count())
            .field("candidate_chars", &self.candidate_text.chars().count())
            .field("risk_flagged", &self.risk.is_flagged())
            .field("polish_status", &self.polish_status)
            .field("degrade_reason", &self.degrade_reason)
            .field("pending_reason", &self.pending_reason)
            .field("remaining_ttl_ms", &self.remaining_ttl_ms)
            .field("editing", &self.editing)
            .field("showing_original", &self.showing_original)
            .field("delivery_attempts", &self.delivery_attempts)
            .finish()
    }
}

/// Configuration parameters for the session state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateMachineConfig {
    pub recording_max_ms: u64,
    pub draft_ttl_ms: u64,
}

impl Default for StateMachineConfig {
    fn default() -> Self {
        Self {
            recording_max_ms: DEFAULT_RECORDING_MAX_SECS * 1_000,
            draft_ttl_ms: DEFAULT_DRAFT_TTL_SECS * 1_000,
        }
    }
}

/// External event fed into [`SessionStateMachine::handle`].
#[derive(Clone)]
pub enum Event {
    Start {
        now_ms: u64,
        preflight: Result<(), BlockedReason>,
    },
    Stop {
        now_ms: u64,
    },
    Toggle {
        now_ms: u64,
        preflight: Result<(), BlockedReason>,
    },
    Cancel {
        now_ms: u64,
    },
    FirstAudioFrame {
        session_id: SessionId,
        now_ms: u64,
    },
    RecordingError {
        session_id: SessionId,
        now_ms: u64,
        error: SessionError,
    },
    Tick {
        now_ms: u64,
    },
    ProcessingCompleted {
        session_id: SessionId,
        now_ms: u64,
        original_text: String,
        candidate_text: String,
        risk: RiskAssessment,
        degrade_reason: Option<PolishDegradeReason>,
        delivery_plan: DeliveryPlan,
    },
    ProcessingFailed {
        session_id: SessionId,
        now_ms: u64,
        error: SessionError,
    },
    DeliveryFinished {
        session_id: SessionId,
        now_ms: u64,
        outcome: DeliveryOutcome,
    },
    SensitiveOrLock {
        now_ms: u64,
    },
    DraftSetEditing {
        now_ms: u64,
        editing: bool,
    },
    DraftUpdateText {
        now_ms: u64,
        text: String,
    },
    DraftToggleView {
        now_ms: u64,
    },
    DraftCopySelection {
        now_ms: u64,
    },
    DraftCopyFullSucceeded {
        now_ms: u64,
    },
    DraftCopyFullFailed {
        now_ms: u64,
    },
    DraftDiscard {
        now_ms: u64,
    },
    DraftRequestPaste {
        now_ms: u64,
        delivery_plan: DeliveryPlan,
    },
    /// Expand the retained post-delivery draft (`Dispatched` / `Unknown`) into `PendingDraft`.
    OpenRecentDraft {
        now_ms: u64,
    },
}

/// Non-sensitive UI / CLI status notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Notice {
    Preparing,
    Recording,
    Processing,
    Cancelled,
    Blocked(BlockedReason),
    SessionError(SessionError),
    RecordingLimitReached,
    DraftReady {
        risk_flagged: bool,
        remaining_ttl_ms: u64,
        reason: NotSentReason,
    },
    DraftExpired,
    DraftDiscarded,
    DraftCopied,
    DraftCopyFailedRetained,
    SelectionCopiedRetained,
    PasteDispatched,
    PasteConfirmed,
    PasteUnknownNeedsCheck(UnknownReason),
    PasteBlockedKeptDraft(NotSentReason),
    StaleResultDiscarded {
        session_id: SessionId,
    },
    ClearedForPrivacy,
}

/// Command emitted by the state machine for the host runtime to carry out.
#[derive(Clone, PartialEq, Eq)]
pub enum Action {
    StartAudioCapture {
        session_id: SessionId,
    },
    StopAudioCapture {
        session_id: SessionId,
    },
    StartProcessing {
        session_id: SessionId,
    },
    AbortProcessing {
        session_id: SessionId,
    },
    /// Execute at most one paste attempt for `session_id`.
    AttemptSinglePaste {
        session_id: SessionId,
        text: String,
    },
    CopySelectionOnly,
    ClearMemory,
    Notify(Notice),
}

impl fmt::Debug for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StartAudioCapture { session_id } => f
                .debug_struct("StartAudioCapture")
                .field("session_id", session_id)
                .finish(),
            Self::StopAudioCapture { session_id } => f
                .debug_struct("StopAudioCapture")
                .field("session_id", session_id)
                .finish(),
            Self::StartProcessing { session_id } => f
                .debug_struct("StartProcessing")
                .field("session_id", session_id)
                .finish(),
            Self::AbortProcessing { session_id } => f
                .debug_struct("AbortProcessing")
                .field("session_id", session_id)
                .finish(),
            Self::AttemptSinglePaste { session_id, text } => f
                .debug_struct("AttemptSinglePaste")
                .field("session_id", session_id)
                .field("text_chars", &text.chars().count())
                .finish(),
            Self::CopySelectionOnly => f.write_str("CopySelectionOnly"),
            Self::ClearMemory => f.write_str("ClearMemory"),
            Self::Notify(notice) => f.debug_tuple("Notify").field(notice).finish(),
        }
    }
}

/// Safe, transcript-free status snapshot suitable for `miaotype status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub phase: SessionPhase,
    pub active_session_id: Option<SessionId>,
    pub recording_elapsed_ms: Option<u64>,
    pub draft_remaining_ttl_ms: Option<u64>,
    pub draft_editing: bool,
    pub draft_risk_flagged: bool,
    pub delivery_attempts: u8,
}

enum InternalState {
    Idle,
    Preparing {
        session_id: SessionId,
    },
    Recording {
        session_id: SessionId,
        started_at_ms: u64,
        last_tick_ms: u64,
    },
    Processing {
        session_id: SessionId,
        limit_reached: bool,
        auto_delivery_attempted: bool,
    },
    Delivering {
        session_id: SessionId,
        pending_fallback: Draft,
    },
    PendingDraft {
        draft: Draft,
    },
}

/// Deterministic session state machine for MiaoType.
pub struct SessionStateMachine {
    config: StateMachineConfig,
    next_session_num: u64,
    next_draft_revision: u64,
    state: InternalState,
    /// Post-delivery draft retained after `Dispatched` / `Unknown` for short-lived review.
    /// Unlike `PendingDraft`, this does not block starting a new recording.
    recent_draft: Option<Draft>,
}

impl SessionStateMachine {
    pub fn new(config: StateMachineConfig) -> Self {
        Self {
            config,
            next_session_num: 1,
            next_draft_revision: 0,
            state: InternalState::Idle,
            recent_draft: None,
        }
    }

    pub fn update_config(&mut self, config: StateMachineConfig) {
        self.config = config;
    }

    pub fn phase(&self) -> SessionPhase {
        match &self.state {
            InternalState::Idle => SessionPhase::Idle,
            InternalState::Preparing { .. } => SessionPhase::Preparing,
            InternalState::Recording { .. } => SessionPhase::Recording,
            InternalState::Processing { .. } => SessionPhase::Processing,
            InternalState::Delivering { .. } => SessionPhase::Delivering,
            InternalState::PendingDraft { .. } => SessionPhase::PendingDraft,
        }
    }

    pub fn pending_draft(&self) -> Option<&Draft> {
        match &self.state {
            InternalState::PendingDraft { draft } => Some(draft),
            _ => None,
        }
    }

    /// Restore a saved draft back into `PendingDraft` (for lossless voice-edit rollback
    /// and committing an in-place revision while preserving `original_text` and attempts).
    pub fn restore_pending_draft(&mut self, mut draft: Draft, now_ms: u64) {
        self.next_draft_revision = self.next_draft_revision.saturating_add(1);
        draft.draft_revision = self.next_draft_revision;
        draft.remaining_ttl_ms = self.config.draft_ttl_ms;
        draft.last_tick_ms = now_ms;
        draft.editing = false;
        draft.showing_original = false;
        self.state = InternalState::PendingDraft { draft };
    }

    pub fn recent_draft(&self) -> Option<&Draft> {
        self.recent_draft.as_ref()
    }

    /// Attach the Layer 2 [`PolishStatus`] directly to the active draft (pending or
    /// delivering) for `session_id`, so it travels seamlessly into `recent_draft` and
    /// delivery-failure fallbacks with zero cross-session leakage.
    pub fn set_draft_polish_status(&mut self, session_id: SessionId, status: Option<PolishStatus>) {
        match &mut self.state {
            InternalState::PendingDraft { draft } if draft.session_id == session_id => {
                draft.polish_status = status;
            }
            InternalState::Delivering {
                pending_fallback, ..
            } if pending_fallback.session_id == session_id => {
                pending_fallback.polish_status = status;
            }
            _ => {}
        }
    }

    /// Attach P1.1 manual risk baseline and per-occurrence disambiguation options to the active draft.
    pub fn set_draft_p11_meta(
        &mut self,
        session_id: SessionId,
        manual_baseline_text: String,
        disambiguations: Vec<DisambiguationOption>,
    ) {
        match &mut self.state {
            InternalState::PendingDraft { draft } if draft.session_id == session_id => {
                draft.manual_baseline_text = manual_baseline_text;
                draft.disambiguations = disambiguations;
            }
            InternalState::Delivering {
                pending_fallback, ..
            } if pending_fallback.session_id == session_id => {
                pending_fallback.manual_baseline_text = manual_baseline_text;
                pending_fallback.disambiguations = disambiguations;
            }
            _ => {}
        }
    }

    /// Mutate the active `PendingDraft` in place (used for single-occurrence disambiguation).
    pub fn update_pending_draft_candidate(
        &mut self,
        candidate_text: String,
        risk: RiskAssessment,
        disambiguations: Vec<DisambiguationOption>,
    ) -> bool {
        if !matches!(self.state, InternalState::PendingDraft { .. }) {
            return false;
        }
        self.next_draft_revision = self.next_draft_revision.saturating_add(1);
        let rev = self.next_draft_revision;
        let InternalState::PendingDraft { draft } = &mut self.state else {
            unreachable!();
        };
        draft.draft_revision = rev;
        draft.candidate_text = candidate_text;
        draft.risk = risk;
        draft.disambiguations = disambiguations;
        true
    }

    /// Mark whether the initial ASR output for this draft was flagged as a suspected hotword-list echo.
    pub fn set_draft_hotword_echo(&mut self, session_id: SessionId, suspected: bool) {
        match &mut self.state {
            InternalState::PendingDraft { draft } if draft.session_id == session_id => {
                draft.hotword_echo_suspected = suspected;
            }
            InternalState::Delivering {
                pending_fallback, ..
            } if pending_fallback.session_id == session_id => {
                pending_fallback.hotword_echo_suspected = suspected;
            }
            _ => {}
        }
    }

    /// Apply an accepted repolish (or restore-original) update to `PendingDraft`,
    /// saving the previous state (including learning baseline) for one-click undo
    /// while preserving `original_text`.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_pending_draft_repolish(
        &mut self,
        session_id: SessionId,
        expected_revision: u64,
        candidate_text: String,
        prev_initial_candidate: Option<String>,
        risk: RiskAssessment,
        polish_status: Option<PolishStatus>,
        degrade_reason: Option<PolishDegradeReason>,
        disambiguations: Vec<DisambiguationOption>,
    ) -> bool {
        let is_match = matches!(
            &self.state,
            InternalState::PendingDraft { draft }
                if draft.session_id == session_id && draft.draft_revision == expected_revision
        );
        if !is_match {
            return false;
        }
        self.next_draft_revision = self.next_draft_revision.saturating_add(1);
        let next_rev = self.next_draft_revision;
        let InternalState::PendingDraft { draft } = &mut self.state else {
            unreachable!();
        };
        draft.repolish_undo = Some(DraftRepolishUndo {
            candidate_text: draft.candidate_text.clone(),
            initial_candidate: prev_initial_candidate,
            risk: draft.risk.clone(),
            polish_status: draft.polish_status,
            degrade_reason: draft.degrade_reason,
            disambiguations: draft.disambiguations.clone(),
        });
        draft.draft_revision = next_rev;
        draft.candidate_text = candidate_text;
        draft.risk = risk;
        draft.polish_status = polish_status;
        draft.degrade_reason = degrade_reason;
        draft.disambiguations = disambiguations;
        draft.showing_original = false;
        true
    }

    /// Undo the latest repolish or restore-original action on the active `PendingDraft`
    /// matching `expected_revision`, returning the restored learning baseline.
    pub fn undo_pending_draft_repolish(
        &mut self,
        expected_revision: u64,
    ) -> Option<Option<String>> {
        let can_undo = matches!(
            &self.state,
            InternalState::PendingDraft { draft }
                if draft.draft_revision == expected_revision && draft.repolish_undo.is_some()
        );
        if !can_undo {
            return None;
        }
        self.next_draft_revision = self.next_draft_revision.saturating_add(1);
        let next_rev = self.next_draft_revision;
        let InternalState::PendingDraft { draft } = &mut self.state else {
            unreachable!();
        };
        let prev = draft.repolish_undo.take()?;
        draft.draft_revision = next_rev;
        draft.candidate_text = prev.candidate_text;
        draft.risk = prev.risk;
        draft.polish_status = prev.polish_status;
        draft.degrade_reason = prev.degrade_reason;
        draft.disambiguations = prev.disambiguations;
        draft.showing_original = false;
        Some(prev.initial_candidate)
    }

    pub fn snapshot(&self, now_ms: u64) -> StatusSnapshot {
        match &self.state {
            InternalState::Idle => StatusSnapshot {
                phase: SessionPhase::Idle,
                active_session_id: None,
                recording_elapsed_ms: None,
                draft_remaining_ttl_ms: None,
                draft_editing: false,
                draft_risk_flagged: false,
                delivery_attempts: 0,
            },
            InternalState::Preparing { session_id } => StatusSnapshot {
                phase: SessionPhase::Preparing,
                active_session_id: Some(*session_id),
                recording_elapsed_ms: Some(0),
                draft_remaining_ttl_ms: None,
                draft_editing: false,
                draft_risk_flagged: false,
                delivery_attempts: 0,
            },
            InternalState::Recording {
                session_id,
                started_at_ms,
                ..
            } => StatusSnapshot {
                phase: SessionPhase::Recording,
                active_session_id: Some(*session_id),
                recording_elapsed_ms: Some(now_ms.saturating_sub(*started_at_ms)),
                draft_remaining_ttl_ms: None,
                draft_editing: false,
                draft_risk_flagged: false,
                delivery_attempts: 0,
            },
            InternalState::Processing {
                session_id,
                auto_delivery_attempted,
                ..
            } => StatusSnapshot {
                phase: SessionPhase::Processing,
                active_session_id: Some(*session_id),
                recording_elapsed_ms: None,
                draft_remaining_ttl_ms: None,
                draft_editing: false,
                draft_risk_flagged: false,
                delivery_attempts: u8::from(*auto_delivery_attempted),
            },
            InternalState::Delivering {
                session_id,
                pending_fallback,
            } => StatusSnapshot {
                phase: SessionPhase::Delivering,
                active_session_id: Some(*session_id),
                recording_elapsed_ms: None,
                draft_remaining_ttl_ms: None,
                draft_editing: false,
                draft_risk_flagged: pending_fallback.risk.is_flagged(),
                delivery_attempts: pending_fallback.delivery_attempts,
            },
            InternalState::PendingDraft { draft } => StatusSnapshot {
                phase: SessionPhase::PendingDraft,
                active_session_id: Some(draft.session_id),
                recording_elapsed_ms: None,
                draft_remaining_ttl_ms: Some(draft.remaining_ttl_ms),
                draft_editing: draft.editing,
                draft_risk_flagged: draft.risk.is_flagged(),
                delivery_attempts: draft.delivery_attempts,
            },
        }
    }

    pub fn handle(&mut self, event: Event) -> Vec<Action> {
        match event {
            Event::SensitiveOrLock { .. } => self.handle_sensitive_or_lock(),
            Event::Start { preflight, .. } => self.handle_start(preflight),
            Event::Stop { .. } => self.handle_stop(),
            Event::Toggle { preflight, .. } => self.handle_toggle(preflight),
            Event::Cancel { .. } => self.handle_cancel(),
            Event::FirstAudioFrame { session_id, now_ms } => {
                self.handle_first_audio_frame(session_id, now_ms)
            }
            Event::RecordingError {
                session_id, error, ..
            } => self.handle_recording_error(session_id, error),
            Event::Tick { now_ms } => self.handle_tick(now_ms),
            Event::ProcessingCompleted {
                session_id,
                now_ms,
                original_text,
                candidate_text,
                risk,
                degrade_reason,
                delivery_plan,
            } => self.handle_processing_completed(
                session_id,
                now_ms,
                original_text,
                candidate_text,
                risk,
                degrade_reason,
                delivery_plan,
            ),
            Event::ProcessingFailed {
                session_id, error, ..
            } => self.handle_processing_failed(session_id, error),
            Event::DeliveryFinished {
                session_id,
                now_ms,
                outcome,
            } => self.handle_delivery_finished(session_id, now_ms, outcome),
            Event::DraftSetEditing { now_ms, editing } => {
                self.handle_draft_set_editing(now_ms, editing)
            }
            Event::DraftUpdateText { now_ms, text } => self.handle_draft_update_text(now_ms, text),
            Event::DraftToggleView { now_ms } => self.handle_draft_toggle_view(now_ms),
            Event::DraftCopySelection { now_ms } => self.handle_draft_copy_selection(now_ms),
            Event::DraftCopyFullSucceeded { .. } => self.handle_draft_copy_full_succeeded(),
            Event::DraftCopyFullFailed { now_ms } => self.handle_draft_copy_full_failed(now_ms),
            Event::DraftDiscard { .. } => self.handle_draft_discard(),
            Event::DraftRequestPaste {
                now_ms,
                delivery_plan,
            } => self.handle_draft_request_paste(now_ms, delivery_plan),
            Event::OpenRecentDraft { now_ms } => self.handle_open_recent_draft(now_ms),
        }
    }

    fn alloc_session_id(&mut self) -> SessionId {
        let id = SessionId(self.next_session_num);
        self.next_session_num = self.next_session_num.saturating_add(1);
        id
    }

    fn handle_sensitive_or_lock(&mut self) -> Vec<Action> {
        let mut actions = Vec::new();
        match &self.state {
            InternalState::Idle => {}
            InternalState::Preparing { session_id }
            | InternalState::Recording { session_id, .. } => {
                actions.push(Action::StopAudioCapture {
                    session_id: *session_id,
                });
            }
            InternalState::Processing { session_id, .. } => {
                actions.push(Action::AbortProcessing {
                    session_id: *session_id,
                });
            }
            InternalState::Delivering { .. } | InternalState::PendingDraft { .. } => {}
        }
        self.state = InternalState::Idle;
        self.recent_draft = None;
        actions.push(Action::ClearMemory);
        actions.push(Action::Notify(Notice::ClearedForPrivacy));
        actions
    }

    fn handle_start(&mut self, preflight: Result<(), BlockedReason>) -> Vec<Action> {
        match &self.state {
            // Idempotent when already preparing or recording.
            InternalState::Preparing { .. } | InternalState::Recording { .. } => Vec::new(),
            InternalState::Processing { .. } | InternalState::Delivering { .. } => {
                vec![Action::Notify(Notice::Blocked(BlockedReason::Busy))]
            }
            InternalState::PendingDraft { .. } => {
                vec![Action::Notify(Notice::Blocked(
                    BlockedReason::PendingDraftExists,
                ))]
            }
            InternalState::Idle => {
                if let Err(reason) = preflight {
                    return vec![Action::Notify(Notice::Blocked(reason))];
                }
                // Starting a new recording clears any retained post-delivery draft
                // without blocking the user.
                self.recent_draft = None;
                let session_id = self.alloc_session_id();
                self.state = InternalState::Preparing { session_id };
                vec![
                    Action::StartAudioCapture { session_id },
                    Action::Notify(Notice::Preparing),
                ]
            }
        }
    }

    fn handle_stop(&mut self) -> Vec<Action> {
        match &self.state {
            InternalState::Preparing { session_id }
            | InternalState::Recording { session_id, .. } => {
                let id = *session_id;
                self.state = InternalState::Processing {
                    session_id: id,
                    limit_reached: false,
                    auto_delivery_attempted: false,
                };
                vec![
                    Action::StopAudioCapture { session_id: id },
                    Action::StartProcessing { session_id: id },
                    Action::Notify(Notice::Processing),
                ]
            }
            // Idempotent otherwise.
            InternalState::Idle
            | InternalState::Processing { .. }
            | InternalState::Delivering { .. }
            | InternalState::PendingDraft { .. } => Vec::new(),
        }
    }

    fn handle_toggle(&mut self, preflight: Result<(), BlockedReason>) -> Vec<Action> {
        match &self.state {
            InternalState::Idle => self.handle_start(preflight),
            InternalState::Preparing { .. } | InternalState::Recording { .. } => self.handle_stop(),
            InternalState::Processing { .. } | InternalState::Delivering { .. } => {
                vec![Action::Notify(Notice::Blocked(BlockedReason::Busy))]
            }
            InternalState::PendingDraft { .. } => {
                vec![Action::Notify(Notice::Blocked(
                    BlockedReason::PendingDraftExists,
                ))]
            }
        }
    }

    fn handle_cancel(&mut self) -> Vec<Action> {
        match &self.state {
            InternalState::Preparing { session_id }
            | InternalState::Recording { session_id, .. } => {
                let id = *session_id;
                self.state = InternalState::Idle;
                vec![
                    Action::StopAudioCapture { session_id: id },
                    Action::ClearMemory,
                    Action::Notify(Notice::Cancelled),
                ]
            }
            InternalState::Processing { session_id, .. } => {
                let id = *session_id;
                self.state = InternalState::Idle;
                vec![
                    Action::AbortProcessing { session_id: id },
                    Action::ClearMemory,
                    Action::Notify(Notice::Cancelled),
                ]
            }
            InternalState::Delivering { .. } => {
                self.state = InternalState::Idle;
                self.recent_draft = None;
                vec![Action::ClearMemory, Action::Notify(Notice::Cancelled)]
            }
            // Do not silently destroy an existing pending draft or emit noise when idle.
            InternalState::Idle | InternalState::PendingDraft { .. } => Vec::new(),
        }
    }

    fn handle_first_audio_frame(&mut self, session_id: SessionId, now_ms: u64) -> Vec<Action> {
        match &self.state {
            InternalState::Preparing { session_id: active } if *active == session_id => {
                self.state = InternalState::Recording {
                    session_id,
                    started_at_ms: now_ms,
                    last_tick_ms: now_ms,
                };
                vec![Action::Notify(Notice::Recording)]
            }
            _ => vec![Action::Notify(Notice::StaleResultDiscarded { session_id })],
        }
    }

    fn handle_recording_error(
        &mut self,
        session_id: SessionId,
        error: SessionError,
    ) -> Vec<Action> {
        match &self.state {
            InternalState::Preparing { session_id: active }
            | InternalState::Recording {
                session_id: active, ..
            } if *active == session_id => {
                self.state = InternalState::Idle;
                vec![
                    Action::StopAudioCapture { session_id },
                    Action::ClearMemory,
                    Action::Notify(Notice::SessionError(error)),
                ]
            }
            _ => vec![Action::Notify(Notice::StaleResultDiscarded { session_id })],
        }
    }

    fn handle_tick(&mut self, now_ms: u64) -> Vec<Action> {
        let mut actions = Vec::new();
        match &mut self.state {
            InternalState::Recording {
                session_id,
                started_at_ms,
                last_tick_ms,
            } => {
                *last_tick_ms = now_ms;
                if self.config.recording_max_ms > 0
                    && now_ms.saturating_sub(*started_at_ms) >= self.config.recording_max_ms
                {
                    let id = *session_id;
                    self.state = InternalState::Processing {
                        session_id: id,
                        limit_reached: true,
                        auto_delivery_attempted: false,
                    };
                    actions.push(Action::StopAudioCapture { session_id: id });
                    actions.push(Action::StartProcessing { session_id: id });
                    actions.push(Action::Notify(Notice::RecordingLimitReached));
                }
            }
            InternalState::PendingDraft { draft } => {
                if Self::advance_draft_ttl(draft, now_ms) {
                    self.state = InternalState::Idle;
                    actions.push(Action::ClearMemory);
                    actions.push(Action::Notify(Notice::DraftExpired));
                }
            }
            _ => {}
        }
        if let Some(recent) = &mut self.recent_draft
            && Self::advance_draft_ttl(recent, now_ms)
        {
            self.recent_draft = None;
            actions.push(Action::ClearMemory);
            actions.push(Action::Notify(Notice::DraftExpired));
        }
        actions
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_processing_completed(
        &mut self,
        session_id: SessionId,
        now_ms: u64,
        original_text: String,
        candidate_text: String,
        risk: RiskAssessment,
        degrade_reason: Option<PolishDegradeReason>,
        delivery_plan: DeliveryPlan,
    ) -> Vec<Action> {
        let (limit_reached, already_attempted) = match &self.state {
            InternalState::Processing {
                session_id: active,
                limit_reached,
                auto_delivery_attempted,
            } if *active == session_id => (*limit_reached, *auto_delivery_attempted),
            _ => {
                return vec![Action::Notify(Notice::StaleResultDiscarded { session_id })];
            }
        };

        // R01: sensitive signal / locked state clears immediately without keeping a draft.
        if delivery_plan.sensitive {
            self.state = InternalState::Idle;
            return vec![
                Action::ClearMemory,
                Action::Notify(Notice::ClearedForPrivacy),
            ];
        }

        // R03: empty/whitespace-only result is treated as no speech detected.
        if original_text.trim().is_empty() && candidate_text.trim().is_empty() {
            self.state = InternalState::Idle;
            return vec![
                Action::ClearMemory,
                Action::Notify(Notice::SessionError(SessionError::NoSpeechDetected)),
            ];
        }

        let risk_flagged = risk.is_flagged();
        let fallback_reason = check_auto_delivery_block(
            limit_reached,
            already_attempted,
            risk_flagged,
            degrade_reason,
            delivery_plan,
        );

        match fallback_reason {
            Some(reason) => {
                self.next_draft_revision = self.next_draft_revision.saturating_add(1);
                let draft = Draft {
                    session_id,
                    draft_revision: self.next_draft_revision,
                    manual_baseline_text: original_text.clone(),
                    original_text,
                    candidate_text,
                    risk,
                    polish_status: None,
                    degrade_reason,
                    disambiguations: Vec::new(),
                    hotword_echo_suspected: false,
                    repolish_undo: None,
                    pending_reason: reason,
                    created_at_ms: now_ms,
                    remaining_ttl_ms: self.config.draft_ttl_ms,
                    last_tick_ms: now_ms,
                    editing: false,
                    showing_original: false,
                    delivery_attempts: u8::from(already_attempted),
                };
                self.state = InternalState::PendingDraft { draft };
                vec![Action::Notify(Notice::DraftReady {
                    risk_flagged,
                    remaining_ttl_ms: self.config.draft_ttl_ms,
                    reason,
                })]
            }
            None => {
                let text = candidate_text.clone();
                self.next_draft_revision = self.next_draft_revision.saturating_add(1);
                let pending_fallback = Draft {
                    session_id,
                    draft_revision: self.next_draft_revision,
                    manual_baseline_text: original_text.clone(),
                    original_text,
                    candidate_text,
                    risk,
                    polish_status: None,
                    degrade_reason,
                    disambiguations: Vec::new(),
                    hotword_echo_suspected: false,
                    repolish_undo: None,
                    pending_reason: NotSentReason::UncertainTarget,
                    created_at_ms: now_ms,
                    remaining_ttl_ms: self.config.draft_ttl_ms,
                    last_tick_ms: now_ms,
                    editing: false,
                    showing_original: false,
                    delivery_attempts: 1,
                };
                self.state = InternalState::Delivering {
                    session_id,
                    pending_fallback,
                };
                vec![Action::AttemptSinglePaste { session_id, text }]
            }
        }
    }

    fn handle_processing_failed(
        &mut self,
        session_id: SessionId,
        error: SessionError,
    ) -> Vec<Action> {
        match &self.state {
            InternalState::Processing {
                session_id: active, ..
            } if *active == session_id => {
                self.state = InternalState::Idle;
                vec![
                    Action::ClearMemory,
                    Action::Notify(Notice::SessionError(error)),
                ]
            }
            _ => vec![Action::Notify(Notice::StaleResultDiscarded { session_id })],
        }
    }

    fn handle_delivery_finished(
        &mut self,
        session_id: SessionId,
        now_ms: u64,
        outcome: DeliveryOutcome,
    ) -> Vec<Action> {
        let mut fallback = match std::mem::replace(&mut self.state, InternalState::Idle) {
            InternalState::Delivering {
                session_id: active,
                pending_fallback,
            } if active == session_id => pending_fallback,
            other => {
                self.state = other;
                return vec![Action::Notify(Notice::StaleResultDiscarded { session_id })];
            }
        };

        match outcome {
            DeliveryOutcome::Confirmed => {
                self.recent_draft = None;
                vec![Action::ClearMemory, Action::Notify(Notice::PasteConfirmed)]
            }
            // R09: Dispatched has no insertion confirmation and MUST NOT retry,
            // but retain `recent_draft` briefly so the user can view/copy/check original.
            DeliveryOutcome::Dispatched => {
                fallback.pending_reason = NotSentReason::AlreadyAttempted;
                fallback.delivery_attempts = fallback.delivery_attempts.max(1);
                fallback.created_at_ms = now_ms;
                fallback.last_tick_ms = now_ms;
                fallback.remaining_ttl_ms = self.config.draft_ttl_ms;
                fallback.editing = false;
                self.recent_draft = Some(fallback);
                vec![Action::Notify(Notice::PasteDispatched)]
            }
            // R09: Unknown MUST NOT retry or silently switch backends,
            // and must remain inspectable via `recent_draft`.
            DeliveryOutcome::Unknown(reason) => {
                fallback.pending_reason = NotSentReason::AlreadyAttempted;
                fallback.delivery_attempts = fallback.delivery_attempts.max(1);
                fallback.created_at_ms = now_ms;
                fallback.last_tick_ms = now_ms;
                fallback.remaining_ttl_ms = self.config.draft_ttl_ms;
                fallback.editing = false;
                self.recent_draft = Some(fallback);
                vec![Action::Notify(Notice::PasteUnknownNeedsCheck(reason))]
            }
            // Precondition failed before emitting keystroke -> keep draft in PendingDraft.
            DeliveryOutcome::NotSent(reason) => {
                let risk_flagged = fallback.risk.is_flagged();
                fallback.pending_reason = reason;
                fallback.created_at_ms = now_ms;
                fallback.last_tick_ms = now_ms;
                fallback.remaining_ttl_ms = self.config.draft_ttl_ms;
                let remaining_ttl_ms = fallback.remaining_ttl_ms;
                self.state = InternalState::PendingDraft { draft: fallback };
                vec![Action::Notify(Notice::DraftReady {
                    risk_flagged,
                    remaining_ttl_ms,
                    reason,
                })]
            }
        }
    }

    fn handle_draft_update_text(&mut self, now_ms: u64, text: String) -> Vec<Action> {
        let next_rev = self.next_draft_revision.saturating_add(1);
        let InternalState::PendingDraft { draft } = &mut self.state else {
            return Vec::new();
        };
        if Self::advance_draft_ttl(draft, now_ms) {
            self.state = InternalState::Idle;
            return vec![Action::ClearMemory, Action::Notify(Notice::DraftExpired)];
        }
        // Never overwrite `original_text` so Tab can always recover the raw transcript.
        // Drop stale repolish undo so an older undo cannot silently clobber newer manual edits.
        self.next_draft_revision = next_rev;
        draft.draft_revision = next_rev;
        draft.candidate_text = text;
        draft.repolish_undo = None;
        draft.showing_original = false;
        Vec::new()
    }

    fn handle_open_recent_draft(&mut self, now_ms: u64) -> Vec<Action> {
        if !matches!(self.state, InternalState::Idle) {
            return Vec::new();
        }
        let Some(mut draft) = self.recent_draft.take() else {
            return Vec::new();
        };
        if Self::advance_draft_ttl(&mut draft, now_ms) {
            return vec![Action::ClearMemory, Action::Notify(Notice::DraftExpired)];
        }
        draft.delivery_attempts = draft.delivery_attempts.max(1);
        let risk_flagged = draft.risk.is_flagged();
        let remaining_ttl_ms = draft.remaining_ttl_ms;
        let reason = draft.pending_reason;
        self.state = InternalState::PendingDraft { draft };
        vec![Action::Notify(Notice::DraftReady {
            risk_flagged,
            remaining_ttl_ms,
            reason,
        })]
    }

    fn handle_draft_set_editing(&mut self, now_ms: u64, editing: bool) -> Vec<Action> {
        let InternalState::PendingDraft { draft } = &mut self.state else {
            return Vec::new();
        };
        if Self::advance_draft_ttl(draft, now_ms) {
            self.state = InternalState::Idle;
            return vec![Action::ClearMemory, Action::Notify(Notice::DraftExpired)];
        }
        draft.editing = editing;
        draft.last_tick_ms = now_ms;
        Vec::new()
    }

    fn handle_draft_toggle_view(&mut self, now_ms: u64) -> Vec<Action> {
        let InternalState::PendingDraft { draft } = &mut self.state else {
            return Vec::new();
        };
        if Self::advance_draft_ttl(draft, now_ms) {
            self.state = InternalState::Idle;
            return vec![Action::ClearMemory, Action::Notify(Notice::DraftExpired)];
        }
        draft.showing_original = !draft.showing_original;
        Vec::new()
    }

    fn handle_draft_copy_selection(&mut self, now_ms: u64) -> Vec<Action> {
        let InternalState::PendingDraft { draft } = &mut self.state else {
            return Vec::new();
        };
        if Self::advance_draft_ttl(draft, now_ms) {
            self.state = InternalState::Idle;
            return vec![Action::ClearMemory, Action::Notify(Notice::DraftExpired)];
        }
        // Selection copy MUST NOT clear the full draft.
        vec![
            Action::CopySelectionOnly,
            Action::Notify(Notice::SelectionCopiedRetained),
        ]
    }

    fn handle_draft_copy_full_succeeded(&mut self) -> Vec<Action> {
        if !matches!(self.state, InternalState::PendingDraft { .. }) {
            return Vec::new();
        }
        self.state = InternalState::Idle;
        vec![Action::ClearMemory, Action::Notify(Notice::DraftCopied)]
    }

    fn handle_draft_copy_full_failed(&mut self, now_ms: u64) -> Vec<Action> {
        let InternalState::PendingDraft { draft } = &mut self.state else {
            return Vec::new();
        };
        if Self::advance_draft_ttl(draft, now_ms) {
            self.state = InternalState::Idle;
            return vec![Action::ClearMemory, Action::Notify(Notice::DraftExpired)];
        }
        // Retain the draft so the user can retry within the remaining TTL.
        vec![Action::Notify(Notice::DraftCopyFailedRetained)]
    }

    fn handle_draft_discard(&mut self) -> Vec<Action> {
        if !matches!(self.state, InternalState::PendingDraft { .. }) {
            return Vec::new();
        }
        self.state = InternalState::Idle;
        vec![Action::ClearMemory, Action::Notify(Notice::DraftDiscarded)]
    }

    fn handle_draft_request_paste(
        &mut self,
        now_ms: u64,
        delivery_plan: DeliveryPlan,
    ) -> Vec<Action> {
        if delivery_plan.sensitive {
            return self.handle_sensitive_or_lock();
        }

        let InternalState::PendingDraft { draft } = &mut self.state else {
            return Vec::new();
        };
        if Self::advance_draft_ttl(draft, now_ms) {
            self.state = InternalState::Idle;
            return vec![Action::ClearMemory, Action::Notify(Notice::DraftExpired)];
        }

        if draft.delivery_attempts >= 1 {
            return vec![Action::Notify(Notice::PasteBlockedKeptDraft(
                NotSentReason::AlreadyAttempted,
            ))];
        }
        if let Some(reason) = check_target_and_clipboard(delivery_plan) {
            return vec![Action::Notify(Notice::PasteBlockedKeptDraft(reason))];
        }

        let InternalState::PendingDraft { mut draft } =
            std::mem::replace(&mut self.state, InternalState::Idle)
        else {
            unreachable!();
        };
        let session_id = draft.session_id;
        let text = draft.active_text().to_owned();
        draft.delivery_attempts = 1;
        draft.editing = false;
        self.state = InternalState::Delivering {
            session_id,
            pending_fallback: draft,
        };
        vec![Action::AttemptSinglePaste { session_id, text }]
    }

    /// Deducts elapsed time if not editing; returns `true` if the draft expired.
    fn advance_draft_ttl(draft: &mut Draft, now_ms: u64) -> bool {
        let elapsed = now_ms.saturating_sub(draft.last_tick_ms);
        draft.last_tick_ms = now_ms;
        if !draft.editing {
            draft.remaining_ttl_ms = draft.remaining_ttl_ms.saturating_sub(elapsed);
        }
        draft.remaining_ttl_ms == 0
    }
}

fn check_auto_delivery_block(
    limit_reached: bool,
    already_attempted: bool,
    risk_flagged: bool,
    degrade_reason: Option<PolishDegradeReason>,
    plan: DeliveryPlan,
) -> Option<NotSentReason> {
    if already_attempted {
        return Some(NotSentReason::AlreadyAttempted);
    }
    if limit_reached {
        return Some(NotSentReason::RecordingLimitReached);
    }
    if risk_flagged {
        return Some(NotSentReason::RiskFlagged);
    }
    if let Some(reason) = degrade_reason
        && reason != PolishDegradeReason::Disabled
    {
        return Some(NotSentReason::PolishDegraded);
    }
    check_target_and_clipboard(plan)
}

fn check_target_and_clipboard(plan: DeliveryPlan) -> Option<NotSentReason> {
    if !plan.quick_paste_enabled {
        return Some(NotSentReason::QuickPasteDisabled);
    }
    match plan.target_trust {
        TargetTrust::Terminal => return Some(NotSentReason::TerminalTarget),
        TargetTrust::FocusChanged => return Some(NotSentReason::FocusChanged),
        TargetTrust::Uncertain => return Some(NotSentReason::UncertainTarget),
        TargetTrust::TrustedRegular => {}
    }
    match plan.clipboard_state {
        ClipboardState::NonText => return Some(NotSentReason::NonTextClipboard),
        ClipboardState::Uncertain => return Some(NotSentReason::ClipboardUncertain),
        ClipboardState::SafePlainText => {}
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trusted_plan() -> DeliveryPlan {
        DeliveryPlan {
            quick_paste_enabled: true,
            target_trust: TargetTrust::TrustedRegular,
            clipboard_state: ClipboardState::SafePlainText,
            sensitive: false,
        }
    }

    fn start_and_record(sm: &mut SessionStateMachine, t0: u64) -> SessionId {
        let actions = sm.handle(Event::Start {
            now_ms: t0,
            preflight: Ok(()),
        });
        let id = match actions[0] {
            Action::StartAudioCapture { session_id } => session_id,
            _ => panic!("expected StartAudioCapture"),
        };
        assert_eq!(sm.phase(), SessionPhase::Preparing);
        let a2 = sm.handle(Event::FirstAudioFrame {
            session_id: id,
            now_ms: t0 + 50,
        });
        assert_eq!(a2, vec![Action::Notify(Notice::Recording)]);
        assert_eq!(sm.phase(), SessionPhase::Recording);
        id
    }

    #[test]
    fn start_and_stop_are_idempotent_and_processing_rejects_queuing() {
        let mut sm = SessionStateMachine::new(StateMachineConfig::default());
        let id1 = start_and_record(&mut sm, 0);

        // Duplicate start while recording is a no-op.
        assert!(
            sm.handle(Event::Start {
                now_ms: 100,
                preflight: Ok(())
            })
            .is_empty()
        );
        assert_eq!(sm.snapshot(100).active_session_id, Some(id1));

        // Stop moves to Processing.
        let stop_actions = sm.handle(Event::Stop { now_ms: 200 });
        assert_eq!(sm.phase(), SessionPhase::Processing);
        assert!(
            stop_actions
                .iter()
                .any(|a| matches!(a, Action::StopAudioCapture { .. }))
        );

        // Duplicate stop while processing is a no-op.
        assert!(sm.handle(Event::Stop { now_ms: 250 }).is_empty());

        // Start while processing returns Busy (no queuing).
        let busy = sm.handle(Event::Start {
            now_ms: 300,
            preflight: Ok(()),
        });
        assert_eq!(
            busy,
            vec![Action::Notify(Notice::Blocked(BlockedReason::Busy))]
        );
    }

    #[test]
    fn cancel_during_processing_discards_late_results() {
        let mut sm = SessionStateMachine::new(StateMachineConfig::default());
        let id1 = start_and_record(&mut sm, 0);
        sm.handle(Event::Stop { now_ms: 500 });
        assert_eq!(sm.phase(), SessionPhase::Processing);

        let cancel_actions = sm.handle(Event::Cancel { now_ms: 600 });
        assert_eq!(sm.phase(), SessionPhase::Idle);
        assert!(
            cancel_actions
                .iter()
                .any(|a| matches!(a, Action::AbortProcessing { session_id } if *session_id == id1))
        );
        assert!(
            cancel_actions
                .iter()
                .any(|a| matches!(a, Action::ClearMemory))
        );

        // Late result from cancelled session must be discarded without changing state.
        let late = sm.handle(Event::ProcessingCompleted {
            session_id: id1,
            now_ms: 900,
            original_text: "迟到文本".to_owned(),
            candidate_text: "迟到文本".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: trusted_plan(),
        });
        assert_eq!(sm.phase(), SessionPhase::Idle);
        assert_eq!(
            late,
            vec![Action::Notify(Notice::StaleResultDiscarded {
                session_id: id1
            })]
        );

        // Next session gets a strictly larger unique SessionId.
        let id2 = start_and_record(&mut sm, 1_000);
        assert!(id2 > id1);
    }

    #[test]
    fn pending_draft_blocks_new_recording_without_overwriting() {
        let mut sm = SessionStateMachine::new(StateMachineConfig::default());
        let id = start_and_record(&mut sm, 0);
        sm.handle(Event::Stop { now_ms: 100 });
        sm.handle(Event::ProcessingCompleted {
            session_id: id,
            now_ms: 200,
            original_text: "保留我".to_owned(),
            candidate_text: "保留我".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: DeliveryPlan::manual_only(),
        });
        assert_eq!(sm.phase(), SessionPhase::PendingDraft);

        let blocked = sm.handle(Event::Start {
            now_ms: 300,
            preflight: Ok(()),
        });
        assert_eq!(
            blocked,
            vec![Action::Notify(Notice::Blocked(
                BlockedReason::PendingDraftExists
            ))]
        );
        assert_eq!(sm.pending_draft().unwrap().original_text, "保留我");
    }

    #[test]
    fn unlimited_recording_waits_for_explicit_stop() {
        let mut sm = SessionStateMachine::new(StateMachineConfig::default());
        start_and_record(&mut sm, 0);
        sm.handle(Event::Tick { now_ms: 3_600_000 });
        assert_eq!(sm.phase(), SessionPhase::Recording);
        sm.handle(Event::Stop { now_ms: 3_600_001 });
        assert_eq!(sm.phase(), SessionPhase::Processing);
    }

    #[test]
    fn recording_60s_limit_stops_capture_and_forces_pending_draft() {
        let mut sm = SessionStateMachine::new(StateMachineConfig {
            recording_max_ms: 60_000,
            ..Default::default()
        });
        let id = start_and_record(&mut sm, 0); // first frame at 50ms

        let tick_actions = sm.handle(Event::Tick { now_ms: 60_050 });
        assert_eq!(sm.phase(), SessionPhase::Processing);
        assert!(
            tick_actions
                .iter()
                .any(|a| matches!(a, Action::StopAudioCapture { .. }))
        );
        assert!(
            tick_actions
                .iter()
                .any(|a| matches!(a, Action::Notify(Notice::RecordingLimitReached)))
        );

        // Even with trusted target, quick paste ON, and clear risk, MUST land in PendingDraft.
        let done = sm.handle(Event::ProcessingCompleted {
            session_id: id,
            now_ms: 60_500,
            original_text: "超长录音".to_owned(),
            candidate_text: "超长录音".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: trusted_plan(),
        });
        assert_eq!(sm.phase(), SessionPhase::PendingDraft);
        assert!(
            !done
                .iter()
                .any(|a| matches!(a, Action::AttemptSinglePaste { .. }))
        );
        assert_eq!(
            sm.pending_draft().unwrap().pending_reason,
            NotSentReason::RecordingLimitReached
        );
    }

    #[test]
    fn draft_ttl_pauses_during_editing_and_lock_still_clears_immediately() {
        let mut sm = SessionStateMachine::new(StateMachineConfig::default());
        let id = start_and_record(&mut sm, 0);
        sm.handle(Event::Stop { now_ms: 100 });
        sm.handle(Event::ProcessingCompleted {
            session_id: id,
            now_ms: 1_000,
            original_text: "草稿内容".to_owned(),
            candidate_text: "草稿内容".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: DeliveryPlan::manual_only(),
        });

        // 20s pass -> 40s left.
        sm.handle(Event::Tick { now_ms: 21_000 });
        assert_eq!(sm.pending_draft().unwrap().remaining_ttl_ms, 40_000);

        // Start editing -> pause TTL for 120s.
        sm.handle(Event::DraftSetEditing {
            now_ms: 21_000,
            editing: true,
        });
        sm.handle(Event::Tick { now_ms: 141_000 });
        assert_eq!(sm.phase(), SessionPhase::PendingDraft);
        assert_eq!(sm.pending_draft().unwrap().remaining_ttl_ms, 40_000);

        // Stop editing -> resume countdown; 30s later -> 10s left.
        sm.handle(Event::DraftSetEditing {
            now_ms: 141_000,
            editing: false,
        });
        sm.handle(Event::Tick { now_ms: 171_000 });
        assert_eq!(sm.pending_draft().unwrap().remaining_ttl_ms, 10_000);

        // Resume editing, then lock screen MUST clear immediately despite editing = true.
        sm.handle(Event::DraftSetEditing {
            now_ms: 171_000,
            editing: true,
        });
        let lock_actions = sm.handle(Event::SensitiveOrLock { now_ms: 172_000 });
        assert_eq!(sm.phase(), SessionPhase::Idle);
        assert!(sm.pending_draft().is_none());
        assert_eq!(
            lock_actions,
            vec![
                Action::ClearMemory,
                Action::Notify(Notice::ClearedForPrivacy)
            ]
        );
    }

    #[test]
    fn draft_expires_when_not_editing() {
        let mut sm = SessionStateMachine::new(StateMachineConfig::default());
        let id = start_and_record(&mut sm, 0);
        sm.handle(Event::Stop { now_ms: 100 });
        sm.handle(Event::ProcessingCompleted {
            session_id: id,
            now_ms: 1_000,
            original_text: "草稿".to_owned(),
            candidate_text: "草稿".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: DeliveryPlan::manual_only(),
        });

        let expired = sm.handle(Event::Tick { now_ms: 61_000 });
        assert_eq!(sm.phase(), SessionPhase::Idle);
        assert_eq!(
            expired,
            vec![Action::ClearMemory, Action::Notify(Notice::DraftExpired)]
        );
    }

    #[test]
    fn selection_copy_and_failed_full_copy_retain_draft_while_success_clears() {
        let mut sm = SessionStateMachine::new(StateMachineConfig::default());
        let id = start_and_record(&mut sm, 0);
        sm.handle(Event::Stop { now_ms: 100 });
        sm.handle(Event::ProcessingCompleted {
            session_id: id,
            now_ms: 200,
            original_text: "完整草稿".to_owned(),
            candidate_text: "完整草稿".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: DeliveryPlan::manual_only(),
        });

        // Selection copy keeps draft.
        let sel = sm.handle(Event::DraftCopySelection { now_ms: 1_000 });
        assert_eq!(sm.phase(), SessionPhase::PendingDraft);
        assert_eq!(
            sel,
            vec![
                Action::CopySelectionOnly,
                Action::Notify(Notice::SelectionCopiedRetained)
            ]
        );

        // Failed full copy keeps draft for retry.
        let fail = sm.handle(Event::DraftCopyFullFailed { now_ms: 2_000 });
        assert_eq!(sm.phase(), SessionPhase::PendingDraft);
        assert_eq!(fail, vec![Action::Notify(Notice::DraftCopyFailedRetained)]);

        // Successful full copy clears draft.
        let ok = sm.handle(Event::DraftCopyFullSucceeded { now_ms: 3_000 });
        assert_eq!(sm.phase(), SessionPhase::Idle);
        assert_eq!(
            ok,
            vec![Action::ClearMemory, Action::Notify(Notice::DraftCopied)]
        );
    }

    #[test]
    fn terminal_focus_change_non_text_clipboard_and_risk_route_to_pending_draft() {
        let cases = [
            (
                DeliveryPlan {
                    target_trust: TargetTrust::Terminal,
                    ..trusted_plan()
                },
                RiskAssessment::Clear,
                NotSentReason::TerminalTarget,
            ),
            (
                DeliveryPlan {
                    target_trust: TargetTrust::FocusChanged,
                    ..trusted_plan()
                },
                RiskAssessment::Clear,
                NotSentReason::FocusChanged,
            ),
            (
                DeliveryPlan {
                    clipboard_state: ClipboardState::NonText,
                    ..trusted_plan()
                },
                RiskAssessment::Clear,
                NotSentReason::NonTextClipboard,
            ),
            (
                trusted_plan(),
                crate::risk::assess_risk("不要改 XDC", "改 XDC"),
                NotSentReason::RiskFlagged,
            ),
        ];

        for (plan, risk, expected_reason) in cases {
            let mut sm = SessionStateMachine::new(StateMachineConfig::default());
            let id = start_and_record(&mut sm, 0);
            sm.handle(Event::Stop { now_ms: 100 });
            let actions = sm.handle(Event::ProcessingCompleted {
                session_id: id,
                now_ms: 200,
                original_text: "原文".to_owned(),
                candidate_text: "候选".to_owned(),
                risk,
                degrade_reason: None,
                delivery_plan: plan,
            });
            assert_eq!(sm.phase(), SessionPhase::PendingDraft);
            assert!(
                !actions
                    .iter()
                    .any(|a| matches!(a, Action::AttemptSinglePaste { .. }))
            );
            assert_eq!(sm.pending_draft().unwrap().pending_reason, expected_reason);
        }
    }

    #[test]
    fn dispatched_and_unknown_outcomes_never_retry() {
        for outcome in [
            DeliveryOutcome::Dispatched,
            DeliveryOutcome::Unknown(UnknownReason::NoConfirmation),
            DeliveryOutcome::Unknown(UnknownReason::BackendError),
        ] {
            let mut sm = SessionStateMachine::new(StateMachineConfig::default());
            let id = start_and_record(&mut sm, 0);
            sm.handle(Event::Stop { now_ms: 100 });
            let paste_actions = sm.handle(Event::ProcessingCompleted {
                session_id: id,
                now_ms: 200,
                original_text: "安全文本".to_owned(),
                candidate_text: "安全文本".to_owned(),
                risk: RiskAssessment::Clear,
                degrade_reason: None,
                delivery_plan: trusted_plan(),
            });
            assert_eq!(sm.phase(), SessionPhase::Delivering);
            assert!(matches!(
                paste_actions.as_slice(),
                [Action::AttemptSinglePaste { session_id, .. }] if *session_id == id
            ));

            let done = sm.handle(Event::DeliveryFinished {
                session_id: id,
                now_ms: 300,
                outcome,
            });
            assert_eq!(sm.phase(), SessionPhase::Idle);
            assert!(
                !done
                    .iter()
                    .any(|a| matches!(a, Action::AttemptSinglePaste { .. }))
            );
            assert!(sm.recent_draft().is_some());
            assert_eq!(sm.recent_draft().unwrap().original_text, "安全文本");
            assert!(sm.recent_draft().unwrap().delivery_attempts >= 1);
        }
    }

    #[test]
    fn recent_draft_lifecycle_open_ttl_clear_on_lock_confirmed_and_new_start() {
        // 1. OpenRecentDraft expands to PendingDraft without allowing duplicate paste.
        let mut sm = SessionStateMachine::new(StateMachineConfig::default());
        let id = start_and_record(&mut sm, 0);
        sm.handle(Event::Stop { now_ms: 100 });
        sm.handle(Event::ProcessingCompleted {
            session_id: id,
            now_ms: 200,
            original_text: "原始口述".to_owned(),
            candidate_text: "整理草稿".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: trusted_plan(),
        });
        sm.handle(Event::DeliveryFinished {
            session_id: id,
            now_ms: 300,
            outcome: DeliveryOutcome::Dispatched,
        });
        assert_eq!(sm.phase(), SessionPhase::Idle);
        assert!(sm.recent_draft().is_some());

        let open = sm.handle(Event::OpenRecentDraft { now_ms: 1_000 });
        assert_eq!(sm.phase(), SessionPhase::PendingDraft);
        assert!(sm.recent_draft().is_none());
        assert!(
            open.iter()
                .any(|a| matches!(a, Action::Notify(Notice::DraftReady { .. })))
        );
        assert_eq!(sm.pending_draft().unwrap().original_text, "原始口述");

        let blocked_paste = sm.handle(Event::DraftRequestPaste {
            now_ms: 1_200,
            delivery_plan: trusted_plan(),
        });
        assert_eq!(
            blocked_paste,
            vec![Action::Notify(Notice::PasteBlockedKeptDraft(
                NotSentReason::AlreadyAttempted
            ))]
        );

        // 2. recent_draft does NOT block starting a new recording and is cleared when it starts.
        let mut sm2 = SessionStateMachine::new(StateMachineConfig::default());
        let id2 = start_and_record(&mut sm2, 0);
        sm2.handle(Event::Stop { now_ms: 100 });
        sm2.handle(Event::ProcessingCompleted {
            session_id: id2,
            now_ms: 200,
            original_text: "上一条".to_owned(),
            candidate_text: "上一条".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: trusted_plan(),
        });
        sm2.handle(Event::DeliveryFinished {
            session_id: id2,
            now_ms: 300,
            outcome: DeliveryOutcome::Unknown(UnknownReason::NoConfirmation),
        });
        assert!(sm2.recent_draft().is_some());
        let start_next = sm2.handle(Event::Start {
            now_ms: 500,
            preflight: Ok(()),
        });
        assert!(
            start_next
                .iter()
                .any(|a| matches!(a, Action::StartAudioCapture { .. }))
        );
        assert!(sm2.recent_draft().is_none());

        // 3. TTL expires recent_draft in Idle.
        let mut sm3 = SessionStateMachine::new(StateMachineConfig::default());
        let id3 = start_and_record(&mut sm3, 0);
        sm3.handle(Event::Stop { now_ms: 100 });
        sm3.handle(Event::ProcessingCompleted {
            session_id: id3,
            now_ms: 200,
            original_text: "到期草稿".to_owned(),
            candidate_text: "到期草稿".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: trusted_plan(),
        });
        sm3.handle(Event::DeliveryFinished {
            session_id: id3,
            now_ms: 300,
            outcome: DeliveryOutcome::Dispatched,
        });
        let tick = sm3.handle(Event::Tick { now_ms: 60_300 });
        assert!(sm3.recent_draft().is_none());
        assert_eq!(
            tick,
            vec![Action::ClearMemory, Action::Notify(Notice::DraftExpired)]
        );

        // 4. SensitiveOrLock clears recent_draft immediately.
        let mut sm4 = SessionStateMachine::new(StateMachineConfig::default());
        let id4 = start_and_record(&mut sm4, 0);
        sm4.handle(Event::Stop { now_ms: 100 });
        sm4.handle(Event::ProcessingCompleted {
            session_id: id4,
            now_ms: 200,
            original_text: "敏感草稿".to_owned(),
            candidate_text: "敏感草稿".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: trusted_plan(),
        });
        sm4.handle(Event::DeliveryFinished {
            session_id: id4,
            now_ms: 300,
            outcome: DeliveryOutcome::Dispatched,
        });
        assert!(sm4.recent_draft().is_some());
        sm4.handle(Event::SensitiveOrLock { now_ms: 400 });
        assert!(sm4.recent_draft().is_none());

        // 5. Confirmed clears recent_draft immediately.
        let mut sm5 = SessionStateMachine::new(StateMachineConfig::default());
        let id5 = start_and_record(&mut sm5, 0);
        sm5.handle(Event::Stop { now_ms: 100 });
        sm5.handle(Event::ProcessingCompleted {
            session_id: id5,
            now_ms: 200,
            original_text: "已确认".to_owned(),
            candidate_text: "已确认".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: trusted_plan(),
        });
        sm5.handle(Event::DeliveryFinished {
            session_id: id5,
            now_ms: 300,
            outcome: DeliveryOutcome::Confirmed,
        });
        assert!(sm5.recent_draft().is_none());
    }

    #[test]
    fn draft_update_text_preserves_original_and_pastes_edited_text() {
        let mut sm = SessionStateMachine::new(StateMachineConfig::default());
        let id = start_and_record(&mut sm, 0);
        sm.handle(Event::Stop { now_ms: 100 });
        sm.handle(Event::ProcessingCompleted {
            session_id: id,
            now_ms: 200,
            original_text: "原始转写".to_owned(),
            candidate_text: "整理候选".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: DeliveryPlan::manual_only(),
        });

        // Even after toggling to original view, editing updates candidate_text
        // and leaves original_text intact.
        sm.handle(Event::DraftToggleView { now_ms: 300 });
        assert_eq!(sm.pending_draft().unwrap().active_text(), "原始转写");

        sm.handle(Event::DraftUpdateText {
            now_ms: 400,
            text: "用户手改草稿".to_owned(),
        });
        assert_eq!(sm.pending_draft().unwrap().active_text(), "用户手改草稿");
        assert_eq!(sm.pending_draft().unwrap().original_text, "原始转写");

        // Tab still toggles back to raw original and back to edited draft.
        sm.handle(Event::DraftToggleView { now_ms: 500 });
        assert_eq!(sm.pending_draft().unwrap().active_text(), "原始转写");
        sm.handle(Event::DraftToggleView { now_ms: 600 });
        assert_eq!(sm.pending_draft().unwrap().active_text(), "用户手改草稿");

        // Subsequent DraftRequestPaste sends the edited text.
        let paste = sm.handle(Event::DraftRequestPaste {
            now_ms: 700,
            delivery_plan: trusted_plan(),
        });
        assert_eq!(
            paste,
            vec![Action::AttemptSinglePaste {
                session_id: id,
                text: "用户手改草稿".to_owned()
            }]
        );
    }

    #[test]
    fn debug_and_snapshot_never_leak_transcript_text() {
        let mut sm = SessionStateMachine::new(StateMachineConfig::default());
        let id = start_and_record(&mut sm, 0);
        sm.handle(Event::Stop { now_ms: 100 });
        sm.handle(Event::ProcessingCompleted {
            session_id: id,
            now_ms: 200,
            original_text: "PRIVATE_TRANSCRIPT_SECRET".to_owned(),
            candidate_text: "PRIVATE_CANDIDATE_SECRET".to_owned(),
            risk: RiskAssessment::Clear,
            degrade_reason: None,
            delivery_plan: DeliveryPlan::manual_only(),
        });

        let draft_dbg = format!("{:?}", sm.pending_draft().unwrap());
        let snap_json = serde_json::to_string(&sm.snapshot(300)).unwrap();
        assert!(!draft_dbg.contains("PRIVATE_TRANSCRIPT_SECRET"));
        assert!(!draft_dbg.contains("PRIVATE_CANDIDATE_SECRET"));
        assert!(!snap_json.contains("PRIVATE_TRANSCRIPT_SECRET"));
        assert!(!snap_json.contains("PRIVATE_CANDIDATE_SECRET"));
    }
}
