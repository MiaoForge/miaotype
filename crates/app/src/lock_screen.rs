//! Systemd-logind session lock and sleep watcher via pure-Rust D-Bus (`zbus`).
//!
//! Connects and subscribes strictly inside a background thread, creates the message
//! receiver and registers match rules BEFORE querying the initial `LockedHint` (avoiding
//! missed lock signals in the startup window), and fails closed on wake query errors.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// Spawn a background thread listening for `logind` session lock/unlock, `LockedHint`,
/// and `PrepareForSleep` events without blocking the main thread.
pub fn spawn_lock_screen_watcher(
    locked: Arc<AtomicBool>,
    on_lock: impl Fn() + Send + 'static,
    stop_flag: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("miaotype-lock-watcher".to_owned())
        .spawn(move || {
            while !stop_flag.load(Ordering::Acquire) {
                let connected = run_watch_session(&locked, &on_lock, &stop_flag);
                if stop_flag.load(Ordering::Acquire) {
                    break;
                }
                if !connected {
                    // System D-Bus / logind unavailable on this host; exit cleanly.
                    break;
                }
                thread::sleep(RECONNECT_BACKOFF);
            }
        })
        .ok()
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

fn run_watch_session(locked: &AtomicBool, on_lock: &impl Fn(), stop_flag: &AtomicBool) -> bool {
    let Ok(conn) = Connection::system() else {
        return false;
    };
    let Some(session_path) = resolve_session_path(&conn) else {
        return false;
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
        return false;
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
        return false;
    }

    if query_locked_hint(&conn, &session_path) == Some(true) {
        let prev = locked.swap(true, Ordering::AcqRel);
        if !prev {
            on_lock();
        }
    }

    for msg in iter {
        if stop_flag.load(Ordering::Acquire) {
            break;
        }
        let Ok(msg) = msg else {
            // Connection error/disconnect -> return true so outer loop reconnects and re-subscribes.
            return true;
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
                    locked.store(true, Ordering::Release);
                    on_lock();
                }
                (Some(LOGIN1_SESSION_IFACE), Some("Unlock")) => {
                    locked.store(false, Ordering::Release);
                }
                (Some(DBUS_PROPS_IFACE), Some("PropertiesChanged")) => {
                    if let Ok((changed_iface, props, _invalidated)) =
                        msg.body()
                            .deserialize::<(String, HashMap<String, OwnedValue>, Vec<String>)>()
                        && changed_iface == LOGIN1_SESSION_IFACE
                        && let Some(val) = props.get("LockedHint")
                        && let Ok(is_locked) = val.downcast_ref::<bool>()
                    {
                        let prev = locked.swap(is_locked, Ordering::AcqRel);
                        if is_locked && !prev {
                            on_lock();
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
                locked.store(true, Ordering::Release);
                on_lock();
            } else {
                // Fail-closed on wake: if querying LockedHint fails, keep locked=true.
                match query_locked_hint(&conn, &session_path) {
                    Some(still_locked) => locked.store(still_locked, Ordering::Release),
                    None => locked.store(true, Ordering::Release),
                }
            }
        }
    }
    true
}
