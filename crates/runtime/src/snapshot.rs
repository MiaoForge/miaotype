//! Pure projection from [`RuntimeInner`] into [`UiSnapshot`] and notice helpers.

use std::sync::Arc;

use crate::delivery::evaluate_draft_capabilities;
use crate::platform::{LockScreenState, LockStateFlag};
use crate::types::{NOTICE_DURATION_MS, RuntimeInner, UiSnapshot};
use miaotype_core::{
    Action, AutoAliasDecision, BlockedReason, Config, Notice, OpenAiCompatibleProvider,
    PolishProvider, SessionError, SessionPhase, extract_learned_alias,
    is_safe_manual_alias_suggestion,
};

pub(crate) fn build_polish_provider(config: &Config) -> Option<Arc<dyn PolishProvider>> {
    let pc = config.polish.as_ref()?;
    if !pc.enabled {
        return None;
    }
    OpenAiCompatibleProvider::from_config(pc)
        .ok()
        .map(|p| Arc::new(p) as Arc<dyn PolishProvider>)
}

pub(crate) fn apply_notice_actions(inner: &mut RuntimeInner, actions: &[Action], now_ms: u64) {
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
            Notice::RecordingLimitReached => Some("已达录音上限 · 转为待取草稿"),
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

pub(crate) fn build_ui_snapshot_inner(
    inner: &RuntimeInner,
    lock_state: &LockStateFlag,
    now_ms: u64,
    live_rms: f32,
) -> UiSnapshot {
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
        let polish_status = draft.polish_status;
        let polish_hint = polish_status.and_then(|status| status.draft_hint(draft.degrade_reason));
        let pending_hint = if lock_state.load() == LockScreenState::Unavailable {
            Some("锁屏监听不可用 · 请手动复制".to_owned())
        } else if inner.start_window.is_some_and(|w| {
            w.class == miaotype_delivery::WindowClass::MultiSurface
                || (w.class == miaotype_delivery::WindowClass::TitledMultiSurface
                    && !inner.config.window_level_paste)
        }) && inner.draft_custom_hint.is_none()
        {
            Some("无法确认输入框 · 请手动复制".to_owned())
        } else if !risk_summaries.is_empty() {
            // Risk strip takes precedence; keep only explicit custom hints (never bury under polish status).
            inner.draft_custom_hint.clone()
        } else {
            inner.draft_custom_hint.clone().or_else(|| {
                if draft.pending_reason == miaotype_core::NotSentReason::PolishDegraded {
                    polish_hint
                        .clone()
                        .or_else(|| pending_reason_hint(draft.pending_reason).map(str::to_owned))
                } else {
                    pending_reason_hint(draft.pending_reason)
                        .map(str::to_owned)
                        .or_else(|| polish_hint.clone())
                }
            })
        };
        let suggested_alias = if !draft.showing_original {
            inner
                .draft_initial_candidate
                .as_deref()
                .and_then(|initial| extract_learned_alias(initial, &draft.candidate_text))
                .filter(|(from, to)| {
                    if inner
                        .learning
                        .check_auto_alias(&inner.config.glossary, from, to)
                        == AutoAliasDecision::Allow
                    {
                        return true;
                    }
                    // Allow manual-only `+ 记词` prompt for TitleCase proper-noun typos
                    // (e.g. `Typelise` -> `Typeless`) without auto-saving, while still
                    // enforcing all glossary/conflict/blocked-source guards.
                    inner
                        .learning
                        .check_manual_alias_suggestion(&inner.config.glossary, from, to)
                        && is_safe_manual_alias_suggestion(from, to, &inner.config.glossary.terms)
                })
        } else {
            None
        };
        let disambiguations = if draft.showing_original {
            Vec::new()
        } else {
            draft.disambiguations.clone()
        };
        let repolish_busy = inner
            .active_repolish
            .as_ref()
            .is_some_and(|(sid, _, _, _)| *sid == draft.session_id);
        let can_undo_repolish = draft.repolish_undo.is_some();
        let repolish_remote_warning = inner
            .config
            .polish
            .as_ref()
            .is_some_and(|p| p.enabled && p.is_remote() && p.allow_remote);
        let capabilities = evaluate_draft_capabilities(inner, lock_state);
        return UiSnapshot::ExpandedDraftBar {
            draft_revision: draft.draft_revision,
            text: draft.active_text().to_owned(),
            original_text: draft.original_text.clone(),
            showing_original: draft.showing_original,
            risk_summaries,
            pending_hint,
            polish_status,
            suggested_alias,
            disambiguations,
            repolish_busy,
            can_undo_repolish,
            repolish_remote_warning,
            remaining_ttl_secs: draft.remaining_ttl_ms.div_ceil(1_000),
            editing: draft.editing,
            delivery_attempts: draft.delivery_attempts,
            capabilities,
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
        NotSentReason::NonTextClipboard => Some("剪贴板含图片、文件或富文本"),
        NotSentReason::ClipboardUncertain => Some("剪贴板已变更或无法读取"),
        NotSentReason::TerminalTarget => Some("终端保护"),
        NotSentReason::FocusChanged => Some("焦点已切换"),
        NotSentReason::UncertainTarget => Some("目标未知"),
        NotSentReason::RecordingLimitReached => Some("已达录音上限"),
        NotSentReason::PolishDegraded => Some("整理未完成 · 请核对原文"),
        NotSentReason::AlreadyAttempted => Some("已发出粘贴"),
        NotSentReason::QuickPasteDisabled | NotSentReason::RiskFlagged => None,
    }
}
