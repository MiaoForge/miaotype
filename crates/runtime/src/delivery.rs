//! Draft presentation actions (show, discard, copy, glossary learn) and
//! explicit/automatic delivery precheck & single-shot paste dispatch.

use crate::DaemonRuntime;
use crate::platform::{LockScreenState, LockStateFlag};
use crate::snapshot::apply_notice_actions;
use crate::types::{
    DISPATCHED_CAPSULE_DURATION_MS, DraftCapabilities, NOTICE_DURATION_MS, RuntimeInner,
};
use miaotype_core::{
    Action, Config, DEFAULT_AUTO_PROMOTE_THRESHOLD, Event, Notice, SessionPhase, StyleExample,
    extract_learned_aliases, extract_removed_fillers, is_safe_auto_style_example,
    save_config_to_toml_file, upsert_glossary_in_toml_file,
};
use miaotype_ipc::IpcResponse;

impl DaemonRuntime {
    pub(crate) fn trigger_show(&self) -> IpcResponse {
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
                let _ = inner.state_machine.handle(Event::DraftSetEditing {
                    now_ms: now,
                    editing: true,
                });
                let snap = self.build_ui_snapshot(&mut inner, now, 0.0);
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
                    let _ = inner.state_machine.handle(Event::DraftSetEditing {
                        now_ms: now,
                        editing: true,
                    });
                    let snap = self.build_ui_snapshot(&mut inner, now, 0.0);
                    let status = inner.state_machine.snapshot(now);
                    (IpcResponse::ok_status(status), Some(snap))
                } else {
                    apply_notice_actions(&mut inner, &actions, now);
                    let status = inner.state_machine.snapshot(now);
                    let snap = self.build_ui_snapshot(&mut inner, now, 0.0);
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
            self.emit_snapshot(snap);
        }
        resp
    }

    pub(crate) fn trigger_discard(&self) -> IpcResponse {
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
                inner.last_draft_edit_undo = None;
                apply_notice_actions(&mut inner, &actions, now);
                let status = inner.state_machine.snapshot(now);
                let snap = self.build_ui_snapshot(&mut inner, now, 0.0);
                (
                    IpcResponse::ok_notice(Notice::DraftDiscarded, Some(status)),
                    Some(snap),
                )
            }
        };
        if let Some(snap) = snap {
            self.emit_snapshot(snap);
        }
        resp
    }

    pub(crate) fn trigger_copy_full(&self) {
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
        let (persist, snap) = {
            let mut inner = self.inner.lock().unwrap();
            let ev = if copy_res.is_ok() {
                Event::DraftCopyFullSucceeded { now_ms: now }
            } else {
                Event::DraftCopyFullFailed { now_ms: now }
            };
            let actions = inner.state_machine.handle(ev);
            let mut persist = DraftLearnPersist::default();
            if copy_res.is_ok() {
                let initial = inner.draft_initial_candidate.take();
                let is_quick_ask = inner.draft_is_quick_ask;
                inner.expanded = false;
                inner.start_window = None;
                inner.draft_custom_hint = None;
                inner.draft_is_quick_ask = false;
                inner.last_draft_edit_undo = None;
                if !is_quick_ask && let Some(init) = initial {
                    persist = apply_draft_completion_learning(&mut inner, &init, &text, now);
                }
            }
            apply_notice_actions(&mut inner, &actions, now);
            if let Some(msg) = &persist.notice_override {
                inner.dispatched_capsule_until_ms = None;
                inner.transient_notice = Some((msg.clone(), now.saturating_add(3_500)));
            }
            (persist, self.build_ui_snapshot(&mut inner, now, 0.0))
        };
        persist.flush_to_disk();
        self.emit_snapshot(snap);
    }

    pub(crate) fn trigger_learn_alias(&self, from: &str, to: &str) {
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
            self.build_ui_snapshot(&mut inner, now, self.current_rms())
        };
        self.emit_snapshot(snap);
    }

    pub(crate) fn trigger_reload_glossary(&self) -> IpcResponse {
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
                Some(self.build_ui_snapshot(&mut inner, now, self.current_rms()))
            } else {
                None
            };
            (status, snap)
        };
        if let Some(s) = snap {
            self.emit_snapshot(s);
        }
        IpcResponse {
            asr_ready: None,
            ok: true,
            exit_code: miaotype_ipc::EXIT_OK,
            notice: None,
            message: Some("glossary reloaded".to_owned()),
            status: Some(status),
        }
    }

    pub(crate) fn trigger_paste(&self) -> IpcResponse {
        self.trigger_paste_with_mode(false)
    }

    pub(crate) fn trigger_paste_with_mode(&self, explicit_user_paste: bool) -> IpcResponse {
        let paste_ready = self.delivery.probe_capabilities().quick_paste_ready;
        let (quick_paste_enabled, window_level_paste, start_window) = {
            let mut inner = self.inner.lock().unwrap();
            inner.paste_trigger_ready = paste_ready;
            if inner.state_machine.pending_draft().is_none() {
                let status = inner.state_machine.snapshot(self.now_ms());
                return IpcResponse::blocked(
                    Notice::DraftDiscarded,
                    "no pending draft to paste",
                    Some(status),
                );
            }
            (
                inner.config.quick_paste_enabled,
                inner.config.window_level_paste,
                inner.start_window,
            )
        };

        // Re-check target window, lock state, and clipboard outside the lock before single paste attempt.
        let mut plan = self.delivery.evaluate_preconditions(
            quick_paste_enabled,
            window_level_paste,
            start_window.as_ref(),
        );
        if self.lock_state.is_blocking() {
            plan.sensitive = true;
        }
        if !paste_ready || self.lock_state.load() != LockScreenState::Unlocked {
            plan.target_trust = miaotype_core::TargetTrust::Uncertain;
        }
        // Explicit click on `粘贴 ↵` may overwrite a stale non-text clipboard (without restoring it),
        // while still strictly honoring terminal/focus/lock/quick_paste_enabled/tool checks.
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
            } else if explicit_user_paste
                && let Some(Notice::PasteBlockedKeptDraft(reason)) = blocked_notice
                && inner.state_machine.pending_draft().is_some()
                && !self.lock_state.is_blocking()
            {
                // Re-expand the draft bar with clear feedback so an explicit paste click never
                // vanishes silently when focus changed, switched to a terminal, or lacked tools.
                inner.expanded = true;
                inner.draft_custom_hint = Some(explicit_paste_blocked_feedback(reason).to_owned());
            }
            apply_notice_actions(&mut inner, &actions, now);
            (
                paste_cmd,
                blocked_notice,
                inner.state_machine.snapshot(now),
                self.build_ui_snapshot(&mut inner, now, 0.0),
            )
        };
        self.emit_snapshot(snap);

        if let Some((session_id, text)) = paste_cmd {
            let outcome = if self.lock_state.load() != LockScreenState::Unlocked {
                miaotype_core::DeliveryOutcome::NotSent(
                    miaotype_core::NotSentReason::UncertainTarget,
                )
            } else if explicit_user_paste {
                self.delivery.attempt_explicit_paste(&text)
            } else {
                self.delivery.attempt_single_paste(&text)
            };
            let done_now = self.now_ms();
            let (persist, final_notice, final_status, final_snap) = {
                let mut inner = self.inner.lock().unwrap();
                let done_actions = inner.state_machine.handle(Event::DeliveryFinished {
                    session_id,
                    now_ms: done_now,
                    outcome,
                });
                let mut persist = DraftLearnPersist::default();
                if matches!(outcome, miaotype_core::DeliveryOutcome::Dispatched) {
                    inner.dispatched_capsule_until_ms =
                        Some(done_now.saturating_add(DISPATCHED_CAPSULE_DURATION_MS));
                    if !inner.draft_is_quick_ask
                        && let Some(init) = inner.draft_initial_candidate.take()
                    {
                        persist =
                            apply_draft_completion_learning(&mut inner, &init, &text, done_now);
                    }
                } else if explicit_user_paste
                    && let miaotype_core::DeliveryOutcome::NotSent(reason) = outcome
                    && inner.state_machine.pending_draft().is_some()
                    && !self.lock_state.is_blocking()
                {
                    inner.expanded = true;
                    inner.draft_custom_hint =
                        Some(explicit_paste_blocked_feedback(reason).to_owned());
                }
                if inner.state_machine.phase() == SessionPhase::Idle {
                    inner.start_window = None;
                    inner.start_clipboard_fp = None;
                    inner.draft_initial_candidate = None;
                    inner.draft_custom_hint = None;
                    inner.draft_is_quick_ask = false;
                    inner.last_draft_edit_undo = None;
                }
                apply_notice_actions(&mut inner, &done_actions, done_now);
                if let Some(msg) = &persist.notice_override {
                    // Ensure the learned-word confirmation is visible instead of hidden by the dispatched pill.
                    inner.dispatched_capsule_until_ms = None;
                    inner.transient_notice = Some((msg.clone(), done_now.saturating_add(3_500)));
                }
                let final_notice = done_actions.iter().find_map(|a| match a {
                    Action::Notify(n) => Some(*n),
                    _ => None,
                });
                (
                    persist,
                    final_notice,
                    inner.state_machine.snapshot(done_now),
                    self.build_ui_snapshot(&mut inner, done_now, 0.0),
                )
            };
            persist.flush_to_disk();
            self.emit_snapshot(final_snap);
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
}

pub(crate) fn evaluate_draft_paste_permission(
    inner: &RuntimeInner,
    lock_state: &LockStateFlag,
) -> Result<(), &'static str> {
    if lock_state.is_blocking() {
        return Err("会话状态未确认 · 请按 Ctrl+C 复制");
    }
    if lock_state.load() == LockScreenState::Unavailable {
        return Err("锁屏监听不可用 · 请手动复制");
    }
    if inner
        .start_window
        .is_none_or(|w| !w.class.allows_paste(inner.config.window_level_paste))
    {
        return Err("无法确认输入框 · 请手动复制");
    }
    if inner.draft_is_quick_ask {
        return Err("快问回答请按 Ctrl+C 复制");
    }
    let Some(draft) = inner.state_machine.pending_draft() else {
        return Err("当前无待取草稿");
    };
    if draft.delivery_attempts >= 1 {
        return Err("本条已尝试粘贴 · 请按 Ctrl+C 复制");
    }
    if !inner.config.quick_paste_enabled {
        return Err("未开启快速粘贴 · 请按 Ctrl+C 复制");
    }
    if !inner.paste_trigger_ready {
        return Err("缺少粘贴工具 · 请按 Ctrl+C 复制");
    }
    Ok(())
}

pub(crate) fn evaluate_draft_capabilities(
    inner: &RuntimeInner,
    lock_state: &LockStateFlag,
) -> DraftCapabilities {
    let (can_paste, paste_blocked_reason) = match evaluate_draft_paste_permission(inner, lock_state)
    {
        Ok(()) => (true, None),
        Err(reason) => (false, Some(reason.to_owned())),
    };
    let (can_voice_edit, voice_edit_blocked_reason) = if lock_state.is_blocking() {
        (false, Some("会话状态未确认，暂不可追说".to_owned()))
    } else if inner.polish.is_none() {
        (false, Some("追说修改需要开启本地整理模型".to_owned()))
    } else if inner
        .config
        .polish
        .as_ref()
        .is_some_and(|p| p.enabled && !p.is_loopback_endpoint())
    {
        (false, Some("追说修改仅支持本地回环模型".to_owned()))
    } else {
        (true, None)
    };
    DraftCapabilities {
        can_copy: inner.state_machine.pending_draft().is_some(),
        can_paste,
        paste_blocked_reason,
        can_voice_edit,
        voice_edit_blocked_reason,
        can_undo_voice_edit: inner.last_draft_edit_undo.is_some(),
    }
}

pub(crate) fn explicit_paste_blocked_feedback(
    reason: miaotype_core::NotSentReason,
) -> &'static str {
    use miaotype_core::NotSentReason;
    match reason {
        NotSentReason::QuickPasteDisabled => "未开启快速粘贴 · 请按 Ctrl+C 复制",
        NotSentReason::TerminalTarget => "目标为终端，未粘贴 · 请按 Ctrl+C 复制",
        NotSentReason::FocusChanged => "焦点已切换，未粘贴 · 请按 Ctrl+C 复制",
        NotSentReason::UncertainTarget => "目标窗口不确定，未粘贴 · 请按 Ctrl+C 复制",
        NotSentReason::NonTextClipboard => "剪贴板保护，未粘贴 · 请按 Ctrl+C 复制",
        NotSentReason::ClipboardUncertain => "剪贴板状态异常，未粘贴 · 请按 Ctrl+C 复制",
        NotSentReason::AlreadyAttempted => "本条已尝试粘贴 · 请按 Ctrl+C 复制",
        _ => "未满足粘贴条件 · 请按 Ctrl+C 复制",
    }
}

#[derive(Default)]
struct DraftLearnPersist {
    glossary_upserts: Vec<(Option<std::path::PathBuf>, String, String)>,
    style_cfg_save: Option<(std::path::PathBuf, Config)>,
    learning_save: Option<(std::path::PathBuf, miaotype_core::LearningStore)>,
    notice_override: Option<String>,
}

impl DraftLearnPersist {
    fn flush_to_disk(self) {
        if let Some((path, cfg)) = self.style_cfg_save {
            let _ = save_config_to_toml_file(&path, &cfg);
        }
        for (cfg_path, from, to) in self.glossary_upserts {
            if let Some(path) = cfg_path.as_deref() {
                let _ = upsert_glossary_in_toml_file(path, Some((&from, &to)), Some(&to));
            }
        }
        if let Some((path, store)) = self.learning_save {
            let _ = store.save_atomic(&path);
        }
    }
}

/// Automatically learn deliberate edits made inside the draft bar when the user
/// accepts the draft via Copy or Paste (immediately learns word corrections into
/// the glossary, counts removed fillers, and records safe style examples).
fn apply_draft_completion_learning(
    inner: &mut RuntimeInner,
    initial: &str,
    final_text: &str,
    now_ms: u64,
) -> DraftLearnPersist {
    let mut persist = DraftLearnPersist::default();
    if initial == final_text {
        return persist;
    }

    let pairs = extract_learned_aliases(initial, final_text);
    let removed_fillers = extract_removed_fillers(initial, final_text);
    let style_candidate = is_safe_auto_style_example(initial, final_text);

    let mut learned_labels = Vec::new();
    let mut learning_dirty = false;
    let mut style_dirty = false;

    for (from, to) in pairs {
        let already_mapped =
            inner.config.glossary.aliases.get(&from).map(String::as_str) == Some(to.as_str());
        if already_mapped || inner.learning.is_ignored(&from, &to) {
            continue;
        }
        inner
            .config
            .glossary
            .aliases
            .insert(from.clone(), to.clone());
        if !inner.config.glossary.terms.iter().any(|t| t == &to) {
            inner.config.glossary.terms.push(to.clone());
        }
        inner.learning.record_term_hit(&to, now_ms);
        learning_dirty = true;
        learned_labels.push(format!("{from}→{to}"));
        persist
            .glossary_upserts
            .push((inner.config_path.clone(), from, to));
    }

    for filler in removed_fillers {
        if inner
            .config
            .style
            .remove_fillers
            .iter()
            .any(|f| f == &filler)
        {
            continue;
        }
        learning_dirty = true;
        if inner
            .learning
            .record_removed_filler(&filler, DEFAULT_AUTO_PROMOTE_THRESHOLD)
            && inner.config.style.remove_fillers.len() < 20
        {
            inner.config.style.remove_fillers.push(filler);
            style_dirty = true;
        }
    }

    if style_candidate {
        let spoken = initial.trim().to_owned();
        let polished = final_text.trim().to_owned();
        let dup = inner
            .config
            .style
            .examples
            .iter()
            .any(|e| e.spoken == spoken || e.polished == polished);
        if !dup {
            if inner.config.style.examples.len() >= 5 {
                inner.config.style.examples.remove(0);
            }
            inner
                .config
                .style
                .examples
                .push(StyleExample { spoken, polished });
            style_dirty = true;
        }
    }

    if style_dirty && let Some(path) = inner.config_path.clone() {
        persist.style_cfg_save = Some((path, inner.config.clone()));
    }
    if learning_dirty && let Some(path) = inner.learning_path.clone() {
        persist.learning_save = Some((path, inner.learning.clone()));
    }
    if !learned_labels.is_empty() {
        persist.notice_override = Some(format!("已记住词表：{}", learned_labels.join("、")));
    }

    persist
}
