//! Overlay CSS styles and symbolic brand icon loader for capsule and draft bar windows.

use gtk4::gdk::Texture;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, CssProvider, Image};

const SYMBOLIC_ICON_SVG: &str = include_str!("../../../../assets/icons/miaotype-symbolic.svg");

const MIAOTYPE_CSS: &str = r#"
window.miaotype-window {
    background-color: transparent;
    background-image: none;
}

.miao-capsule {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: 23px;
    box-shadow: none;
    padding: 8px 18px;
    min-height: 30px;
}

.miao-capsule-dispatched {
    background-image: none;
    background-color: #13221D;
    border: 1px solid rgba(52, 211, 153, 0.32);
}

.miao-capsule-pending {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(167, 139, 250, 0.35);
}

.miao-capsule-risk {
    border-color: rgba(245, 158, 11, 0.45);
}

.miao-capsule.miao-recording {
    padding: 6px 7px 6px 15px;
    border-radius: 999px;
    border-color: #393c4b;
    background-color: #181a24;
}
.miao-recording .miao-label-mono {
    color: #e1e3ef;
    font-size: 13px;
    font-weight: 500;
}
.miao-recording button {
    padding: 0;
    min-width: 30px;
    min-height: 30px;
    border-radius: 999px;
    border: none;
    box-shadow: none;
    background-image: none;
    transition: background-color 120ms ease;
}
button.miao-cancel { background-color: transparent; color: #a7aabc; }
button.miao-cancel:hover { background-color: #422735; color: #ff98ab; }
button.miao-finish { background-color: #bab2ff; color: #211d40; }
button.miao-finish:hover { background-color: #d3ceff; }
button.miao-finish:active { background-color: #9a8cf9; }

.miao-dot-recording {
    background-color: #F43F5E;
    border-radius: 999px;
    min-width: 8px;
    min-height: 8px;
}

.miao-wave-bar {
    background-color: #FB7185;
    border-radius: 2px;
    min-width: 3px;
}

.miao-spinner-processing {
    color: #818CF8;
    min-width: 14px;
    min-height: 14px;
}

.miao-check-dispatched {
    color: #34D399;
    font-weight: 700;
    font-size: 14px;
}

.miao-shield-pending {
    color: #A78BFA;
    font-size: 14px;
}

.miao-label-primary {
    color: #F8FAFC;
    font-size: 14px;
    font-weight: 500;
}

.miao-label-dispatched {
    color: #ECFDF5;
    font-size: 14px;
    font-weight: 500;
}

.miao-label-dispatched-link {
    color: #6EE7B7;
    font-size: 13px;
}

.miao-label-muted {
    color: #94A3B8;
    font-size: 13px;
}

.miao-label-mono {
    color: #94A3B8;
    font-family: "JetBrains Mono", "Fira Code", "Noto Sans Mono", monospace;
    font-size: 12.5px;
}

.miao-hint-muted {
    color: #94A3B8;
    font-size: 11.5px;
    padding-right: 4px;
}

.miao-draft-card {
    background-image: none;
    background-color: #181B26;
    border: 1px solid rgba(255, 255, 255, 0.14);
    border-radius: 15px;
    box-shadow: none;
    min-width: 580px;
}

.miao-draft-card-stacked {
    min-width: 0;
}

.miao-draft-card-risk {
    border-color: rgba(245, 158, 11, 0.30);
}

.miao-divider {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.12);
    min-width: 1px;
    min-height: 22px;
}

.miao-risk-strip {
    background-image: none;
    background-color: rgba(245, 158, 11, 0.08);
    border-bottom: 1px solid rgba(245, 158, 11, 0.18);
    border-top-left-radius: 14px;
    border-top-right-radius: 14px;
    padding: 9px 16px;
}

.miao-risk-accent {
    background-image: none;
    background-color: #F59E0B;
    border-radius: 2px;
    min-width: 3px;
    min-height: 15px;
}

.miao-risk-title {
    color: #FBBF24;
    font-size: 12.5px;
    font-weight: 600;
}

.miao-risk-text {
    color: rgba(253, 230, 138, 0.90);
    font-size: 12.5px;
    font-weight: 400;
}

button.miao-risk-tab-btn {
    background-image: none;
    background-color: transparent;
    border: 1px solid transparent;
    border-radius: 7px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #FDE68A;
    font-size: 12px;
    font-weight: 500;
    padding: 3px 8px;
    min-height: 24px;
    transition: all 140ms ease;
}

button.miao-risk-tab-btn:hover {
    background-color: rgba(245, 158, 11, 0.14);
    border-color: rgba(245, 158, 11, 0.28);
}

.miao-draft-body {
    padding: 16px 22px 14px 22px;
}

.miao-draft-footer {
    border-top: 1px solid rgba(255, 255, 255, 0.08);
    background-color: rgba(255, 255, 255, 0.02);
    border-bottom-left-radius: 14px;
    border-bottom-right-radius: 14px;
    padding: 10px 14px 10px 20px;
}

.miao-mode-badge {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.06);
    border-radius: 6px;
    color: #94A3B8;
    font-size: 11.5px;
    padding: 2px 7px;
}

.miao-draft-row {
    padding: 10px 14px;
}

.miao-draft-textview,
.miao-draft-textview text {
    background-image: none;
    background-color: transparent;
    color: #F8FAFC;
    font-size: 15px;
    caret-color: #A78BFA;
}

.miao-draft-body .miao-draft-textview,
.miao-draft-body .miao-draft-textview text {
    font-size: 16px;
    color: #e7e9f2;
}

button.miao-btn-ghost {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.06);
    border: 1px solid rgba(255, 255, 255, 0.10);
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

button.miao-btn-ghost:hover {
    background-image: none;
    background-color: rgba(255, 255, 255, 0.11);
}

button.miao-btn-amber {
    background-image: none;
    background-color: rgba(245, 158, 11, 0.14);
    border: 1px solid rgba(245, 158, 11, 0.34);
    border-radius: 8px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #FDE68A;
    font-size: 12.5px;
    padding: 4px 10px;
    min-height: 28px;
    transition: all 140ms ease;
}

button.miao-btn-learn {
    background-image: none;
    background-color: rgba(123, 104, 255, 0.16);
    border: 1px solid rgba(167, 139, 250, 0.42);
    border-radius: 8px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #DDD6FE;
    font-size: 12px;
    font-weight: 500;
    padding: 4px 9px;
    min-height: 28px;
    transition: all 140ms ease;
}

button.miao-btn-learn:hover {
    background-image: none;
    background-color: rgba(123, 104, 255, 0.28);
}

button.miao-btn-primary {
    background-image: linear-gradient(135deg, #7B68FF, #5E6AD2);
    border: none;
    border-radius: 8px;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #FFFFFF;
    font-size: 12.5px;
    font-weight: 600;
    padding: 4px 12px;
    min-height: 28px;
    transition: all 140ms ease;
}

button.miao-btn-icon {
    background-image: none;
    background-color: transparent;
    border: none;
    box-shadow: none;
    text-shadow: none;
    outline: none;
    color: #8B94A8;
    font-size: 14px;
    padding: 2px 6px;
    min-width: 24px;
    min-height: 24px;
    transition: all 140ms ease;
}

button.miao-btn-icon:hover {
    color: #F8FAFC;
}
"#;

pub(super) fn load_css() {
    let provider = CssProvider::new();
    provider.load_from_string(MIAOTYPE_CSS);
    if let Some(display) = gtk4::gdk::Display::default() {
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk4::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

pub(super) fn load_symbolic_icon() -> Option<Image> {
    let tinted = SYMBOLIC_ICON_SVG.replace("currentColor", "#C4B5FD");
    let bytes = glib::Bytes::from_owned(tinted.into_bytes());
    let texture = Texture::from_bytes(&bytes).ok()?;
    let img = Image::from_paintable(Some(&texture));
    img.set_pixel_size(22);
    img.set_valign(Align::Center);
    Some(img)
}
