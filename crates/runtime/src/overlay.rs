//! Private, transient view protocol. Never expose frames through CLI status or logs.
use crate::{UiCommand, UiSnapshot};
use serde::{Deserialize, Serialize};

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
                    capabilities: c,
                    suggested_alias,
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
