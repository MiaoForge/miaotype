//! MPRIS media auto-pause and selective resume controller via pure-Rust D-Bus (`zbus`).
//!
//! Only players actively in `"Playing"` state when recording starts are paused, and
//! only those exact bus names are resumed when recording ends/cancels/fails/locks.

use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const MPRIS_PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";

/// Abstract controller for pausing active media players during dictation.
pub trait MprisController: Send + Sync {
    /// Pause players currently reporting `PlaybackStatus == "Playing"`, returning the
    /// bus names that were actually paused by this call.
    fn pause_playing(&self) -> Vec<String>;

    /// Resume only the players previously returned by [`Self::pause_playing`].
    fn resume_paused(&self, players: &[String]);
}

/// Default no-op controller used in tests or when MPRIS integration is disabled.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopMprisController;

impl MprisController for NoopMprisController {
    fn pause_playing(&self) -> Vec<String> {
        Vec::new()
    }

    fn resume_paused(&self, _players: &[String]) {}
}

/// Live Session D-Bus MPRIS controller (silently skips when D-Bus or players are absent).
#[derive(Debug, Default, Clone, Copy)]
pub struct DbusMprisController;

impl DbusMprisController {
    pub fn new() -> Self {
        Self
    }
}

impl MprisController for DbusMprisController {
    fn pause_playing(&self) -> Vec<String> {
        let Ok(conn) = Connection::session() else {
            return Vec::new();
        };
        let Ok(reply) = conn.call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "ListNames",
            &(),
        ) else {
            return Vec::new();
        };
        let Ok(names) = reply.body().deserialize::<Vec<String>>() else {
            return Vec::new();
        };

        let mut paused = Vec::new();
        for name in names {
            if !name.starts_with(MPRIS_PREFIX) {
                continue;
            }
            let Ok(prop_reply) = conn.call_method(
                Some(name.as_str()),
                MPRIS_PATH,
                Some(DBUS_PROPS_IFACE),
                "Get",
                &(MPRIS_PLAYER_IFACE, "PlaybackStatus"),
            ) else {
                continue;
            };
            let Ok(val) = prop_reply.body().deserialize::<OwnedValue>() else {
                continue;
            };
            let Ok(status) = val.downcast_ref::<zbus::zvariant::Str<'_>>() else {
                continue;
            };
            if status.as_str() == "Playing"
                && conn
                    .call_method(
                        Some(name.as_str()),
                        MPRIS_PATH,
                        Some(MPRIS_PLAYER_IFACE),
                        "Pause",
                        &(),
                    )
                    .is_ok()
            {
                paused.push(name);
            }
        }
        paused
    }

    fn resume_paused(&self, players: &[String]) {
        if players.is_empty() {
            return;
        }
        let Ok(conn) = Connection::session() else {
            return;
        };
        for name in players {
            let _ = conn.call_method(
                Some(name.as_str()),
                MPRIS_PATH,
                Some(MPRIS_PLAYER_IFACE),
                "Play",
                &(),
            );
        }
    }
}
