//! Systemd-logind session lock and sleep watcher via pure-Rust D-Bus (`zbus`).
//!
//! Connects and subscribes strictly inside a background thread, creates the message
//! receiver and registers match rules BEFORE querying the initial `LockedHint` (avoiding
//! missed lock signals in the startup window), transitions to fail-closed `Unknown` on
//! initial query failure, watcher errors, or disconnects, and reconnects with backoff.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MessageType;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::{MatchRule, names::InterfaceName, names::MemberName};

const LOGIN1_BUS: &str = "org.freedesktop.login1";
const LOGIN1_MANAGER_PATH: &str = "/org/freedesktop/login1";
const LOGIN1_MANAGER_IFACE: &str = "org.freedesktop.login1.Manager";
const LOGIN1_SESSION_IFACE: &str = "org.freedesktop.login1.Session";
const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const RECONNECT_BACKOFF: Duration = Duration::from_secs(3);

/// Discrete session lock state tracked by [`LockStateFlag`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LockScreenState {
    /// Confirmed unlocked by `logind` (or default in offline tests without a watcher).
    Unlocked = 0,
    /// Confirmed locked or suspending by `logind`.
    Locked = 1,
    /// `logind` initial query failed, match registration failed, or D-Bus disconnected;
    /// fail-closed until reconnect successfully re-verifies `LockedHint`.
    Unknown = 2,
    /// System D-Bus / `org.freedesktop.login1` is not available on this host at startup.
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

/// Outcome of a single `logind` watch attempt (also used by unit tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchSessionOutcome {
    /// System D-Bus / `logind` does not exist on this host at initial startup.
    NotAvailableAtStartup,
    /// Initial `LockedHint` query, subscription, or active stream failed/disconnected;
    /// caller should enter fail-closed `Unknown` and retry with backoff.
    UnknownRetry,
    /// Clean shutdown requested via `stop_flag`.
    Stopped,
}

fn apply_transition(
    state_flag: &LockStateFlag,
    next: LockScreenState,
    on_lock_or_unknown: &impl Fn(),
) {
    let prev = state_flag.swap(next);
    if next.is_blocking() && !prev.is_blocking() {
        on_lock_or_unknown();
    }
}

/// Spawn a background thread listening for `logind` session lock/unlock, `LockedHint`,
/// and `PrepareForSleep` events without blocking the main thread.
pub fn spawn_lock_screen_watcher(
    state_flag: LockStateFlag,
    on_lock: impl Fn() + Send + 'static,
    stop_flag: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    state_flag.store(LockScreenState::Unknown);
    let worker_flag = state_flag.clone();
    thread::Builder::new()
        .name("miaotype-lock-watcher".to_owned())
        .spawn(move || {
            let state_flag = worker_flag;
            let mut ever_connected = false;
            while !stop_flag.load(Ordering::Acquire) {
                let outcome =
                    run_watch_session(&state_flag, &on_lock, &stop_flag, &mut ever_connected);
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                match outcome {
                    WatchSessionOutcome::Stopped => break,
                    WatchSessionOutcome::NotAvailableAtStartup => {
                        state_flag.store(LockScreenState::Unavailable);
                        sleep_interruptible(RECONNECT_BACKOFF, &stop_flag);
                    }
                    WatchSessionOutcome::UnknownRetry => {
                        apply_transition(&state_flag, LockScreenState::Unknown, &on_lock);
                        sleep_interruptible(RECONNECT_BACKOFF, &stop_flag);
                    }
                }
            }
        })
        .inspect_err(|_| state_flag.store(LockScreenState::Unavailable))
        .ok()
}

fn sleep_interruptible(duration: Duration, stop_flag: &AtomicBool) {
    let step = Duration::from_millis(100);
    let mut remaining = duration;
    while !remaining.is_zero() && !stop_flag.load(Ordering::Acquire) {
        let nap = remaining.min(step);
        thread::sleep(nap);
        remaining = remaining.saturating_sub(nap);
    }
}

fn resolve_session_path(conn: &Connection) -> Option<OwnedObjectPath> {
    let pid = std::process::id();
    if let Ok(reply) = conn.call_method(
        Some(LOGIN1_BUS),
        LOGIN1_MANAGER_PATH,
        Some(LOGIN1_MANAGER_IFACE),
        "GetSessionByPID",
        &(pid,),
    ) && let Ok(path) = reply.body().deserialize::<OwnedObjectPath>()
    {
        return Some(path);
    }
    let reply = conn
        .call_method(
            Some(LOGIN1_BUS),
            LOGIN1_MANAGER_PATH,
            Some(LOGIN1_MANAGER_IFACE),
            "GetSession",
            &("auto",),
        )
        .ok()?;
    reply.body().deserialize::<OwnedObjectPath>().ok()
}

fn query_locked_hint(conn: &Connection, session_path: &OwnedObjectPath) -> Option<bool> {
    let reply = conn
        .call_method(
            Some(LOGIN1_BUS),
            session_path.as_str(),
            Some(DBUS_PROPS_IFACE),
            "Get",
            &(LOGIN1_SESSION_IFACE, "LockedHint"),
        )
        .ok()?;
    let value: OwnedValue = reply.body().deserialize().ok()?;
    value.downcast_ref::<bool>().ok()
}

fn run_watch_session(
    state_flag: &LockStateFlag,
    on_lock: &impl Fn(),
    stop_flag: &AtomicBool,
    ever_connected: &mut bool,
) -> WatchSessionOutcome {
    let Ok(conn) = Connection::system() else {
        return if *ever_connected {
            WatchSessionOutcome::UnknownRetry
        } else {
            WatchSessionOutcome::NotAvailableAtStartup
        };
    };
    let Some(session_path) = resolve_session_path(&conn) else {
        return if *ever_connected {
            WatchSessionOutcome::UnknownRetry
        } else {
            WatchSessionOutcome::NotAvailableAtStartup
        };
    };

    let session_rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(LOGIN1_BUS)
        .and_then(|b| b.path(session_path.as_str()))
        .ok()
        .map(|b| b.build());
    let sleep_rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(LOGIN1_BUS)
        .and_then(|b| b.path(LOGIN1_MANAGER_PATH))
        .and_then(|b| {
            b.interface(InterfaceName::from_static_str_unchecked(
                LOGIN1_MANAGER_IFACE,
            ))
        })
        .and_then(|b| b.member(MemberName::from_static_str_unchecked("PrepareForSleep")))
        .ok()
        .map(|b| b.build());

    let (Some(session_rule), Some(sleep_rule)) = (session_rule, sleep_rule) else {
        return WatchSessionOutcome::UnknownRetry;
    };

    // Create the message receiver and install match rules BEFORE querying initial LockedHint
    // so no Lock signal emitted in the startup gap can be missed.
    let iter = MessageIterator::from(&conn);
    if conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "AddMatch",
            &(session_rule.to_string(),),
        )
        .is_err()
        || conn
            .call_method(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                Some("org.freedesktop.DBus"),
                "AddMatch",
                &(sleep_rule.to_string(),),
            )
            .is_err()
    {
        *ever_connected = true;
        return WatchSessionOutcome::UnknownRetry;
    }

    *ever_connected = true;

    // Fail-closed if initial LockedHint query fails: enter Unknown and retry.
    match query_locked_hint(&conn, &session_path) {
        Some(true) => apply_transition(state_flag, LockScreenState::Locked, on_lock),
        Some(false) => state_flag.store(LockScreenState::Unlocked),
        None => return WatchSessionOutcome::UnknownRetry,
    }

    for msg in iter {
        if stop_flag.load(Ordering::Acquire) {
            return WatchSessionOutcome::Stopped;
        }
        let Ok(msg) = msg else {
            return WatchSessionOutcome::UnknownRetry;
        };
        let header = msg.header();
        if header.message_type() != MessageType::Signal {
            continue;
        }
        let iface = header.interface().map(|i| i.as_str());
        let member = header.member().map(|m| m.as_str());
        let path = header.path().map(|p| p.as_str());

        if path == Some(session_path.as_str()) {
            match (iface, member) {
                (Some(LOGIN1_SESSION_IFACE), Some("Lock")) => {
                    apply_transition(state_flag, LockScreenState::Locked, on_lock);
                }
                (Some(LOGIN1_SESSION_IFACE), Some("Unlock")) => {
                    state_flag.store(LockScreenState::Unlocked);
                }
                (Some(DBUS_PROPS_IFACE), Some("PropertiesChanged")) => {
                    if let Ok((changed_iface, props, _invalidated)) =
                        msg.body()
                            .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                        && changed_iface == LOGIN1_SESSION_IFACE
                        && let Some(val) = props.get("LockedHint")
                        && let Ok(is_locked) = val.downcast_ref::<bool>()
                    {
                        if is_locked {
                            apply_transition(state_flag, LockScreenState::Locked, on_lock);
                        } else {
                            state_flag.store(LockScreenState::Unlocked);
                        }
                    }
                }
                _ => {}
            }
        } else if path == Some(LOGIN1_MANAGER_PATH)
            && iface == Some(LOGIN1_MANAGER_IFACE)
            && member == Some("PrepareForSleep")
            && let Ok(going_to_sleep) = msg.body().deserialize::<bool>()
        {
            if going_to_sleep {
                apply_transition(state_flag, LockScreenState::Locked, on_lock);
            } else {
                // Fail-closed on wake: if querying LockedHint fails, transition to Unknown.
                match query_locked_hint(&conn, &session_path) {
                    Some(true) => apply_transition(state_flag, LockScreenState::Locked, on_lock),
                    Some(false) => state_flag.store(LockScreenState::Unlocked),
                    None => apply_transition(state_flag, LockScreenState::Unknown, on_lock),
                }
            }
        }
    }

    if stop_flag.load(Ordering::Acquire) {
        WatchSessionOutcome::Stopped
    } else {
        WatchSessionOutcome::UnknownRetry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn lock_state_flag_blocks_on_locked_and_unknown_only() {
        let flag = LockStateFlag::default();
        assert_eq!(flag.load(), LockScreenState::Unlocked);
        assert!(!flag.is_blocking());

        let lock_calls = AtomicUsize::new(0);
        let cb = || {
            lock_calls.fetch_add(1, Ordering::SeqCst);
        };

        // Transition Unlocked -> Unknown triggers fail-closed cleanup once.
        apply_transition(&flag, LockScreenState::Unknown, &cb);
        assert_eq!(flag.load(), LockScreenState::Unknown);
        assert!(flag.is_blocking());
        assert_eq!(lock_calls.load(Ordering::SeqCst), 1);

        // Staying blocked (Unknown -> Locked) does not double-fire on_lock.
        apply_transition(&flag, LockScreenState::Locked, &cb);
        assert_eq!(flag.load(), LockScreenState::Locked);
        assert!(flag.is_blocking());
        assert_eq!(lock_calls.load(Ordering::SeqCst), 1);

        // Reconnect succeeds as Unlocked -> unblocks.
        flag.store(LockScreenState::Unlocked);
        assert!(!flag.is_blocking());

        // Subsequent Lock fires on_lock again.
        apply_transition(&flag, LockScreenState::Locked, &cb);
        assert_eq!(lock_calls.load(Ordering::SeqCst), 2);

        // Unavailable at startup degrades cleanly without permanently blocking non-systemd hosts.
        flag.store(LockScreenState::Unavailable);
        assert!(!flag.is_blocking());
    }
}
