//! Optional XDG `GlobalShortcuts` Portal integration via pure-Rust D-Bus (`zbus`).
//!
//! Strictly toggle-mode only (never relies on unreliable `Deactivated` release events),
//! connects/probes strictly off the main thread, creates its message iterator before
//! registering match rules/calling Portal methods, and bounds response waits with a timeout.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type as MessageType;
use zbus::names::{InterfaceName, MemberName};
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Str, Value};

const PORTAL_BUS: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_SHORTCUTS_IFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
const PORTAL_REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";

const SHORTCUT_TOGGLE_ID: &str = "miaotype_toggle";
const SHORTCUT_COMMAND_ID: &str = "miaotype_command";
const PORTAL_RESPONSE_TIMEOUT: Duration = Duration::from_secs(15);

/// Read-only probe returning the Portal `GlobalShortcuts` interface version if available.
///
/// Never calls `CreateSession` or `BindShortcuts` and never triggers a user dialog.
pub fn query_global_shortcuts_portal_version() -> Option<u32> {
    let conn = zbus::blocking::connection::Builder::session()
        .ok()?
        .method_timeout(Duration::from_secs(2))
        .build()
        .ok()?;
    query_portal_version_on(&conn)
}

fn query_portal_version_on(conn: &Connection) -> Option<u32> {
    let reply = conn
        .call_method(
            Some(PORTAL_BUS),
            PORTAL_PATH,
            Some(DBUS_PROPS_IFACE),
            "Get",
            &(PORTAL_SHORTCUTS_IFACE, "version"),
        )
        .ok()?;
    let val: OwnedValue = reply.body().deserialize().ok()?;
    val.downcast_ref::<u32>().ok()
}

/// Return `true` when the desktop exposes `org.freedesktop.portal.GlobalShortcuts` v1+.
pub fn is_global_shortcuts_portal_available() -> bool {
    query_global_shortcuts_portal_version().is_some_and(|v| v >= 1)
}

/// Spawn a toggle-only XDG `GlobalShortcuts` listener off the main thread.
///
/// Never blocks the caller with synchronous D-Bus probes; returns `None` only if thread
/// creation fails.
pub fn spawn_global_shortcuts_watcher(
    stop_flag: Arc<AtomicBool>,
    on_toggle: impl Fn() + Send + 'static,
    on_command: impl Fn() + Send + 'static,
) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("miaotype-portal-shortcuts".to_owned())
        .spawn(move || {
            let _ = run_portal_loop(stop_flag, on_toggle, on_command);
        })
        .ok()
}

fn unique_token(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{prefix}_{}_{nanos}", std::process::id())
}

fn expected_request_path(conn: &Connection, token: &str) -> Option<OwnedObjectPath> {
    let unique = conn.unique_name()?;
    let sender_seg = unique.as_str().trim_start_matches(':').replace('.', "_");
    OwnedObjectPath::try_from(format!(
        "/org/freedesktop/portal/desktop/request/{sender_seg}/{token}"
    ))
    .ok()
}

fn subscribe_request_response(conn: &Connection, request_path: &OwnedObjectPath) -> Result<(), ()> {
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(PORTAL_BUS)
        .and_then(|b| b.path(request_path.as_str()))
        .and_then(|b| {
            b.interface(InterfaceName::from_static_str_unchecked(
                PORTAL_REQUEST_IFACE,
            ))
        })
        .and_then(|b| b.member(MemberName::from_static_str_unchecked("Response")))
        .ok()
        .map(|b| b.build())
        .ok_or(())?;
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "AddMatch",
        &(rule.to_string(),),
    )
    .map_err(|_| ())?;
    Ok(())
}

fn wait_for_request_response(
    conn: &Connection,
    request_path: &OwnedObjectPath,
    stop_flag: &Arc<AtomicBool>,
    timeout: Duration,
) -> Option<(u32, HashMap<String, OwnedValue>)> {
    let conn_wait = conn.clone();
    let req_path = request_path.clone();
    let stop_wait = Arc::clone(stop_flag);
    let (tx, rx) = mpsc::channel();

    let _ = thread::Builder::new()
        .name("miaotype-portal-wait".to_owned())
        .spawn(move || {
            let iter = MessageIterator::from(&conn_wait);
            for msg in iter {
                if stop_wait.load(Ordering::Acquire) {
                    return;
                }
                let Ok(msg) = msg else {
                    return;
                };
                let header = msg.header();
                if header.message_type() == MessageType::Signal
                    && header.path().map(|p| p.as_str()) == Some(req_path.as_str())
                    && header.interface().map(|i| i.as_str()) == Some(PORTAL_REQUEST_IFACE)
                    && header.member().map(|m| m.as_str()) == Some("Response")
                    && let Ok(res) = msg
                        .body()
                        .deserialize::<(u32, HashMap<String, OwnedValue>)>()
                {
                    let _ = tx.send(res);
                    return;
                }
            }
        });

    let deadline = Instant::now() + timeout;
    loop {
        if stop_flag.load(Ordering::Acquire) {
            return None;
        }
        let now = Instant::now();
        if now >= deadline {
            return None;
        }
        let slice = (deadline - now).min(Duration::from_millis(200));
        match rx.recv_timeout(slice) {
            Ok(res) => return Some(res),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
}

fn run_portal_loop(
    stop_flag: Arc<AtomicBool>,
    on_toggle: impl Fn(),
    on_command: impl Fn(),
) -> Result<(), ()> {
    let conn = zbus::blocking::connection::Builder::session()
        .map_err(|_| ())?
        .method_timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| ())?;

    if !query_portal_version_on(&conn).is_some_and(|v| v >= 1) {
        return Err(());
    }

    // Create the message receiver BEFORE subscribing/calling so fast signals cannot be missed.
    let iter = MessageIterator::from(&conn);

    // 1. CreateSession
    let create_token = unique_token("miaotype_create");
    let expected_create_path = expected_request_path(&conn, &create_token);
    if let Some(ref p) = expected_create_path {
        subscribe_request_response(&conn, p)?;
    }
    let session_token = unique_token("miaotype_session");
    let mut create_opts: HashMap<&str, Value<'_>> = HashMap::new();
    create_opts.insert("handle_token", Value::from(Str::from(create_token)));
    create_opts.insert(
        "session_handle_token",
        Value::from(Str::from(session_token)),
    );

    let create_reply = conn
        .call_method(
            Some(PORTAL_BUS),
            PORTAL_PATH,
            Some(PORTAL_SHORTCUTS_IFACE),
            "CreateSession",
            &(create_opts,),
        )
        .map_err(|_| ())?;
    let create_req_path: OwnedObjectPath = create_reply.body().deserialize().map_err(|_| ())?;
    if expected_create_path.as_ref() != Some(&create_req_path) {
        subscribe_request_response(&conn, &create_req_path)?;
    }
    let (create_code, create_res) =
        wait_for_request_response(&conn, &create_req_path, &stop_flag, PORTAL_RESPONSE_TIMEOUT)
            .ok_or(())?;
    if create_code != 0 {
        return Err(());
    }
    let session_handle_val = create_res.get("session_handle").ok_or(())?;
    let session_handle_str = session_handle_val
        .downcast_ref::<Str<'_>>()
        .map_err(|_| ())?
        .to_string();
    let session_path = OwnedObjectPath::try_from(session_handle_str).map_err(|_| ())?;

    // 2. Subscribe to Activated signals (toggle mode only — never rely on Deactivated).
    let activated_rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender(PORTAL_BUS)
        .and_then(|b| b.path(PORTAL_PATH))
        .and_then(|b| {
            b.interface(InterfaceName::from_static_str_unchecked(
                PORTAL_SHORTCUTS_IFACE,
            ))
        })
        .and_then(|b| b.member(MemberName::from_static_str_unchecked("Activated")))
        .ok()
        .map(|b| b.build())
        .ok_or(())?;
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "AddMatch",
        &(activated_rule.to_string(),),
    )
    .map_err(|_| ())?;

    // 3. BindShortcuts
    let bind_token = unique_token("miaotype_bind");
    let expected_bind_path = expected_request_path(&conn, &bind_token);
    if let Some(ref p) = expected_bind_path {
        subscribe_request_response(&conn, p)?;
    }
    let mut bind_opts: HashMap<&str, Value<'_>> = HashMap::new();
    bind_opts.insert("handle_token", Value::from(Str::from(bind_token)));

    let mut toggle_desc: HashMap<&str, Value<'_>> = HashMap::new();
    toggle_desc.insert("description", Value::from(Str::from("开始 / 停止听写")));
    let mut cmd_desc: HashMap<&str, Value<'_>> = HashMap::new();
    cmd_desc.insert("description", Value::from(Str::from("划词语音指令 / 快问")));

    let shortcuts = vec![
        (SHORTCUT_TOGGLE_ID, toggle_desc),
        (SHORTCUT_COMMAND_ID, cmd_desc),
    ];

    let bind_reply = conn
        .call_method(
            Some(PORTAL_BUS),
            PORTAL_PATH,
            Some(PORTAL_SHORTCUTS_IFACE),
            "BindShortcuts",
            &(&session_path, shortcuts, "", bind_opts),
        )
        .map_err(|_| ())?;
    let bind_req_path: OwnedObjectPath = bind_reply.body().deserialize().map_err(|_| ())?;
    if expected_bind_path.as_ref() != Some(&bind_req_path) {
        subscribe_request_response(&conn, &bind_req_path)?;
    }
    let (bind_code, _) =
        wait_for_request_response(&conn, &bind_req_path, &stop_flag, PORTAL_RESPONSE_TIMEOUT)
            .ok_or(())?;
    if bind_code != 0 {
        return Err(());
    }

    // 4. Listen for Activated events on the pre-created iterator until shutdown.
    for msg in iter {
        if stop_flag.load(Ordering::Acquire) {
            break;
        }
        let Ok(msg) = msg else {
            break;
        };
        let header = msg.header();
        if header.message_type() == MessageType::Signal
            && header.interface().map(|i| i.as_str()) == Some(PORTAL_SHORTCUTS_IFACE)
            && header.member().map(|m| m.as_str()) == Some("Activated")
            && let Ok((ev_session, shortcut_id, _timestamp, _options)) =
                msg.body()
                    .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
            && ev_session == session_path
        {
            match shortcut_id.as_str() {
                SHORTCUT_TOGGLE_ID => on_toggle(),
                SHORTCUT_COMMAND_ID => on_command(),
                _ => {}
            }
        }
    }

    Ok(())
}
