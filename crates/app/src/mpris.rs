//! MPRIS media auto-pause and selective resume controller via pure-Rust D-Bus (`zbus`).
//!
//! Only players actively in `"Playing"` state when recording starts are paused, their
//! unique D-Bus owner is recorded, and before resuming we re-check that the same owner
//! is still alive and in `"Paused"` state (never reviving `"Stopped"` or replaced players).

use std::time::Duration;

use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const MPRIS_PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";
const DBUS_PROPS_IFACE: &str = "org.freedesktop.DBus.Properties";
const MPRIS_METHOD_TIMEOUT: Duration = Duration::from_millis(800);

/// Identity of a player actually paused by MiaoType during a recording session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PausedPlayer {
    pub bus_name: String,
    pub owner: String,
}

/// Abstract controller for pausing active media players during dictation.
pub trait MprisController: Send + Sync {
    /// Pause players currently reporting `PlaybackStatus == "Playing"`, returning the
    /// `(bus_name, unique_owner)` records that were actually paused by this call.
    fn pause_playing(&self) -> Vec<PausedPlayer>;

    /// Resume only the players previously returned by [`Self::pause_playing`],
    /// skipping any whose owner changed or whose status is no longer `"Paused"`.
    fn resume_paused(&self, players: &[PausedPlayer]);
}

/// Default no-op controller used in tests or when MPRIS integration is disabled.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopMprisController;

impl MprisController for NoopMprisController {
    fn pause_playing(&self) -> Vec<PausedPlayer> {
        Vec::new()
    }

    fn resume_paused(&self, _players: &[PausedPlayer]) {}
}

/// Live Session D-Bus MPRIS controller (silently skips when D-Bus or players are absent).
#[derive(Debug, Default, Clone, Copy)]
pub struct DbusMprisController;

impl DbusMprisController {
    pub fn new() -> Self {
        Self
    }
}

fn connect_session_with_timeout() -> Option<Connection> {
    zbus::blocking::connection::Builder::session()
        .ok()?
        .method_timeout(MPRIS_METHOD_TIMEOUT)
        .build()
        .ok()
}

fn query_name_owner(conn: &Connection, bus_name: &str) -> Option<String> {
    let reply = conn
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            "GetNameOwner",
            &(bus_name,),
        )
        .ok()?;
    reply.body().deserialize::<String>().ok()
}

fn query_playback_status(conn: &Connection, bus_name: &str) -> Option<String> {
    let prop_reply = conn
        .call_method(
            Some(bus_name),
            MPRIS_PATH,
            Some(DBUS_PROPS_IFACE),
            "Get",
            &(MPRIS_PLAYER_IFACE, "PlaybackStatus"),
        )
        .ok()?;
    let val = prop_reply.body().deserialize::<OwnedValue>().ok()?;
    val.downcast_ref::<zbus::zvariant::Str<'_>>()
        .ok()
        .map(|s| s.as_str().to_owned())
}

impl MprisController for DbusMprisController {
    fn pause_playing(&self) -> Vec<PausedPlayer> {
        let Some(conn) = connect_session_with_timeout() else {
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
            let Some(owner) = query_name_owner(&conn, &name) else {
                continue;
            };
            if query_playback_status(&conn, &name).as_deref() == Some("Playing")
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
                paused.push(PausedPlayer {
                    bus_name: name,
                    owner,
                });
            }
        }
        paused
    }

    fn resume_paused(&self, players: &[PausedPlayer]) {
        if players.is_empty() {
            return;
        }
        let Some(conn) = connect_session_with_timeout() else {
            return;
        };
        for player in players {
            // Re-verify the exact same player instance is still on the bus and still Paused
            // so we never accidentally restart a Stopped player or a newly launched instance.
            if query_name_owner(&conn, &player.bus_name).as_deref() != Some(player.owner.as_str()) {
                continue;
            }
            if query_playback_status(&conn, &player.bus_name).as_deref() != Some("Paused") {
                continue;
            }
            let _ = conn.call_method(
                Some(player.bus_name.as_str()),
                MPRIS_PATH,
                Some(MPRIS_PLAYER_IFACE),
                "Play",
                &(),
            );
        }
    }
}
