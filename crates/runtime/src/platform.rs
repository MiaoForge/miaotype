//! Platform-neutral interfaces for session lock state and optional media pause control.
//!
//! Concrete desktop integrations (such as `systemd-logind` and MPRIS over D-Bus on Linux)
//! live in outer host crates so `miaotype-runtime` stays free of OS desktop dependencies.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use serde::{Deserialize, Serialize};

/// Discrete session lock state tracked by [`LockStateFlag`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum LockScreenState {
    /// Confirmed unlocked by the host session monitor (or default in offline tests).
    Unlocked = 0,
    /// Confirmed locked or suspending by the host session monitor.
    Locked = 1,
    /// Session monitor initial query failed, subscription failed, or disconnected;
    /// fail-closed until reconnect successfully re-verifies lock state.
    Unknown = 2,
    /// Host session lock monitor is not available on this environment at startup.
    Unavailable = 3,
}

impl LockScreenState {
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Unlocked,
            1 => Self::Locked,
            2 => Self::Unknown,
            _ => Self::Unavailable,
        }
    }

    /// Return `true` when recording and automatic delivery MUST be blocked (fail-closed).
    pub fn is_blocking(self) -> bool {
        matches!(self, Self::Locked | Self::Unknown)
    }
}

/// Thread-safe atomic handle for [`LockScreenState`].
#[derive(Clone, Debug)]
pub struct LockStateFlag {
    raw: Arc<AtomicU8>,
}

impl Default for LockStateFlag {
    fn default() -> Self {
        Self::new(LockScreenState::Unlocked)
    }
}

impl LockStateFlag {
    pub fn new(initial: LockScreenState) -> Self {
        Self {
            raw: Arc::new(AtomicU8::new(initial as u8)),
        }
    }

    pub fn load(&self) -> LockScreenState {
        LockScreenState::from_u8(self.raw.load(Ordering::Acquire))
    }

    pub fn store(&self, state: LockScreenState) {
        self.raw.store(state as u8, Ordering::Release);
    }

    pub fn swap(&self, state: LockScreenState) -> LockScreenState {
        LockScreenState::from_u8(self.raw.swap(state as u8, Ordering::AcqRel))
    }

    pub fn is_blocking(&self) -> bool {
        self.load().is_blocking()
    }
}

/// Identity of a media player actually paused during a recording session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PausedPlayer {
    pub bus_name: String,
    pub owner: String,
}

/// Abstract controller for pausing active media players during dictation.
pub trait MprisController: Send + Sync {
    /// Pause players currently reporting active playback, returning the
    /// `(bus_name, owner)` records that were actually paused by this call.
    fn pause_playing(&self) -> Vec<PausedPlayer>;

    /// Resume only the players previously returned by [`Self::pause_playing`],
    /// skipping any whose identity changed or whose status is no longer paused.
    fn resume_paused(&self, players: &[PausedPlayer]);
}

/// Default no-op controller used in tests or when media pause integration is disabled.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopMprisController;

impl MprisController for NoopMprisController {
    fn pause_playing(&self) -> Vec<PausedPlayer> {
        Vec::new()
    }

    fn resume_paused(&self, _players: &[PausedPlayer]) {}
}

/// Privacy-safe observation from an opt-in focused-text observer (e.g. Linux AT-SPI2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusedTextObservation {
    /// Focused non-sensitive editable text widget returned bounded text.
    EditableText(String),
    /// Focused widget is a password field or terminal — MUST abort post-paste watch immediately.
    SensitiveSkipped,
    /// Accessibility bus unavailable or focused widget does not expose editable text.
    Unavailable,
}

/// Platform-neutral observer for opt-in post-paste in-place edit learning.
pub trait FocusedTextObserver: Send + Sync {
    fn read_focused_editable_text(&self) -> FocusedTextObservation;
}

/// Default no-op observer used when AT-SPI2 is unavailable or in offline tests.
pub struct NoopFocusedTextObserver;

impl FocusedTextObserver for NoopFocusedTextObserver {
    fn read_focused_editable_text(&self) -> FocusedTextObservation {
        FocusedTextObservation::Unavailable
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_screen_state_blocking_rules() {
        assert!(!LockScreenState::Unlocked.is_blocking());
        assert!(LockScreenState::Locked.is_blocking());
        assert!(LockScreenState::Unknown.is_blocking());
        assert!(!LockScreenState::Unavailable.is_blocking());

        let flag = LockStateFlag::default();
        assert_eq!(flag.load(), LockScreenState::Unlocked);
        assert_eq!(
            flag.swap(LockScreenState::Unknown),
            LockScreenState::Unlocked
        );
        assert!(flag.is_blocking());
        flag.store(LockScreenState::Unavailable);
        assert!(!flag.is_blocking());
    }
}
