//! Read-only Linux desktop probes. No device, selection or clipboard access.

pub mod atspi;

pub use atspi::{AtspiFocusedTextObserver, AtspiProbe, probe_atspi_bus};

use miaotype_audio::probe_audio_capability;
use miaotype_core::Config;
use miaotype_delivery::{DeliveryBackend, WaylandDeliveryBackend};
use miaotype_runtime::{
    FocusScope, LockScreenState, OverlaySupport, PermissionState, PlatformCapabilityInput,
    PlatformCapabilityReport, SelectionProbe, ShortcutState, evaluate_platform_capabilities,
};
// A zbus method timeout does not bound the initial transport handshake.
// Bound outstanding workers even when repeated refreshes encounter a stalled bus.
fn bounded_probe<T: Send + 'static>(probe: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    ACTIVE
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            (n < 2).then_some(n + 1)
        })
        .ok()?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let result = probe();
        ACTIVE.fetch_sub(1, Ordering::Release);
        let _ = tx.send(result);
    });
    rx.recv_timeout(std::time::Duration::from_millis(1500)).ok()
}

pub fn query_lock_screen_state_readonly() -> LockScreenState {
    let Ok(conn) = zbus::blocking::connection::Builder::system().and_then(|b| {
        b.method_timeout(std::time::Duration::from_millis(500))
            .build()
    }) else {
        return LockScreenState::Unavailable;
    };
    let pid = std::process::id();
    let session_path = conn
        .call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1",
            Some("org.freedesktop.login1.Manager"),
            "GetSessionByPID",
            &(pid,),
        )
        .ok()
        .and_then(|r| {
            r.body()
                .deserialize::<zbus::zvariant::OwnedObjectPath>()
                .ok()
        })
        .or_else(|| {
            conn.call_method(
                Some("org.freedesktop.login1"),
                "/org/freedesktop/login1",
                Some("org.freedesktop.login1.Manager"),
                "GetSession",
                &("auto",),
            )
            .ok()
            .and_then(|r| {
                r.body()
                    .deserialize::<zbus::zvariant::OwnedObjectPath>()
                    .ok()
            })
        });
    let Some(path) = session_path else {
        return LockScreenState::Unavailable;
    };
    let reply = conn
        .call_method(
            Some("org.freedesktop.login1"),
            path.as_str(),
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.freedesktop.login1.Session", "LockedHint"),
        )
        .ok();
    let Some(reply) = reply else {
        return LockScreenState::Unknown;
    };
    match reply
        .body()
        .deserialize::<zbus::zvariant::OwnedValue>()
        .ok()
        .and_then(|v| v.downcast_ref::<bool>().ok())
    {
        Some(true) => LockScreenState::Locked,
        Some(false) => LockScreenState::Unlocked,
        None => LockScreenState::Unknown,
    }
}

pub fn capabilities(config: &Config) -> PlatformCapabilityReport {
    let audio_probe = probe_audio_capability();
    let delivery_caps = WaylandDeliveryBackend::new().probe_capabilities();
    let (portal_version, lock_state, session_bus_available) = bounded_probe(|| {
        let portal = query_global_shortcuts_portal_version();
        let lock = query_lock_screen_state_readonly();
        let bus = portal.is_some() || zbus::blocking::Connection::session().is_ok();
        (portal, lock, Some(bus))
    })
    .unwrap_or((None, LockScreenState::Unknown, None));

    let input = PlatformCapabilityInput {
        platform: std::env::consts::OS.to_owned(),
        display_session_available: delivery_caps.wayland_display,
        overlay_support: if !delivery_caps.wayland_display {
            OverlaySupport::Unavailable
        } else {
            // Disk presence of `libgtk4-layer-shell` does NOT prove `miaotyped` was
            // compiled with `--features layer-shell` or behaves non-activating on the
            // active compositor, so keep this conservatively as StandardPopup.
            OverlaySupport::StandardPopup
        },
        audio_tools_available: audio_probe.backend.is_some(),
        audio_permission: PermissionState::Unknown,
        // Never open the microphone in a read-only capability probe.
        audio_capture_verified: false,
        focus_scope: if delivery_caps.hyprctl_available {
            FocusScope::WindowLevelOnly
        } else {
            FocusScope::None
        },
        window_level_paste_enabled: config.window_level_paste,
        primary_selection: if !delivery_caps.wayland_display || !delivery_caps.wl_paste_available {
            SelectionProbe::Unsupported
        } else {
            SelectionProbe::Ready
        },
        clipboard_tools_available: delivery_caps.wl_copy_available
            && delivery_caps.wl_paste_available,
        clipboard_permission: PermissionState::Unknown,
        paste_trigger_available: delivery_caps.hyprctl_available || delivery_caps.wtype_available,
        paste_trigger_permission: PermissionState::Unknown,
        // Never claim target app insertion succeeded without live observation.
        paste_delivery_verified: false,
        global_shortcuts_enabled: config.features.global_shortcuts_portal_enabled,
        global_shortcuts_state: match portal_version {
            Some(v) if v >= 1 => ShortcutState::AvailableUnbound,
            Some(_) => ShortcutState::Unsupported,
            None => ShortcutState::Unknown,
        },
        lock_monitor_state: lock_state,
        // One-shot CLI probe does not hold a continuous lock-signal subscription.
        lock_monitor_verified: false,
        media_pause_enabled: config.features.mpris_pause_enabled,
        media_pause_available: session_bus_available,
        quick_paste_enabled: config.quick_paste_enabled,
    };

    evaluate_platform_capabilities(&input)
}

pub fn portal_version() -> Option<u32> {
    bounded_probe(query_global_shortcuts_portal_version).flatten()
}

fn query_global_shortcuts_portal_version() -> Option<u32> {
    let conn = zbus::blocking::connection::Builder::session()
        .and_then(|b| {
            b.method_timeout(std::time::Duration::from_millis(500))
                .build()
        })
        .ok()?;
    let reply = conn
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &("org.freedesktop.portal.GlobalShortcuts", "version"),
        )
        .ok()?;
    let val: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
    val.downcast_ref::<u32>().ok()
}
