//! Logical units shared by the settings hosts. Overlay sizes are independent.

#[derive(Debug, PartialEq, Eq)]
pub struct SettingsWindow {
    pub initial: (i32, i32),
    pub minimum: (i32, i32),
}

impl SettingsWindow {
    /// Reserve space for window decorations even on a low-resolution display.
    pub fn fit(work_area: Option<(i32, i32)>) -> Self {
        let (w, h) = work_area
            .filter(|&(w, h)| w > 0 && h > 0)
            .map(|(w, h)| ((w - 32).max(1), (h - 48).max(1)))
            .unwrap_or((1000, 760));
        Self {
            initial: (w.min(1000), h.min(760)),
            minimum: (w.min(920), h.min(700)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_window_respects_the_logical_work_area() {
        let desktop = SettingsWindow::fit(Some((1920, 1040)));
        assert_eq!(desktop.initial, (1000, 760));
        assert_eq!(desktop.minimum, (920, 700));
        assert_eq!(SettingsWindow::fit(None), desktop);
        assert_eq!(SettingsWindow::fit(Some((0, 0))), desktop);
        let scaled = SettingsWindow::fit(Some((800, 600)));
        assert_eq!(scaled.minimum, (768, 552));
        assert_eq!(scaled.initial, scaled.minimum);
        let laptop = SettingsWindow::fit(Some((1366, 768)));
        assert_eq!(laptop.initial, (1000, 720));
        assert_eq!(laptop.minimum, (920, 700));
    }
}
