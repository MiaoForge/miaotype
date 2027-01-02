//! Session lifecycle, periodic timer ticks, audio capture orchestration,
//! background ASR/polishing pipeline, and follow-up voice edit state transitions.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread;

use miaotype_audio::{
    AudioError, AudioEvent, CaptureHandle, SilenceConfig, analyze_and_trim_audio,
};
use miaotype_core::{
    Action, AutoAliasDecision, BlockedReason, DEFAULT_AUTO_PROMOTE_THRESHOLD, DeliveryPlan,
    EditCategory, Event, LearningSource, Notice, RecordAutoOutcome, RiskAssessment, SessionError,
    SessionId, SessionPhase, assess_risk, build_draft_edit_prompt, build_quick_ask_prompt,
    build_selection_command_prompt, classify_edit_changes, find_intra_batch_conflicts,
    normalize_learning_key, run_pipeline_with_context_prefs, sanitize_polish_output,
    today_local_date_string, unix_now_ms,
};
use miaotype_ipc::IpcResponse;

use crate::DaemonRuntime;
use crate::platform::LockScreenState;
use crate::snapshot::apply_notice_actions;
use crate::types::{
    CommandContext, DISPATCHED_CAPSULE_DURATION_MS, LEARN_SUGGESTION_DURATION_MS,
    NOTICE_DURATION_MS, POST_PASTE_WATCH_MS, PREPARING_TIMEOUT_MS, PostPasteWatch, RuntimeInner,
    SavedBaseDraft, UiSnapshot,
};
use miaotype_delivery::PrimarySelection;

impl DaemonRuntime {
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
                        inner.start_window = None;
                        inner.preparing_started_at = None;
                        inner.clear_draft_presentation();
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
            let watch_probe = if !self.lock_state.is_blocking()
                && !inner.learning.paused
                && inner.state_machine.phase() == SessionPhase::Idle
            {
                if let Some(watch) = &mut inner.post_paste_watch {
                    if now >= watch.expires_at_ms {
                        inner.post_paste_watch = None;
                        None
                    } else {
                        watch.tick_counter = watch.tick_counter.saturating_add(1);
                        let run_clip =
                            watch.clipboard_enabled && watch.tick_counter.is_multiple_of(3);
                        let run_atspi = watch.atspi_enabled && watch.tick_counter.is_multiple_of(6);
                        if run_clip || run_atspi {
                            Some((
                                watch.watch_id,
                                watch.pasted_text.clone(),
                                watch.baseline_clipboard.clone(),
                                run_clip,
                                run_atspi,
                                watch.target_window,
                                watch.last_atspi_text.clone(),
                            ))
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
            let snap = self.build_ui_snapshot(&mut inner, now, self.current_rms());
            (
                (stop_capture, start_proc),
                expired_preparing_handle,
                watch_probe,
                snap,
            )
        };
        let expired_preparing_handle_stopped = expired_preparing_handle.is_some();
        drop(expired_preparing_handle);

        // Probe plain clipboard (every 3rd tick) and opt-in AT-SPI2 focused editable text
        // (every 6th tick) outside the lock during the 30s watch window.
        // Re-verify `watch_id`, lock state, and Idle phase under the lock so late probes can
        // NEVER resurrect a suggestion after cancel, lock-screen, or a newer session.
        struct WatchLearningUpdate {
            expected_gen: u64,
            next_store: miaotype_core::LearningStore,
            promoted_labels: Vec<String>,
            first_suggestion: Option<(String, String)>,
        }
        let mut watch_learning_update: Option<WatchLearningUpdate> = None;
        if let Some((
            probe_watch_id,
            pasted_text,
            baseline_clipboard,
            run_clip,
            run_atspi,
            target_window,
            prev_atspi_text,
        )) = watch_probe
        {
            let mut observed_edited: Option<String> = None;
            let mut observed_source = LearningSource::ClipboardWatch;
            let mut atspi_sensitive = false;
            let mut next_atspi_debounce: Option<String> = None;

            if run_clip
                && let Some(copied) = self.delivery.read_plain_clipboard_text()
                && copied != pasted_text
                && Some(&copied) != baseline_clipboard.as_ref()
            {
                observed_edited = Some(copied);
                observed_source = LearningSource::ClipboardWatch;
            }

            if observed_edited.is_none() && run_atspi {
                // Verify active window hasn't changed before touching AT-SPI2.
                let same_window = match (target_window, self.delivery.capture_window_ref()) {
                    (Some(tw), Some(cw)) => tw.handle_hash == cw.handle_hash,
                    (None, _) => true,
                    _ => false,
                };
                if same_window {
                    match self.focused_text.read_focused_editable_text() {
                        crate::platform::FocusedTextObservation::SensitiveSkipped => {
                            atspi_sensitive = true;
                        }
                        crate::platform::FocusedTextObservation::EditableText(cur_text) => {
                            if cur_text != pasted_text {
                                if prev_atspi_text.as_deref() == Some(cur_text.as_str()) {
                                    // Stable across 2 consecutive probes (~1s): user paused editing.
                                    observed_edited = Some(cur_text);
                                    observed_source = LearningSource::AtspiWatch;
                                } else {
                                    next_atspi_debounce = Some(cur_text);
                                }
                            }
                        }
                        crate::platform::FocusedTextObservation::Unavailable => {}
                    }
                }
            }

            if atspi_sensitive {
                let mut inner = self.inner.lock().unwrap();
                if inner
                    .post_paste_watch
                    .as_ref()
                    .is_some_and(|w| w.watch_id == probe_watch_id)
                {
                    inner.post_paste_watch = None;
                }
            } else if let Some(debounce_text) = next_atspi_debounce {
                let mut inner = self.inner.lock().unwrap();
                if let Some(w) = inner
                    .post_paste_watch
                    .as_mut()
                    .filter(|w| w.watch_id == probe_watch_id)
                {
                    w.last_atspi_text = Some(debounce_text);
                }
            } else if let Some(edited) = observed_edited {
                let mut inner = self.inner.lock().unwrap();
                let watch_still_valid = inner
                    .post_paste_watch
                    .as_ref()
                    .is_some_and(|w| w.watch_id == probe_watch_id && now < w.expires_at_ms);
                if watch_still_valid
                    && !inner.learning.paused
                    && !self.lock_state.is_blocking()
                    && inner.state_machine.phase() == SessionPhase::Idle
                {
                    let categories =
                        classify_edit_changes(&pasted_text, &edited, &inner.config.glossary, true);
                    let skip_sensitive = categories
                        .iter()
                        .any(|c| matches!(c, EditCategory::SkippedSensitive));
                    let mut pairs = Vec::new();
                    let mut ambiguous_pairs = Vec::new();
                    let mut removed_fillers = Vec::new();
                    let mut layout_prefs = Vec::new();
                    if !skip_sensitive {
                        for cat in categories {
                            match cat {
                                EditCategory::SpellingCorrection { from, to } => {
                                    pairs.push((from, to));
                                }
                                EditCategory::AmbiguousCandidate { from, to } => {
                                    ambiguous_pairs.push((from, to));
                                }
                                EditCategory::FillerStat(f) => removed_fillers.push(f),
                                EditCategory::LayoutPreference(p) => layout_prefs.push(p),
                                EditCategory::SkippedSensitive
                                | EditCategory::SkippedMeaningChange
                                | EditCategory::SkippedUnalignable => {}
                            }
                        }
                    }
                    if !pairs.is_empty()
                        || !ambiguous_pairs.is_empty()
                        || !removed_fillers.is_empty()
                        || !layout_prefs.is_empty()
                    {
                        let inner_ref: &mut RuntimeInner = &mut inner;
                        inner_ref.post_paste_watch = None;
                        let obs_key = format!("watch:{probe_watch_id}");
                        if inner_ref.mark_learning_event_seen(&obs_key) {
                            let expected_gen = inner_ref.learning_gen;
                            let mut next_learning = inner_ref.learning.clone();
                            let wall_ms = unix_now_ms();
                            let safe_batch: Vec<(String, String)> = pairs
                                .iter()
                                .filter(|(f, t)| {
                                    matches!(
                                        next_learning.check_auto_alias(
                                            &inner_ref.config.glossary,
                                            f,
                                            t
                                        ),
                                        AutoAliasDecision::Allow | AutoAliasDecision::Conflict
                                    )
                                })
                                .cloned()
                                .collect();
                            let batch_conflicts = find_intra_batch_conflicts(&safe_batch);

                            let mut seen_pairs = std::collections::BTreeSet::new();
                            let mut first_suggestion: Option<(String, String)> = None;
                            let mut promoted_labels: Vec<String> = Vec::new();
                            let mut learning_dirty = false;

                            for (from, to) in pairs {
                                let nf = normalize_learning_key(&from);
                                let dedup_key = (nf.clone(), to.trim().to_owned());
                                if !seen_pairs.insert(dedup_key) {
                                    continue;
                                }
                                if batch_conflicts.contains(&nf) {
                                    if next_learning.block_source(&from) {
                                        learning_dirty = true;
                                    }
                                    continue;
                                }
                                match next_learning.record_auto_correction_with_meta(
                                    &inner_ref.config.glossary,
                                    &from,
                                    &to,
                                    observed_source,
                                    now,
                                    wall_ms,
                                    DEFAULT_AUTO_PROMOTE_THRESHOLD,
                                ) {
                                    RecordAutoOutcome::Promoted => {
                                        learning_dirty = true;
                                        promoted_labels.push(format!("{from}→{to}"));
                                    }
                                    RecordAutoOutcome::Recorded => {
                                        learning_dirty = true;
                                        if first_suggestion.is_none() {
                                            first_suggestion = Some((from, to));
                                        }
                                    }
                                    RecordAutoOutcome::Conflicted => {
                                        learning_dirty = true;
                                    }
                                    RecordAutoOutcome::AlreadyMapped
                                    | RecordAutoOutcome::Rejected => {}
                                }
                            }

                            let watch_scene = DaemonRuntime::resolve_scene_for_window(
                                inner_ref.config.glossary.scene,
                                inner_ref.config.glossary.auto_scene_enabled,
                                inner_ref.start_window.as_ref(),
                            );
                            for (from, to) in ambiguous_pairs {
                                let recorded = next_learning.record_ambiguous_candidate(
                                    &inner_ref.config.glossary,
                                    &from,
                                    &to,
                                    observed_source,
                                    now,
                                    wall_ms,
                                );
                                if recorded {
                                    learning_dirty = true;
                                    if !inner_ref.learning_load_failed && !inner_ref.learning.paused
                                    {
                                        let ctx_key = format!("{obs_key}:ctx:{from}->{to}");
                                        inner_ref.context_prefs.observe_edit(
                                            &pasted_text,
                                            &edited,
                                            &from,
                                            &to,
                                            watch_scene,
                                            Some(&ctx_key),
                                        );
                                    }
                                }
                            }

                            for filler in removed_fillers {
                                if inner_ref
                                    .config
                                    .style
                                    .remove_fillers
                                    .iter()
                                    .any(|f| f == &filler)
                                {
                                    continue;
                                }
                                if next_learning.observe_removed_filler(&filler) {
                                    learning_dirty = true;
                                }
                            }

                            for pref in layout_prefs {
                                if next_learning.observe_layout_preference(pref) {
                                    learning_dirty = true;
                                }
                            }

                            if learning_dirty {
                                watch_learning_update = Some(WatchLearningUpdate {
                                    expected_gen,
                                    next_store: next_learning,
                                    promoted_labels,
                                    first_suggestion,
                                });
                            }
                        }
                    }
                }
            }
        }
        if let Some(WatchLearningUpdate {
            expected_gen,
            next_store,
            promoted_labels,
            first_suggestion,
        }) = watch_learning_update
        {
            match self.commit_learning_update(expected_gen, next_store) {
                Ok(true) => {
                    let mut inner = self.inner.lock().unwrap();
                    if !promoted_labels.is_empty() {
                        inner.dispatched_capsule_until_ms = None;
                        inner.transient_notice = Some((
                            format!("已自动记住：{}", promoted_labels.join("、")),
                            now.saturating_add(3_500),
                        ));
                    } else if let Some((from, to)) = first_suggestion {
                        inner.learn_suggestion =
                            Some((from, to, now.saturating_add(LEARN_SUGGESTION_DURATION_MS)));
                    }
                    snap = self.build_ui_snapshot(&mut inner, now, self.current_rms());
                }
                Ok(false) => {
                    // Concurrent reload/pause/clear/revoke superseded this snapshot; do not overwrite or notify.
                }
                Err(_) => {
                    let mut inner = self.inner.lock().unwrap();
                    inner.dispatched_capsule_until_ms = None;
                    inner.transient_notice = Some((
                        "自动学习写入失败".to_owned(),
                        now.saturating_add(NOTICE_DURATION_MS),
                    ));
                    snap = self.build_ui_snapshot(&mut inner, now, self.current_rms());
                }
            }
        }

        self.emit_snapshot(snap);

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

    pub(crate) fn trigger_command_toggle(&self) -> IpcResponse {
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
        if self.lock_state.is_blocking() {
            return self.emit_notice_blocked(
                Notice::Blocked(BlockedReason::SensitiveOrLocked),
                "会话已锁定或锁屏状态未确认，已拒绝录音",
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

        let ctx = match self.delivery.read_primary_selection() {
            PrimarySelection::Selected(selected_text) if sel_enabled => {
                CommandContext::Selection { selected_text }
            }
            PrimarySelection::Selected(_) => {
                return self.emit_notice_blocked(
                    Notice::Blocked(BlockedReason::Busy),
                    "划词指令未开启，未触发离线快问",
                    status,
                );
            }
            PrimarySelection::Empty if ask_enabled => CommandContext::QuickAsk,
            PrimarySelection::Empty => {
                return self.emit_notice_blocked(
                    Notice::Blocked(BlockedReason::Busy),
                    "请先划选文本再按 右 Alt + Space",
                    status,
                );
            }
            PrimarySelection::Unavailable => {
                return self.emit_notice_blocked(
                    Notice::Blocked(BlockedReason::Busy),
                    "无法读取当前选区，未触发离线快问",
                    status,
                );
            }
        };

        self.trigger_start_with_command(true, Some(ctx))
    }

    pub(crate) fn trigger_draft_voice_edit(&self) -> IpcResponse {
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
        if self.lock_state.is_blocking() {
            let snap = {
                let mut inner = self.inner.lock().unwrap();
                inner.draft_custom_hint = Some("会话已锁定或状态未确认，已拒绝录音".to_owned());
                self.build_ui_snapshot(&mut inner, now, 0.0)
            };
            self.emit_snapshot(snap);
            return IpcResponse::blocked(
                Notice::Blocked(BlockedReason::SensitiveOrLocked),
                "会话已锁定或状态未确认，已拒绝录音",
                Some(status),
            );
        }
        if !has_local_polish {
            let msg = "追说修改仅支持本地整理模型";
            let snap = {
                let mut inner = self.inner.lock().unwrap();
                inner.draft_custom_hint = Some(msg.to_owned());
                self.build_ui_snapshot(&mut inner, now, 0.0)
            };
            self.emit_snapshot(snap);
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

    pub(crate) fn trigger_undo_draft_voice_edit(&self) {
        let now = self.now_ms();
        let snap = {
            let mut inner = self.inner.lock().unwrap();
            if inner.state_machine.phase() != SessionPhase::PendingDraft {
                return;
            }
            let Some(prev) = inner.last_draft_edit_undo.take() else {
                return;
            };
            restore_saved_draft(&mut inner, prev, now);
            inner.draft_custom_hint = Some("已撤销上次追说修改".to_owned());
            self.build_ui_snapshot(&mut inner, now, 0.0)
        };
        self.emit_snapshot(snap);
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
            self.build_ui_snapshot(&mut inner, now, 0.0)
        };
        self.emit_snapshot(snap);
        IpcResponse::blocked(notice, message, Some(status))
    }

    pub(crate) fn trigger_start(&self, is_toggle: bool) -> IpcResponse {
        self.trigger_start_with_command(is_toggle, None)
    }

    fn trigger_start_with_command(
        &self,
        is_toggle: bool,
        command_ctx: Option<CommandContext>,
    ) -> IpcResponse {
        // Capture starting window reference and privacy-safe clipboard fingerprint outside the lock.
        let win_ref = self.delivery.capture_window_ref();
        let clip_fp = self.delivery.clipboard_fingerprint().ok();
        let now = self.now_ms();

        let (actions, status_after, snap) = {
            let mut inner = self.inner.lock().unwrap();
            // Check session lock state AND live ASR engine readiness under the SAME lock as
            // the state transition so we never open the microphone while locked or unwired.
            let asr_status = self.asr_engine_status();
            let preflight = if self.lock_state.is_blocking() {
                Err(BlockedReason::SensitiveOrLocked)
            } else if !asr_status.is_ready() {
                Err(BlockedReason::ModelNotReady)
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
                    inner.start_clipboard_fp = clip_fp;
                    inner.active_command = command_ctx.map(|ctx| (*session_id, ctx));
                    inner.preparing_started_at = Some((*session_id, now));
                    inner.expanded = false;
                    inner.draft_initial_candidate = None;
                    inner.draft_custom_hint = None;
                    inner.draft_is_quick_ask = false;
                    inner.dispatched_capsule_until_ms = None;
                    if !matches!(
                        inner.active_command,
                        Some((_, CommandContext::DraftEdit(_)))
                    ) {
                        inner.last_draft_edit_undo = None;
                    }
                    inner.post_paste_watch = None;
                    inner.learn_suggestion = None;
                    inner.transient_notice = None;
                    self.live_rms_bits
                        .store(0.0f32.to_bits(), Ordering::Release);
                }
                apply_notice_actions(&mut inner, &actions, now);
                if actions.iter().any(|a| {
                    matches!(
                        a,
                        Action::Notify(Notice::Blocked(BlockedReason::ModelNotReady))
                    )
                }) {
                    let detail = asr_status.blocked_notice();
                    if !detail.is_empty() {
                        inner.transient_notice =
                            Some((detail, now.saturating_add(NOTICE_DURATION_MS)));
                    }
                }
            }
            let snap = self.build_ui_snapshot(&mut inner, now, self.current_rms());
            (actions, inner.state_machine.snapshot(now), snap)
        };
        self.emit_snapshot(snap);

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
                            rt_cb.build_ui_snapshot(&mut inner, frame_now, rt_cb.current_rms())
                        };
                        rt_cb.emit_snapshot(snap);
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
                                fallback_snap = Some(self.build_ui_snapshot(
                                    &mut inner,
                                    fb_now,
                                    self.current_rms(),
                                ));
                            }
                        } else {
                            stale_handle = Some(handle);
                        }
                    }
                    drop(stale_handle);
                    if let Some(s) = fallback_snap {
                        self.emit_snapshot(s);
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
                            self.build_ui_snapshot(&mut inner, err_now, 0.0),
                            inner.state_machine.snapshot(err_now),
                        )
                    };
                    self.emit_snapshot(snap);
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

    pub(crate) fn trigger_stop(&self) -> IpcResponse {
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
                self.build_ui_snapshot(&mut inner, now, 0.0),
            )
        };
        self.emit_snapshot(snap);

        if let Some((sid, handle)) = handle_opt {
            self.finish_capture_and_spawn_processing(sid, handle);
            return IpcResponse::ok_notice(Notice::Processing, Some(status));
        }

        IpcResponse::ok_status(status)
    }

    pub(crate) fn trigger_cancel(&self) {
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
                inner.last_draft_edit_undo = None;
                apply_notice_actions(&mut inner, &actions, now);
            }
            (handle, self.build_ui_snapshot(&mut inner, now, 0.0))
        };
        drop(handle);
        self.resume_mpris_async();
        self.live_rms_bits
            .store(0.0f32.to_bits(), Ordering::Release);
        self.emit_snapshot(snap);
    }

    pub(crate) fn trigger_sensitive_or_lock(&self) {
        let now = self.now_ms();
        let (handle, snap) = {
            let mut inner = self.inner.lock().unwrap();
            let actions = inner
                .state_machine
                .handle(Event::SensitiveOrLock { now_ms: now });
            // On screen lock, drop paused player list without auto-resuming playback!
            inner.mpris_paused_players.clear();
            let handle = inner.clear_all_ephemeral();
            apply_notice_actions(&mut inner, &actions, now);
            let seq = self.allocate_snapshot_seq(&mut inner);
            (handle, (seq, UiSnapshot::Hidden))
        };
        drop(handle);
        self.live_rms_bits
            .store(0.0f32.to_bits(), Ordering::Release);
        self.emit_snapshot(snap);
    }

    pub(crate) fn finish_capture_and_spawn_processing(
        &self,
        session_id: SessionId,
        handle: CaptureHandle,
    ) {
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
                        rt.build_ui_snapshot(&mut inner, now, 0.0)
                    };
                    rt.emit_snapshot(snap);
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
                    rt.build_ui_snapshot(&mut inner, now, 0.0)
                };
                rt.emit_snapshot(snap);
                return;
            }

            if !rt.is_active_processing(session_id) {
                return;
            }

            let (asr_engine, _, engine_hotwords) = rt.current_asr_engine_with_hotwords();
            let asr_text = match asr_engine.transcribe(&trimmed.samples) {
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
                        rt.build_ui_snapshot(&mut inner, now, 0.0)
                    };
                    rt.emit_snapshot(snap);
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
                manual_glossary,
                glossary,
                learning_snap,
                context_prefs_snap,
                scene,
                style,
                polish,
                polish_is_loopback,
                quick_paste_enabled,
                window_level_paste,
                clipboard_learn_enabled,
                start_window,
                start_clipboard_fp,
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
                let scene = DaemonRuntime::resolve_scene_for_window(
                    inner.config.glossary.scene,
                    inner.config.glossary.auto_scene_enabled,
                    inner.start_window.as_ref(),
                );
                (
                    cmd_ctx,
                    edit_text,
                    inner.config.glossary.clone(),
                    inner.learning.effective_glossary(&inner.config.glossary),
                    inner.learning.clone(),
                    inner.context_prefs.clone(),
                    scene,
                    inner.config.style.clone(),
                    inner.polish.clone(),
                    is_loopback,
                    inner.config.quick_paste_enabled,
                    inner.config.window_level_paste && inner.config.quick_paste_enabled,
                    inner.config.features.clipboard_learn_enabled,
                    inner.start_window,
                    inner.start_clipboard_fp,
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
                        rt.build_ui_snapshot(&mut inner, now, 0.0)
                    };
                    rt.emit_snapshot(snap);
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
                        // Re-evaluate Layer 3 semantic risk against the pre-edit draft so
                        // accidental number/unit/negation/entity changes are surfaced clearly.
                        let revised_risk = assess_risk(&base_text, &revised_text);
                        let undo_snapshot = base.clone();
                        let mut updated = base.draft;
                        // Preserve original_text (for Tab) and delivery_attempts (at-most-once auto paste).
                        updated.candidate_text = revised_text;
                        updated.risk = revised_risk;
                        updated.polish_status = Some(if updated.candidate_text != base_text {
                            miaotype_core::PolishStatus::Polished
                        } else {
                            miaotype_core::PolishStatus::Unchanged
                        });
                        updated.degrade_reason = None;
                        updated.showing_original = false;
                        updated.editing = false;
                        inner.state_machine.restore_pending_draft(updated, done_now);
                        inner.start_window = base.start_window;
                        inner.draft_custom_hint = Some("已完成追说修改".to_owned());
                        inner.draft_is_quick_ask = base.is_quick_ask;
                        inner.draft_initial_candidate = base.initial_candidate;
                        inner.last_draft_edit_undo = Some(undo_snapshot);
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
                    rt.build_ui_snapshot(&mut inner, done_now, 0.0)
                };
                rt.emit_snapshot(snap);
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
                        rt.build_ui_snapshot(&mut inner, now, 0.0)
                    };
                    rt.emit_snapshot(snap);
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
                        rt.build_ui_snapshot(&mut inner, now, 0.0)
                    };
                    rt.emit_snapshot(snap);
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
                        rt.build_ui_snapshot(&mut inner, now, 0.0)
                    };
                    rt.emit_snapshot(snap);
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
                    rt.build_ui_snapshot(&mut inner, done_now, 0.0)
                };
                rt.emit_snapshot(snap);
                return;
            }

            let polish_started_ms = rt.now_ms();
            let hotword_echo_suspected =
                miaotype_core::detect_hotword_list_echo(&asr_text, &engine_hotwords);
            // Short-circuit BEFORE calling any polish provider (especially remote) when
            // ASR output looks like a verbatim/near-verbatim echo of the loaded hotword list.
            let pipeline = if hotword_echo_suspected {
                miaotype_core::PipelineResult {
                    original_text: asr_text.clone(),
                    manual_baseline_text: asr_text.clone(),
                    layer1_text: asr_text.clone(),
                    candidate_text: asr_text.clone(),
                    matched_terms: Vec::new(),
                    applied_aliases: 0,
                    scene,
                    polish_status: miaotype_core::PolishStatus::Disabled,
                    degrade_reason: None,
                    risk: RiskAssessment::Flagged(vec![
                        miaotype_core::RiskFinding::custom_warning(
                            miaotype_core::RiskKind::IdentifierChanged,
                            "疑似热词表回显 · 已跳过整理与自动投递，请核对或查看原文",
                        ),
                    ]),
                    disambiguations: Vec::new(),
                }
            } else {
                run_pipeline_with_context_prefs(
                    &asr_text,
                    &manual_glossary,
                    &glossary,
                    Some(&learning_snap),
                    Some(&context_prefs_snap),
                    scene,
                    polish.as_deref(),
                    &style,
                    polish_is_loopback,
                )
            };
            let polish_elapsed_ms = rt.now_ms().saturating_sub(polish_started_ms);
            let has_disambiguations = !pipeline.disambiguations.is_empty();
            let mut delivery_plan = rt.delivery.evaluate_preconditions(
                if hotword_echo_suspected || has_disambiguations {
                    false
                } else {
                    quick_paste_enabled
                },
                window_level_paste,
                start_window.as_ref(),
            );
            let lock = rt.lock_state.load();
            if lock.is_blocking() {
                delivery_plan.sensitive = true;
            } else if lock == LockScreenState::Unavailable {
                delivery_plan.target_trust = miaotype_core::TargetTrust::Uncertain;
            }
            // A higher-priority risk or disabled quick paste can mask the focus
            // reason in the state machine. Check the observed target directly.
            let hide_body = matches!(
                delivery_plan.target_trust,
                miaotype_core::TargetTrust::FocusChanged | miaotype_core::TargetTrust::Uncertain
            );
            // Protect any newer clipboard copy made during recording/processing (PRD R07).
            if delivery_plan.quick_paste_enabled
                && delivery_plan.clipboard_state == miaotype_core::ClipboardState::SafePlainText
            {
                match (start_clipboard_fp, rt.delivery.clipboard_fingerprint()) {
                    (Some(start_fp), Ok(cur_fp)) if cur_fp != start_fp => {
                        delivery_plan.clipboard_state = miaotype_core::ClipboardState::Uncertain;
                    }
                    (_, Err(_)) | (None, _) => {
                        delivery_plan.clipboard_state = miaotype_core::ClipboardState::Uncertain;
                    }
                    _ => {}
                }
            }

            let done_now = rt.now_ms();
            let candidate_chars = pipeline.candidate_text.chars().count() as u64;
            let has_candidate = !pipeline.candidate_text.trim().is_empty();
            let paste_ready = rt.delivery.probe_capabilities().quick_paste_ready;
            let (paste_cmd, stats_to_save, term_usage_update, snap) = {
                let mut inner = rt.inner.lock().unwrap();
                inner.paste_trigger_ready = paste_ready;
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
                    if !hotword_echo_suspected {
                        inner.stats.record_polish_outcome(
                            pipeline.polish_status.reason_code(),
                            polish_elapsed_ms,
                        );
                    }
                    inner
                        .stats_path
                        .clone()
                        .map(|path| (path, inner.stats.clone()))
                } else {
                    None
                };
                let mut term_usage_update = None;
                if completed_valid {
                    // Attach polish status & P1.1 metadata directly to the draft (pending or
                    // delivering) so they survive into `recent_draft` and delivery fallbacks.
                    inner.state_machine.set_draft_polish_status(
                        session_id,
                        if hotword_echo_suspected {
                            None
                        } else {
                            Some(pipeline.polish_status)
                        },
                    );
                    inner.state_machine.set_draft_p11_meta(
                        session_id,
                        pipeline.manual_baseline_text,
                        pipeline.disambiguations,
                    );
                    inner
                        .state_machine
                        .set_draft_hotword_echo(session_id, hotword_echo_suspected);
                    if !hotword_echo_suspected
                        && !pipeline.matched_terms.is_empty()
                        && !inner.learning.paused
                        && !inner.learning_load_failed
                    {
                        let wall_ms = unix_now_ms();
                        let expected_gen = inner.learning_gen;
                        let mut next_learning = inner.learning.clone();
                        for term in &pipeline.matched_terms {
                            next_learning.record_term_hit(term, wall_ms);
                        }
                        term_usage_update = Some((expected_gen, next_learning));
                    }
                }
                if completed_valid && let Some(draft) = inner.state_machine.pending_draft() {
                    inner.draft_initial_candidate = Some(draft.candidate_text.clone());
                    inner.draft_custom_hint = if hotword_echo_suspected {
                        Some("疑似热词表回显 · 已跳过整理与自动投递，请查看原文".to_owned())
                    } else if has_disambiguations && quick_paste_enabled {
                        Some("存在易混词建议 · 已暂停自动投递，请点选或手动取用".to_owned())
                    } else {
                        None
                    };
                    inner.draft_is_quick_ask = false;
                    if (inner.config.auto_expand_draft || hotword_echo_suspected) && !hide_body {
                        inner.expanded = true;
                        let _ = inner.state_machine.handle(Event::DraftSetEditing {
                            now_ms: done_now,
                            editing: true,
                        });
                    }
                }
                apply_notice_actions(&mut inner, &actions, done_now);
                (
                    paste_cmd,
                    stats_to_save,
                    term_usage_update,
                    rt.build_ui_snapshot(&mut inner, done_now, 0.0),
                )
            };
            // Persist `term_usage` BEFORE emitting the draft snapshot so `learning_gen` is
            // already settled before any user Copy/Paste/Edit action can snapshot it.
            if let Some((expected_gen, next_learning)) = term_usage_update {
                let _ = rt.commit_learning_update(expected_gen, next_learning);
            }
            if let Some((path, snapshot)) = stats_to_save {
                let _ = snapshot.save_to_file_atomic(&path);
            }
            rt.emit_snapshot(snap);

            if let Some((sid, text)) = paste_cmd {
                // Re-verify session, lock state, target window, and clipboard fingerprint
                // immediately before touching clipboard or sending Ctrl+v.
                let still_enabled = {
                    let inner = rt.inner.lock().unwrap();
                    let snap = inner.state_machine.snapshot(rt.now_ms());
                    if snap.active_session_id != Some(sid) || snap.phase != SessionPhase::Delivering
                    {
                        return;
                    }
                    inner.config.quick_paste_enabled
                        && start_window
                            .is_some_and(|w| w.class.allows_paste(inner.config.window_level_paste))
                };
                let pre_paste_block: Option<miaotype_core::NotSentReason> = if !still_enabled
                    || rt.lock_state.load() != LockScreenState::Unlocked
                {
                    Some(miaotype_core::NotSentReason::UncertainTarget)
                } else {
                    let live_plan = rt.delivery.evaluate_preconditions(
                        quick_paste_enabled,
                        window_level_paste,
                        start_window.as_ref(),
                    );
                    match live_plan.target_trust {
                        miaotype_core::TargetTrust::Terminal => {
                            Some(miaotype_core::NotSentReason::TerminalTarget)
                        }
                        miaotype_core::TargetTrust::FocusChanged => {
                            Some(miaotype_core::NotSentReason::FocusChanged)
                        }
                        miaotype_core::TargetTrust::Uncertain => {
                            Some(miaotype_core::NotSentReason::UncertainTarget)
                        }
                        miaotype_core::TargetTrust::TrustedRegular => {
                            match live_plan.clipboard_state {
                                miaotype_core::ClipboardState::NonText => {
                                    Some(miaotype_core::NotSentReason::NonTextClipboard)
                                }
                                miaotype_core::ClipboardState::Uncertain => {
                                    Some(miaotype_core::NotSentReason::ClipboardUncertain)
                                }
                                miaotype_core::ClipboardState::SafePlainText => {
                                    match (start_clipboard_fp, rt.delivery.clipboard_fingerprint())
                                    {
                                        (Some(start_fp), Ok(cur_fp)) if cur_fp == start_fp => None,
                                        _ => Some(miaotype_core::NotSentReason::ClipboardUncertain),
                                    }
                                }
                            }
                        }
                    }
                };

                let baseline_clipboard = if pre_paste_block.is_none() && clipboard_learn_enabled {
                    rt.delivery.read_plain_clipboard_text()
                } else {
                    None
                };
                let outcome = match pre_paste_block {
                    Some(reason) => miaotype_core::DeliveryOutcome::NotSent(reason),
                    None if rt.lock_state.load() != LockScreenState::Unlocked => {
                        miaotype_core::DeliveryOutcome::NotSent(
                            miaotype_core::NotSentReason::UncertainTarget,
                        )
                    }
                    None => rt.delivery.attempt_single_paste(&text),
                };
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
                        let atspi_enabled = inner.config.features.atspi_inplace_learn_enabled;
                        if (clipboard_learn_enabled || atspi_enabled)
                            && !inner.learning.paused
                            && !rt.lock_state.is_blocking()
                        {
                            let wid = inner.next_watch_id;
                            inner.next_watch_id = inner.next_watch_id.wrapping_add(1).max(1);
                            inner.post_paste_watch = Some(PostPasteWatch {
                                watch_id: wid,
                                pasted_text: text,
                                baseline_clipboard,
                                clipboard_enabled: clipboard_learn_enabled,
                                atspi_enabled,
                                target_window: start_window,
                                last_atspi_text: None,
                                expires_at_ms: fin_now.saturating_add(POST_PASTE_WATCH_MS),
                                tick_counter: 0,
                            });
                        }
                    }
                    if accepted
                        && matches!(
                            outcome,
                            miaotype_core::DeliveryOutcome::Unknown(_)
                                | miaotype_core::DeliveryOutcome::NotSent(_)
                        )
                    {
                        inner.dispatched_capsule_until_ms = None;
                    }
                    if accepted && inner.state_machine.phase() == SessionPhase::Idle {
                        inner.start_window = None;
                        inner.start_clipboard_fp = None;
                        inner.draft_initial_candidate = None;
                        inner.draft_custom_hint = None;
                        inner.draft_is_quick_ask = false;
                        inner.last_draft_edit_undo = None;
                    }
                    apply_notice_actions(&mut inner, &actions, fin_now);
                    rt.build_ui_snapshot(&mut inner, fin_now, 0.0)
                };
                rt.emit_snapshot(fin_snap);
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
