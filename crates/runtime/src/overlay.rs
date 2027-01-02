//! Private, transient view protocol. Never expose frames through CLI status or logs.
use crate::{UiCommand, UiSnapshot};
use serde::{Deserialize, Serialize};

#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Clone, Serialize, Deserialize)]
pub struct OverlayFrame {
    pub seq: u64,
    pub snapshot: UiSnapshot,
}

#[derive(Serialize, Deserialize)]
pub struct OverlayAction {
    pub seq: u64,
    pub command: UiCommand,
}

/// Sequence floors for gestures and typing. TTL ticks do not invalidate a
/// gesture, and consecutive keystrokes can be in flight across text echoes.
#[derive(Default)]
pub struct Revision {
    view: u64,
    content: u64,
}

impl Revision {
    pub fn observe(&mut self, previous: Option<&OverlayFrame>, next: &OverlayFrame) {
        use UiSnapshot::ExpandedDraftBar as Draft;
        if let (
            Some(Draft {
                showing_original: a,
                original_text: x,
                text: old,
                ..
            }),
            Draft {
                showing_original: b,
                original_text: y,
                text: new,
                ..
            },
        ) = (previous.map(|f| &f.snapshot), &next.snapshot)
            && a == b
            && x == y
        {
            if old != new {
                self.content = next.seq;
            }
            return;
        }
        self.view = next.seq;
        self.content = next.seq;
    }

    pub fn permits(&self, latest: &OverlayFrame, action: &OverlayAction) -> bool {
        let floor = match action.command {
            UiCommand::UpdateText(_) | UiCommand::SetEditing(_) => self.view,
            _ => self.content,
        };
        action.seq >= floor && action.seq <= latest.seq && latest.allows(&action.command)
    }
}

impl OverlayFrame {
    pub fn surface(&self) -> Option<&'static str> {
        match self.snapshot {
            UiSnapshot::Hidden => None,
            UiSnapshot::ExpandedDraftBar { .. } => Some("draft"),
            _ => Some("capsule"),
        }
    }

    pub fn allows(&self, command: &UiCommand) -> bool {
        use UiCommand::*;
        use UiSnapshot::*;
        match (&self.snapshot, command) {
            (CapsuleRecording { .. }, StopRecording | Cancel)
            | (CapsuleProcessing, Cancel)
            | (CapsuleDispatched { .. }, Show)
            | (CapsulePending { .. }, Show | Discard)
            | (CapsuleLearnSuggestion { .. }, DismissLearnSuggestion) => true,
            (CapsuleLearnSuggestion { from, to }, LearnAlias { from: f, to: t }) => {
                from == f && to == t
            }
            (
                ExpandedDraftBar {
                    draft_revision,
                    capabilities: c,
                    suggested_alias,
                    disambiguations,
                    ..
                },
                action,
            ) => match action {
                SetEditing(_) | UpdateText(_) | Discard | CollapseForPaste | ToggleView => true,
                CopyFull | CopySelection => c.can_copy,
                RequestDelayedPaste => c.can_paste,
                ToggleDraftVoiceEdit => c.can_voice_edit,
                UndoDraftVoiceEdit => c.can_undo_voice_edit,
                LearnAlias { from, to } => suggested_alias
                    .as_ref()
                    .is_some_and(|(f, t)| f == from && t == to),
                ApplyDisambiguation {
                    draft_revision: req_rev,
                    byte_start,
                    byte_end,
                    original,
                    replacement,
                } => {
                    *req_rev == *draft_revision
                        && disambiguations.iter().any(|opt| {
                            opt.byte_start == *byte_start
                                && opt.byte_end == *byte_end
                                && opt.original == *original
                                && opt.candidates.iter().any(|cand| cand == replacement)
                        })
                }
                RepolishDraft {
                    draft_revision: req_rev,
                    ..
                }
                | CancelRepolish {
                    draft_revision: req_rev,
                }
                | UndoRepolish {
                    draft_revision: req_rev,
                } => *req_rev == *draft_revision,
                _ => false,
            },
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hidden_and_pending_can_never_edit_or_send() {
        for snapshot in [
            UiSnapshot::Hidden,
            UiSnapshot::CapsulePending {
                remaining_ttl_secs: 60,
                risk_flagged: false,
            },
        ] {
            let frame = OverlayFrame { seq: 1, snapshot };
            assert!(!frame.allows(&UiCommand::RequestDelayedPaste));
            assert!(!frame.allows(&UiCommand::CopyFull));
            assert!(!frame.allows(&UiCommand::UpdateText("new".into())));
        }
    }
}

#[cfg(test)]
mod revision_tests {
    use super::*;
    use crate::DraftCapabilities;

    #[test]
    fn ticks_keep_gestures_but_edits_and_view_changes_invalidate_them() {
        let draft = |seq, text: &str, showing_original| OverlayFrame {
            seq,
            snapshot: UiSnapshot::ExpandedDraftBar {
                draft_revision: 1,
                text: text.into(),
                original_text: "original".into(),
                showing_original,
                risk_summaries: vec![],
                pending_hint: None,
                polish_status: None,
                suggested_alias: None,
                disambiguations: vec![],
                repolish_busy: false,
                can_undo_repolish: false,
                repolish_remote_warning: false,
                remaining_ttl_secs: 60 - seq,
                editing: true,
                delivery_attempts: 0,
                capabilities: DraftCapabilities {
                    can_copy: true,
                    can_paste: true,
                    paste_blocked_reason: None,
                    can_voice_edit: false,
                    voice_edit_blocked_reason: None,
                    can_undo_voice_edit: false,
                },
            },
        };
        let mut rev = Revision::default();
        let a = draft(1, "a", false);
        let tick = draft(2, "a", false);
        let b = draft(3, "b", false);
        let original = draft(4, "original", true);
        let paste = OverlayAction {
            seq: 1,
            command: UiCommand::RequestDelayedPaste,
        };
        let key = OverlayAction {
            seq: 1,
            command: UiCommand::UpdateText("ab".into()),
        };
        rev.observe(None, &a);
        rev.observe(Some(&a), &tick);
        assert!(rev.permits(&tick, &paste));
        rev.observe(Some(&tick), &b);
        assert!(!rev.permits(&b, &paste));
        assert!(rev.permits(&b, &key));
        rev.observe(Some(&b), &original);
        assert!(!rev.permits(&original, &key));
    }
}
