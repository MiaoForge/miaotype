//! CSS styling and symbolic icon loading for the GTK4 settings window.

use gtk4::gdk::Texture;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, CssProvider, Image};

const SYMBOLIC_ICON_SVG: &str = include_str!("../../../../assets/icons/miaotype-symbolic.svg");

const SETTINGS_CSS: &str = r#"
window.miao-settings-window {
    background-image: none;
    background-color: #12141E;
    color: #F8FAFC;
    border: 1px solid rgba(255, 255, 255, 0.08);
}

headerbar.miao-headerbar {
    background-image: none;
    background-color: #12141E;
    border: none;
    border-bottom: 1px solid rgba(255, 255, 255, 0.06);
    box-shadow: none;
    min-height: 36px;
    padding: 0 10px;
}

headerbar.miao-headerbar windowcontrols button {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.06);
    border: none;
    box-shadow: none;
    outline: none;
    border-radius: 999px;
    color: #94A3B8;
    min-width: 24px;
    min-height: 24px;
    padding: 0;
    margin: 0 2px;
    transition: all 140ms ease;
}

headerbar.miao-headerbar windowcontrols button:hover {
    background-color: rgba(244, 63, 94, 0.24);
    color: #FFE4E6;
}

.miao-header-title {
    color: #94A3B8;
    font-size: 12px;
    font-weight: 600;
}

.miao-settings-root {
    background-image: none;
    background-color: #12141E;
    border-top: 1px solid rgba(167, 139, 250, 0.30);
}

.miao-sidebar {
    background-image: none;
    background-color: #151824;
    border-right: 1px solid rgba(255, 255, 255, 0.07);
    padding: 16px 12px 14px 12px;
    min-width: 178px;
}

.miao-brand-title {
    color: #F8FAFC;
    font-size: 13.5px;
    font-weight: 700;
}

.miao-brand-sub {
    color: #64748B;
    font-size: 11px;
}

button.miao-nav-btn {
    background-image: none;
    background-color: transparent;
    border: 1px solid transparent;
    border-left: 3px solid transparent;
    border-radius: 8px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #94A3B8;
    font-size: 13px;
    font-weight: 500;
    padding: 6px 10px;
    min-height: 34px;
    transition: all 140ms ease;
}

button.miao-nav-btn:hover {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.05);
    color: #E2E8F0;
}

button.miao-nav-active {
    background-image: none;
    background-color: rgba(123, 104, 255, 0.18);
    border: 1px solid rgba(167, 139, 250, 0.28);
    border-left: 3px solid #A78BFA;
    color: #EDE9FE;
    font-weight: 600;
}

.miao-status-pill {
    background-image: none;
    background-color: rgba(52, 211, 153, 0.10);
    border: 1px solid rgba(52, 211, 153, 0.28);
    border-radius: 999px;
    color: #6EE7B7;
    font-size: 11.5px;
    padding: 5px 10px;
}

.miao-status-pill-warn {
    background-image: none;
    background-color: rgba(251, 191, 36, 0.10);
    border: 1px solid rgba(251, 191, 36, 0.32);
    color: #FDE68A;
}

.miao-page {
    padding: 20px 24px 20px 24px;
}

.miao-page-title {
    color: #F8FAFC;
    font-size: 18px;
    font-weight: 700;
}

.miao-card {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 12px;
    box-shadow: none;
    padding: 14px 16px;
}

.miao-card-dictation {
    border-color: rgba(167, 139, 250, 0.36);
}

.miao-card-command {
    border-color: rgba(34, 211, 238, 0.32);
}

button.miao-card-clickable {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 12px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    padding: 13px 15px;
    transition: all 140ms ease;
}

button.miao-card-clickable:hover {
    background-image: none;
    background-color: #1E2231;
    border-color: rgba(167, 139, 250, 0.40);
}

.miao-card-title {
    color: #E2E8F0;
    font-size: 13px;
    font-weight: 600;
}

.miao-row-divider {
    background-color: rgba(255, 255, 255, 0.06);
    min-height: 1px;
    margin: 1px 0;
}

.miao-metric-label {
    color: #94A3B8;
    font-size: 12px;
    font-weight: 500;
}

.miao-metric-num {
    color: #F8FAFC;
    font-size: 28px;
    font-weight: 700;
}

.miao-metric-unit {
    color: #94A3B8;
    font-size: 13px;
    font-weight: 500;
    margin-bottom: 4px;
}

.miao-metric-green {
    color: #34D399;
}

.miao-metric-amber {
    color: #FBBF24;
}

.miao-muted {
    color: #94A3B8;
    font-size: 12px;
}

.miao-subtle {
    color: #64748B;
    font-size: 11.5px;
}

.miao-tick {
    color: #64748B;
    font-size: 11.5px;
    font-weight: 500;
    transition: all 140ms ease;
}

.miao-tick-active {
    color: #EDE9FE;
    font-weight: 600;
}

.miao-preview-well {
    background-image: none;
    background-color: #10121B;
    border: 1px solid rgba(255, 255, 255, 0.07);
    border-left: 3px solid #7B68FF;
    border-radius: 9px;
    padding: 13px 16px;
}

.miao-preview-raw {
    color: #94A3B8;
    font-size: 12.5px;
}

.miao-preview-out {
    color: #F8FAFC;
    font-size: 13.5px;
    font-weight: 500;
}

.miao-chart-bar {
    background-image: none;
    background-color: #2B3046;
    border-radius: 6px 6px 3px 3px;
    min-width: 30px;
    transition: all 140ms ease;
}

.miao-chart-bar:hover {
    background-color: #3B425E;
}

.miao-chart-bar-today {
    background-image: linear-gradient(180deg, #A78BFA, #6366F1);
}

.miao-chart-baseline {
    background-color: rgba(255, 255, 255, 0.06);
    min-height: 1px;
}

.miao-badge-green {
    background-image: none;
    background-color: rgba(52, 211, 153, 0.14);
    border: 1px solid rgba(52, 211, 153, 0.36);
    border-radius: 999px;
    color: #6EE7B7;
    font-size: 11.5px;
    font-weight: 600;
    padding: 3px 9px;
}

.miao-badge-muted {
    background-image: none;
    background-color: rgba(148, 163, 184, 0.12);
    border: 1px solid rgba(148, 163, 184, 0.24);
    border-radius: 999px;
    color: #CBD5E1;
    font-size: 11px;
    padding: 2px 8px;
}

.miao-keycap {
    background-image: none;
    background-color: #10121B;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-bottom: 2px solid rgba(255, 255, 255, 0.22);
    border-radius: 7px;
    color: #E2E8F0;
    font-family: "JetBrains Mono", "Fira Code", "Noto Sans Mono", monospace;
    font-size: 11.5px;
    font-weight: 600;
    padding: 3px 9px;
}

.miao-dot-ok {
    background-color: #34D399;
    border-radius: 999px;
    min-width: 8px;
    min-height: 8px;
}

.miao-dot-warn {
    background-color: #FBBF24;
    border-radius: 999px;
    min-width: 8px;
    min-height: 8px;
}

switch.miao-switch {
    min-width: 40px;
    min-height: 22px;
    border-radius: 999px;
    background-image: none;
    background-color: #2A2F42;
    border: 1px solid rgba(255, 255, 255, 0.12);
    padding: 2px;
    box-shadow: none;
    outline: none;
    transition: all 140ms ease;
}

switch.miao-switch:checked {
    background-image: linear-gradient(135deg, #7B68FF, #5E6AD2);
    border-color: rgba(167, 139, 250, 0.65);
}

switch.miao-switch:disabled {
    opacity: 0.45;
}

switch.miao-switch slider {
    min-width: 16px;
    min-height: 16px;
    border-radius: 999px;
    background-image: none;
    background-color: #F8FAFC;
    border: none;
    box-shadow: 0 1px 3px rgba(0, 0, 0, 0.35);
    margin: 0;
    transition: all 140ms ease;
}

entry.miao-entry {
    background-image: none;
    background-color: #10121B;
    border: 1px solid rgba(255, 255, 255, 0.12);
    border-radius: 8px;
    box-shadow: none;
    outline: none;
    color: #F8FAFC;
    padding: 4px 10px;
    min-height: 30px;
    font-size: 12.5px;
    transition: all 140ms ease;
}

entry.miao-entry:focus-within {
    border-color: rgba(167, 139, 250, 0.55);
}

button.miao-btn-accent {
    background-image: linear-gradient(135deg, #7B68FF, #5E6AD2);
    border: none;
    border-radius: 8px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #FFFFFF;
    font-size: 12.5px;
    font-weight: 600;
    padding: 5px 12px;
    min-height: 30px;
    transition: all 140ms ease;
}

button.miao-btn-accent:hover {
    background-image: linear-gradient(135deg, #8B7AFF, #6B78E0);
}

button.miao-btn-secondary {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.06);
    border: 1px solid rgba(255, 255, 255, 0.12);
    border-radius: 8px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #E2E8F0;
    font-size: 12.5px;
    padding: 4px 11px;
    min-height: 28px;
    transition: all 140ms ease;
}

button.miao-btn-secondary:hover {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.12);
}

button.miao-chip-remove {
    background-image: none;
    background-color: transparent;
    border: none;
    border-radius: 6px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #64748B;
    font-size: 13px;
    padding: 0 4px;
    min-width: 24px;
    min-height: 24px;
    transition: all 140ms ease;
}

button.miao-chip-remove:hover {
    background-color: rgba(248, 113, 113, 0.12);
    color: #FCA5A5;
}

.miao-seg-group {
    background-image: none;
    background-color: #10121B;
    border: 1px solid rgba(255, 255, 255, 0.09);
    border-radius: 9px;
    padding: 3px;
}

button.miao-seg-btn {
    background-image: none;
    background-color: transparent;
    border: 1px solid transparent;
    border-radius: 6px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #94A3B8;
    font-size: 12px;
    font-weight: 500;
    padding: 3px 12px;
    min-height: 24px;
    transition: all 140ms ease;
}

button.miao-seg-btn:hover {
    color: #E2E8F0;
    background-color: rgba(255, 255, 255, 0.04);
}

button.miao-seg-active {
    background-image: none;
    background-color: rgba(123, 104, 255, 0.22);
    border-color: rgba(167, 139, 250, 0.42);
    color: #EDE9FE;
    font-weight: 600;
}

.miao-dict-toolbar {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 12px;
    padding: 11px 13px;
}

entry.miao-search-entry {
    background-image: none;
    background-color: #10121B;
    border: 1px solid rgba(255, 255, 255, 0.11);
    border-radius: 8px;
    box-shadow: none;
    outline: none;
    color: #F8FAFC;
    padding: 2px 8px;
    min-height: 32px;
    font-size: 12.5px;
    transition: all 140ms ease;
}

entry.miao-search-entry:focus-within {
    border-color: rgba(167, 139, 250, 0.55);
}

entry.miao-search-entry image {
    color: #64748B;
}

.miao-table-card {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 12px;
    padding: 0;
}

.miao-table-header {
    padding: 8px 14px;
    background-color: rgba(255, 255, 255, 0.02);
    border-top-left-radius: 11px;
    border-top-right-radius: 11px;
}

.miao-table-col-label {
    color: #64748B;
    font-size: 11.5px;
    font-weight: 600;
}

.miao-dict-row {
    padding: 4px 14px;
    min-height: 32px;
    transition: background-color 120ms ease;
}

.miao-dict-row:hover {
    background-color: rgba(255, 255, 255, 0.03);
}

.miao-dict-target {
    color: #F8FAFC;
    font-size: 13px;
    font-weight: 600;
}

.miao-dict-trigger {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.04);
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 6px;
    color: #CBD5E1;
    font-size: 12px;
    padding: 2px 8px;
}

.miao-dict-dash {
    color: #475569;
    font-size: 12.5px;
}

.miao-badge-alias {
    background-image: none;
    background-color: rgba(123, 104, 255, 0.16);
    border: 1px solid rgba(167, 139, 250, 0.34);
    border-radius: 999px;
    color: #C4B5FD;
    font-size: 11px;
    font-weight: 600;
    padding: 2px 8px;
}

.miao-badge-term {
    background-image: none;
    background-color: rgba(148, 163, 184, 0.10);
    border: 1px solid rgba(148, 163, 184, 0.22);
    border-radius: 999px;
    color: #94A3B8;
    font-size: 11px;
    font-weight: 600;
    padding: 2px 8px;
}

.miao-count-badge {
    background-image: none;
    background-color: rgba(148, 163, 184, 0.12);
    border: 1px solid rgba(148, 163, 184, 0.22);
    border-radius: 999px;
    color: #CBD5E1;
    font-size: 11px;
    font-weight: 600;
    padding: 1px 8px;
}

.miao-empty-hint {
    color: #64748B;
    font-size: 12.5px;
    padding: 18px 12px;
}

button.miao-btn-download {
    min-height: 28px;
    padding: 3px 14px;
}

scale.miao-settings-scale {
    padding: 4px 0;
    outline: none;
}

scale.miao-settings-scale trough {
    background-image: none;
    background-color: #2A2F42;
    border-radius: 999px;
    border: none;
    box-shadow: none;
    min-height: 6px;
}

scale.miao-settings-scale highlight {
    background-image: linear-gradient(90deg, #7B68FF, #A78BFA);
    border-radius: 999px;
    border: none;
}

scale.miao-settings-scale slider {
    background-image: none;
    background-color: #EDE9FE;
    border: 2px solid #7B68FF;
    border-radius: 999px;
    box-shadow: 0 1px 4px rgba(0, 0, 0, 0.4);
    min-width: 16px;
    min-height: 16px;
    transition: all 140ms ease;
}

scale.miao-settings-scale marks mark indicator {
    background-color: rgba(255, 255, 255, 0.18);
    min-width: 2px;
    min-height: 5px;
}

.miao-diag-panel {
    background-image: none;
    background-color: #10121B;
    border: 1px solid rgba(255, 255, 255, 0.08);
    border-radius: 9px;
    padding: 10px 12px;
}

.miao-error-text {
    color: #FCA5A5;
    font-size: 12px;
}

.miao-model-row {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.03);
    border: 1px solid rgba(255, 255, 255, 0.06);
    border-radius: 9px;
    padding: 9px 11px;
}

progressbar.miao-model-progress trough {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.08);
    border-radius: 999px;
    border: none;
    min-height: 6px;
}

progressbar.miao-model-progress progress {
    background-image: linear-gradient(90deg, #7B68FF, #A78BFA);
    border-radius: 999px;
    border: none;
    min-height: 6px;
}

.miao-nav-icon {
    min-width: 18px;
    font-size: 13px;
}

.miao-chart-axis {
    color: #64748B;
    font-size: 10.5px;
    min-width: 38px;
}

.miao-chart-val {
    color: #94A3B8;
    font-size: 10px;
    font-weight: 500;
}

progressbar.miao-mic-meter trough {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.08);
    border-radius: 999px;
    border: none;
    min-height: 7px;
}

progressbar.miao-mic-meter progress {
    background-image: linear-gradient(90deg, #34D399, #A78BFA);
    border-radius: 999px;
    border: none;
    min-height: 7px;
}
"#;

pub(super) fn load_settings_css() {
    let provider = CssProvider::new();
    provider.load_from_string(SETTINGS_CSS);
    if let Some(display) = gtk4::gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

pub(super) fn load_symbolic_icon(size: i32) -> Option<Image> {
    let tinted = SYMBOLIC_ICON_SVG.replace("currentColor", "#C4B5FD");
    let bytes = glib::Bytes::from_owned(tinted.into_bytes());
    let texture = Texture::from_bytes(&bytes).ok()?;
    let img = Image::from_paintable(Some(&texture));
    img.set_pixel_size(size);
    img.set_valign(Align::Center);
    Some(img)
}
