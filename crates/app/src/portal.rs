//! Optional XDG `GlobalShortcuts` Portal integration via pure-Rust D-Bus (`zbus`).
//!
//! Strictly toggle-mode only (never relies on unreliable `Deactivated` release events),
//! connects/probes strictly off the main thread, creates its message iterator before
//! registering match rules/calling Portal methods, and bounds response waits with a timeout.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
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

/// Live runtime status of the optional XDG `GlobalShortcuts` Portal adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortalShortcutsStatus {
    Disabled,
    Connecting,
    Unavailable,
    Bound,
    Failed(String),
}

impl PortalShortcutsStatus {
    pub fn short_label(&self) -> String {
        match self {
            Self::Disabled => "未启用（使用 WM 外部快捷键）".to_owned(),
            Self::Connecting => "正在连接桌面 Portal…".to_owned(),
            Self::Unavailable => "当前桌面不支持 GlobalShortcuts Portal".to_owned(),
            Self::Bound => "已绑定（Portal 切换模式）".to_owned(),
            Self::Failed(reason) => format!("Portal 绑定未完成：{reason}"),
        }
    }
}

/// Thread-safe handle storing the live [`PortalShortcutsStatus`].
#[derive(Clone, Debug)]
pub struct PortalStatusHandle {
    inner: Arc<Mutex<PortalShortcutsStatus>>,
}

impl Default for PortalStatusHandle {
    fn default() -> Self {
        Self::new(PortalShortcutsStatus::Disabled)
    }
}

impl PortalStatusHandle {
    pub fn new(initial: PortalShortcutsStatus) -> Self {
        Self {
            inner: Arc::new(Mutex::new(initial)),
        }
    }

    pub fn get(&self) -> PortalShortcutsStatus {
        self.inner
            .lock()
            .map(|g| g.clone())
            .unwrap_or(PortalShortcutsStatus::Unavailable)
    }

    pub fn set(&self, next: PortalShortcutsStatus) {
        if let Ok(mut g) = self.inner.lock() {
            *g = next;
        }
    }
}

/// Spawn a toggle-only XDG `GlobalShortcuts` listener off the main thread.
///
/// Never blocks the caller with synchronous D-Bus probes; returns `None` only if thread
/// creation fails.
pub fn spawn_global_shortcuts_watcher(
    status: PortalStatusHandle,
    stop_flag: Arc<AtomicBool>,
    on_toggle: impl Fn() + Send + 'static,
    on_command: impl Fn() + Send + 'static,
) -> Option<JoinHandle<()>> {
    status.set(PortalShortcutsStatus::Connecting);
    thread::Builder::new()
        .name("miaotype-portal-shortcuts".to_owned())
        .spawn(move || {
            let res = run_portal_loop(&status, stop_flag, on_toggle, on_command);
            if let Err(err) = res {
                status.set(err);
            }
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
    status: &PortalStatusHandle,
    stop_flag: Arc<AtomicBool>,
    on_toggle: impl Fn(),
    on_command: impl Fn(),
) -> Result<(), PortalShortcutsStatus> {
    let conn = zbus::blocking::connection::Builder::session()
        .map_err(|_| PortalShortcutsStatus::Unavailable)?
        .method_timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| PortalShortcutsStatus::Unavailable)?;

    if !query_portal_version_on(&conn).is_some_and(|v| v >= 1) {
        return Err(PortalShortcutsStatus::Unavailable);
    }

    // Create the message receiver BEFORE subscribing/calling so fast signals cannot be missed.
    let iter = MessageIterator::from(&conn);

    // 1. CreateSession
    let create_token = unique_token("miaotype_create");
    let expected_create_path = expected_request_path(&conn, &create_token);
    if let Some(ref p) = expected_create_path {
        subscribe_request_response(&conn, p)
            .map_err(|_| PortalShortcutsStatus::Failed("订阅会话响应失败".to_owned()))?;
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
        .map_err(|_| PortalShortcutsStatus::Failed("CreateSession 调用失败".to_owned()))?;
    let create_req_path: OwnedObjectPath = create_reply
        .body()
        .deserialize()
        .map_err(|_| PortalShortcutsStatus::Failed("解析请求路径失败".to_owned()))?;
    if expected_create_path.as_ref() != Some(&create_req_path) {
        subscribe_request_response(&conn, &create_req_path)
            .map_err(|_| PortalShortcutsStatus::Failed("订阅会话响应失败".to_owned()))?;
    }
    let (create_code, create_res) =
        wait_for_request_response(&conn, &create_req_path, &stop_flag, PORTAL_RESPONSE_TIMEOUT)
            .ok_or_else(|| PortalShortcutsStatus::Failed("等待会话响应超时".to_owned()))?;
    if create_code != 0 {
        return Err(PortalShortcutsStatus::Failed("桌面拒绝创建会话".to_owned()));
    }
    let session_handle_val = create_res
        .get("session_handle")
        .ok_or_else(|| PortalShortcutsStatus::Failed("缺少 session_handle".to_owned()))?;
    let session_handle_str = session_handle_val
        .downcast_ref::<Str<'_>>()
        .map_err(|_| PortalShortcutsStatus::Failed("无效 session_handle".to_owned()))?
        .to_string();
    let session_path = OwnedObjectPath::try_from(session_handle_str)
        .map_err(|_| PortalShortcutsStatus::Failed("无效会话对象路径".to_owned()))?;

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
        .ok_or_else(|| PortalShortcutsStatus::Failed("构造信号规则失败".to_owned()))?;
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "AddMatch",
        &(activated_rule.to_string(),),
    )
    .map_err(|_| PortalShortcutsStatus::Failed("订阅 Activated 信号失败".to_owned()))?;

    // 3. BindShortcuts
    let bind_token = unique_token("miaotype_bind");
    let expected_bind_path = expected_request_path(&conn, &bind_token);
    if let Some(ref p) = expected_bind_path {
        subscribe_request_response(&conn, p)
            .map_err(|_| PortalShortcutsStatus::Failed("订阅绑定响应失败".to_owned()))?;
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
        .map_err(|_| PortalShortcutsStatus::Failed("BindShortcuts 调用失败".to_owned()))?;
    let bind_req_path: OwnedObjectPath = bind_reply
        .body()
        .deserialize()
        .map_err(|_| PortalShortcutsStatus::Failed("解析绑定路径失败".to_owned()))?;
    if expected_bind_path.as_ref() != Some(&bind_req_path) {
        subscribe_request_response(&conn, &bind_req_path)
            .map_err(|_| PortalShortcutsStatus::Failed("订阅绑定响应失败".to_owned()))?;
    }
    let (bind_code, _) =
        wait_for_request_response(&conn, &bind_req_path, &stop_flag, PORTAL_RESPONSE_TIMEOUT)
            .ok_or_else(|| PortalShortcutsStatus::Failed("绑定等待超时或已取消".to_owned()))?;
    if bind_code != 0 {
        return Err(PortalShortcutsStatus::Failed(
            "用户取消或桌面拒绝绑定".to_owned(),
        ));
    }

    status.set(PortalShortcutsStatus::Bound);

    // 4. Listen for Activated events on the pre-created iterator until shutdown.
    for msg in iter {
        if stop_flag.load(Ordering::Acquire) {
            break;
        }
        let Ok(msg) = msg else {
            return Err(PortalShortcutsStatus::Failed("D-Bus 连接断开".to_owned()));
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
