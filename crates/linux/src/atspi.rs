//! Opt-in read-only Linux AT-SPI2 focused editable text observer for post-paste
//! in-place edit learning (Typeless-like workflow without requiring `Ctrl+C`).
//!
//! Safety boundaries:
//! - Strictly opt-in (called only when `features.atspi_inplace_learn_enabled = true`).
//! - Immediately returns [`FocusedTextObservation::SensitiveSkipped`] for
//!   `ROLE_PASSWORD_TEXT` (40) or `ROLE_TERMINAL` (60).
//! - Caps text reads at `MAX_ATSPI_READ_CHARS` to avoid stalling on large documents.
//! - Never persists raw widget text; callers only run transient in-memory diffing.

use miaotype_runtime::{FocusedTextObservation, FocusedTextObserver};
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

const ATSPI_ROLE_PASSWORD_TEXT: u32 = 40;
const ATSPI_ROLE_TERMINAL: u32 = 60;
const ATSPI_STATE_ACTIVE: u32 = 1;
const ATSPI_STATE_EDITABLE: u32 = 8;
const ATSPI_STATE_FOCUSED: u32 = 12;
const MAX_ATSPI_READ_CHARS: i32 = 4_096;
const MAX_WALK_NODES: usize = 1_024;

/// Read-only probe result for AT-SPI2 availability on the current Linux desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtspiProbe {
    pub available: bool,
    pub detail: String,
}

/// Probe whether the Linux AT-SPI2 accessibility bus is reachable (never reads any widget text).
pub fn probe_atspi_bus() -> AtspiProbe {
    match resolve_atspi_bus_address() {
        Ok(addr) => match zbus::blocking::connection::Builder::address(addr.as_str())
            .and_then(|b| b.method_timeout(std::time::Duration::from_millis(500)).build())
        {
            Ok(_) => AtspiProbe {
                available: true,
                detail: "AT-SPI2 无障碍总线可用（GTK / Qt / Firefox 原生支持；Chrome / Electron 需开启无障碍树）".to_owned(),
            },
            Err(_) => AtspiProbe {
                available: false,
                detail: "AT-SPI2 地址存在但无法连接".to_owned(),
            },
        },
        Err(reason) => AtspiProbe {
            available: false,
            detail: reason,
        },
    }
}

fn resolve_atspi_bus_address() -> Result<String, String> {
    if let Ok(env_addr) = std::env::var("AT_SPI_BUS_ADDRESS")
        && !env_addr.trim().is_empty()
    {
        return Ok(env_addr);
    }
    let session =
        Connection::session().map_err(|_| "无法连接会话 D-Bus，AT-SPI2 不可用".to_owned())?;
    let reply = session
        .call_method(
            Some("org.a11y.Bus"),
            "/org/a11y/bus",
            Some("org.a11y.Bus"),
            "GetAddress",
            &(),
        )
        .map_err(|_| "未检测到 org.a11y.Bus（AT-SPI2 未启动）".to_owned())?;
    let addr: String = reply
        .body()
        .deserialize()
        .map_err(|_| "解析 AT-SPI2 总线地址失败".to_owned())?;
    if addr.trim().is_empty() {
        Err("AT-SPI2 返回了空地址".to_owned())
    } else {
        Ok(addr)
    }
}

/// Live Linux AT-SPI2 focused editable text observer.
pub struct AtspiFocusedTextObserver;

impl FocusedTextObserver for AtspiFocusedTextObserver {
    fn read_focused_editable_text(&self) -> FocusedTextObservation {
        let Ok(addr) = resolve_atspi_bus_address() else {
            return FocusedTextObservation::Unavailable;
        };
        let Ok(conn) = zbus::blocking::connection::Builder::address(addr.as_str()).and_then(|b| {
            b.method_timeout(std::time::Duration::from_millis(500))
                .build()
        }) else {
            return FocusedTextObservation::Unavailable;
        };
        read_focused_editable_from_connection(&conn)
    }
}

fn has_state(states: &[u32], state_bit: u32) -> bool {
    let idx = (state_bit / 32) as usize;
    let bit = state_bit % 32;
    states
        .get(idx)
        .is_some_and(|word| (word & (1u32 << bit)) != 0)
}

fn get_role(conn: &Connection, bus: &str, path: &str) -> Option<u32> {
    let msg = conn
        .call_method(
            Some(bus),
            path,
            Some("org.a11y.atspi.Accessible"),
            "GetRole",
            &(),
        )
        .ok()?;
    msg.body().deserialize::<u32>().ok()
}

fn get_states(conn: &Connection, bus: &str, path: &str) -> Option<Vec<u32>> {
    let msg = conn
        .call_method(
            Some(bus),
            path,
            Some("org.a11y.atspi.Accessible"),
            "GetState",
            &(),
        )
        .ok()?;
    msg.body().deserialize::<Vec<u32>>().ok()
}

fn get_children(conn: &Connection, bus: &str, path: &str) -> Vec<(String, String)> {
    let Ok(msg) = conn.call_method(
        Some(bus),
        path,
        Some("org.a11y.atspi.Accessible"),
        "GetChildren",
        &(),
    ) else {
        return Vec::new();
    };
    let Ok(items) = msg.body().deserialize::<Vec<(String, OwnedObjectPath)>>() else {
        return Vec::new();
    };
    items.into_iter().map(|(b, p)| (b, p.to_string())).collect()
}

fn get_bounded_text(conn: &Connection, bus: &str, path: &str) -> Option<String> {
    let count_msg = conn
        .call_method(
            Some(bus),
            path,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.a11y.atspi.Text", "CharacterCount"),
        )
        .ok()?;
    let count_val: OwnedValue = count_msg.body().deserialize().ok()?;
    let char_count = i32::try_from(count_val).ok()?;
    if char_count <= 0 {
        return None;
    }
    let end = char_count.min(MAX_ATSPI_READ_CHARS);
    let text_msg = conn
        .call_method(
            Some(bus),
            path,
            Some("org.a11y.atspi.Text"),
            "GetText",
            &(0i32, end),
        )
        .ok()?;
    text_msg.body().deserialize::<String>().ok()
}

fn read_focused_editable_from_connection(conn: &Connection) -> FocusedTextObservation {
    let apps = get_children(
        conn,
        "org.a11y.atspi.Registry",
        "/org/a11y/atspi/accessible/root",
    );
    // Prioritize top-level windows that actually have `STATE_ACTIVE` so background
    // applications never consume the traversal budget.
    let mut active_windows: Vec<(String, String)> = Vec::new();
    let mut fallback_roots: Vec<(String, String)> = Vec::new();
    for (app_bus, app_path) in apps {
        let windows = get_children(conn, &app_bus, &app_path);
        let mut found_active = false;
        for (w_bus, w_path) in windows {
            if let Some(states) = get_states(conn, &w_bus, &w_path)
                && has_state(&states, ATSPI_STATE_ACTIVE)
            {
                active_windows.push((w_bus, w_path));
                found_active = true;
            }
        }
        if !found_active {
            fallback_roots.push((app_bus, app_path));
        }
    }

    let mut stack: Vec<(String, String)> = if !active_windows.is_empty() {
        active_windows
    } else {
        fallback_roots
    };
    let mut visited = 0usize;

    while let Some((bus, path)) = stack.pop() {
        visited += 1;
        if visited > MAX_WALK_NODES {
            break;
        }
        if let Some(states) = get_states(conn, &bus, &path)
            && has_state(&states, ATSPI_STATE_FOCUSED)
        {
            if let Some(role) = get_role(conn, &bus, &path)
                && (role == ATSPI_ROLE_PASSWORD_TEXT || role == ATSPI_ROLE_TERMINAL)
            {
                return FocusedTextObservation::SensitiveSkipped;
            }
            if has_state(&states, ATSPI_STATE_EDITABLE)
                && let Some(text) = get_bounded_text(conn, &bus, &path)
            {
                return FocusedTextObservation::EditableText(text);
            }
        }
        let children = get_children(conn, &bus, &path);
        for child in children.into_iter().rev().take(64) {
            stack.push(child);
        }
    }
    FocusedTextObservation::Unavailable
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitset_state_helper_detects_focused_and_editable_bits() {
        let states = vec![(1u32 << ATSPI_STATE_EDITABLE) | (1u32 << ATSPI_STATE_FOCUSED)];
        assert!(has_state(&states, ATSPI_STATE_EDITABLE));
        assert!(has_state(&states, ATSPI_STATE_FOCUSED));
        assert!(!has_state(&states, 31));
        assert!(!has_state(&[], ATSPI_STATE_FOCUSED));
    }
}
