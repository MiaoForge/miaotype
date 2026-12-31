//! Native Linux StatusNotifierItem (SNI) system tray icon via pure-Rust `ksni`.
//!
//! Includes a built-in 32x32 ARGB32 fallback pixmap (purple gradient rounded badge
//! with white cat-ear contour and centered waveform bars) so trays render crisply
//! even inside AppImage or desktops without hicolor theme icons installed.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ksni::blocking::{Handle, TrayMethods};
use ksni::{Category, Icon, MenuItem, ToolTip, Tray, menu::StandardItem};
use miaotype_core::SessionPhase;

type TrayCallback = Arc<dyn Fn() + Send + Sync>;

/// Return a privacy-safe tooltip label for the current session phase (never contains text/titles).
pub fn tray_tooltip_text(phase: SessionPhase, risk_flagged: bool) -> &'static str {
    match phase {
        SessionPhase::Idle => "MiaoType 喵言 · 就绪",
        SessionPhase::Preparing | SessionPhase::Recording => "MiaoType 喵言 · 录音中…",
        SessionPhase::Processing | SessionPhase::Delivering => "MiaoType 喵言 · 整理中…",
        SessionPhase::PendingDraft if risk_flagged => "MiaoType 喵言 · 草稿待核对",
        SessionPhase::PendingDraft => "MiaoType 喵言 · 草稿待取",
    }
}

/// Render a crisp 32x32 ARGB32 fallback tray icon in pure Rust.
///
/// Format matches the StatusNotifierItem spec (big-endian ARGB bytes per pixel).
pub fn render_tray_icon_argb32() -> Vec<u8> {
    const SIZE: usize = 32;
    let mut buf = vec![0u8; SIZE * SIZE * 4];

    let set_px = |buf: &mut [u8], x: usize, y: usize, a: u8, r: u8, g: u8, b: u8| {
        if x >= SIZE || y >= SIZE {
            return;
        }
        let idx = (y * SIZE + x) * 4;
        buf[idx] = a;
        buf[idx + 1] = r;
        buf[idx + 2] = g;
        buf[idx + 3] = b;
    };

    // Rounded-rect purple gradient badge (#7B68FF -> #5E6AD2).
    let half = (SIZE as f32 - 1.0) / 2.0;
    let corner_r = 7.5f32;
    let inner = half - corner_r - 1.0;

    for y in 0..SIZE {
        for x in 0..SIZE {
            let dx = (x as f32 - half).abs() - inner;
            let dy = (y as f32 - half).abs() - inner;
            let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.max(dy).min(0.0);
            let dist = outside - corner_r;
            if dist <= 0.5 {
                let alpha = ((0.5 - dist).clamp(0.0, 1.0) * 255.0).round() as u8;
                let t = ((x + y) as f32 / ((SIZE - 1) * 2) as f32).clamp(0.0, 1.0);
                let r = (0x7B as f32 + (0x5E as f32 - 0x7B as f32) * t).round() as u8;
                let g = (0x68 as f32 + (0x6A as f32 - 0x68 as f32) * t).round() as u8;
                let b = (0xFF as f32 + (0xD2 as f32 - 0xFF as f32) * t).round() as u8;
                set_px(&mut buf, x, y, alpha, r, g, b);
            }
        }
    }

    // Helper for crisp white anti-aliased-free stroke segments inside the badge.
    let draw_line = |buf: &mut [u8], x0: f32, y0: f32, x1: f32, y1: f32, thickness: f32| {
        let steps = ((x1 - x0).abs().max((y1 - y0).abs()) * 2.0).max(1.0) as usize;
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let cx = x0 + (x1 - x0) * t;
            let cy = y0 + (y1 - y0) * t;
            let r_ceil = thickness.ceil() as i32;
            for dy in -r_ceil..=r_ceil {
                for dx in -r_ceil..=r_ceil {
                    let px = cx.round() as i32 + dx;
                    let py = cy.round() as i32 + dy;
                    if px >= 0
                        && py >= 0
                        && ((dx as f32).powi(2) + (dy as f32).powi(2)).sqrt() <= thickness
                    {
                        set_px(buf, px as usize, py as usize, 255, 248, 250, 252);
                    }
                }
            }
        }
    };

    // White cat-ear contour outline.
    draw_line(&mut buf, 7.0, 22.0, 7.0, 12.0, 0.9);
    draw_line(&mut buf, 7.0, 12.0, 10.5, 6.5, 0.9);
    draw_line(&mut buf, 10.5, 6.5, 13.5, 11.0, 0.9);
    draw_line(&mut buf, 13.5, 11.0, 18.5, 11.0, 0.9);
    draw_line(&mut buf, 18.5, 11.0, 21.5, 6.5, 0.9);
    draw_line(&mut buf, 21.5, 6.5, 25.0, 12.0, 0.9);
    draw_line(&mut buf, 25.0, 12.0, 25.0, 22.0, 0.9);
    draw_line(&mut buf, 7.0, 22.0, 11.0, 24.5, 0.9);
    draw_line(&mut buf, 11.0, 24.5, 21.0, 24.5, 0.9);
    draw_line(&mut buf, 21.0, 24.5, 25.0, 22.0, 0.9);

    // Three centered vertical waveform bars inside the silhouette.
    draw_line(&mut buf, 12.5, 16.5, 12.5, 20.5, 1.0);
    draw_line(&mut buf, 16.0, 14.0, 16.0, 21.5, 1.0);
    draw_line(&mut buf, 19.5, 16.5, 19.5, 20.5, 1.0);

    buf
}

/// SNI tray state implementation.
pub struct MiaoTray {
    phase: SessionPhase,
    risk_flagged: bool,
    open_settings_flag: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    on_toggle: TrayCallback,
    on_show: TrayCallback,
    icon_pixmap: Vec<Icon>,
}

impl Tray for MiaoTray {
    fn id(&self) -> String {
        "miaotype".to_owned()
    }

    fn title(&self) -> String {
        "MiaoType 喵言".to_owned()
    }

    fn category(&self) -> Category {
        Category::ApplicationStatus
    }

    fn icon_name(&self) -> String {
        "miaotype".to_owned()
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        self.icon_pixmap.clone()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: tray_tooltip_text(self.phase, self.risk_flagged).to_owned(),
            description: String::new(),
            icon_name: "miaotype".to_owned(),
            icon_pixmap: Vec::new(),
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.open_settings_flag.store(true, Ordering::Release);
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem {
                label: "打开设置".to_owned(),
                activate: Box::new(|this: &mut Self| {
                    this.open_settings_flag.store(true, Ordering::Release);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "开始 / 停止听写".to_owned(),
                activate: Box::new(|this: &mut Self| {
                    (this.on_toggle)();
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "查看最近草稿".to_owned(),
                activate: Box::new(|this: &mut Self| {
                    (this.on_show)();
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "退出喵言".to_owned(),
                activate: Box::new(|this: &mut Self| {
                    this.stop_flag.store(true, Ordering::Release);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Handle wrapping the active `ksni` blocking tray service.
pub struct TrayHandle {
    handle: Handle<MiaoTray>,
}

impl TrayHandle {
    pub fn update_status(&self, phase: SessionPhase, risk_flagged: bool) {
        self.handle.update(move |tray| {
            tray.phase = phase;
            tray.risk_flagged = risk_flagged;
        });
    }

    pub fn shutdown(self) {
        self.handle.shutdown();
    }
}

/// Spawn the system tray icon on Session D-Bus; silently returns `None` if unavailable.
pub fn spawn_tray(
    open_settings_flag: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    on_toggle: impl Fn() + Send + Sync + 'static,
    on_show: impl Fn() + Send + Sync + 'static,
) -> Option<TrayHandle> {
    let icon = Icon {
        width: 32,
        height: 32,
        data: render_tray_icon_argb32(),
    };
    let tray = MiaoTray {
        phase: SessionPhase::Idle,
        risk_flagged: false,
        open_settings_flag,
        stop_flag,
        on_toggle: Arc::new(on_toggle),
        on_show: Arc::new(on_show),
        icon_pixmap: vec![icon],
    };
    let handle = tray.spawn().ok()?;
    Some(TrayHandle { handle })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_tray_icon_is_valid_32x32_argb32_with_transparent_corners() {
        let data = render_tray_icon_argb32();
        assert_eq!(data.len(), 32 * 32 * 4);
        // Top-left corner outside rounded badge should be transparent.
        assert_eq!(data[0], 0);
        // Center waveform pixel should be opaque bright white.
        let center_idx = (17 * 32 + 16) * 4;
        assert_eq!(data[center_idx], 255);
        assert!(
            data[center_idx + 1] > 230 && data[center_idx + 2] > 230 && data[center_idx + 3] > 230
        );
    }

    #[test]
    fn tray_tooltip_maps_all_phases_without_text_leakage() {
        assert_eq!(
            tray_tooltip_text(SessionPhase::Idle, false),
            "MiaoType 喵言 · 就绪"
        );
        assert_eq!(
            tray_tooltip_text(SessionPhase::Recording, false),
            "MiaoType 喵言 · 录音中…"
        );
        assert_eq!(
            tray_tooltip_text(SessionPhase::Processing, false),
            "MiaoType 喵言 · 整理中…"
        );
        assert_eq!(
            tray_tooltip_text(SessionPhase::PendingDraft, false),
            "MiaoType 喵言 · 草稿待取"
        );
        assert_eq!(
            tray_tooltip_text(SessionPhase::PendingDraft, true),
            "MiaoType 喵言 · 草稿待核对"
        );
    }
}
