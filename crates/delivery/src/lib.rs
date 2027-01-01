//! Capability-aware Wayland delivery backend, window classification, clipboard
//! safety checks, and single-shot paste without retries or `PRIMARY` pollution.

use std::fmt;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use miaotype_core::{
    ClipboardState, DeliveryOutcome, DeliveryPlan, NotSentReason, TargetTrust, UnknownReason,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

const DEFAULT_PRE_PASTE_DELAY_MS: u64 = 50;
const DEFAULT_RESTORE_DELAY_MS: u64 = 350;
const MAX_RICH_CLIPBOARD_BYTES: usize = 2 * 1024 * 1024;
const MAX_RICH_CLIPBOARD_MIMES: usize = 8;

/// Coarse classification of the focused window (contains no window title).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowClass {
    Regular,
    /// Window identity alone cannot identify the active tab or editor pane.
    MultiSurface,
    TitledMultiSurface,
    Terminal,
    Unknown,
}

/// Privacy-safe reference to a desktop window.
///
/// Stores only a comparison token for the window context and the
/// coarse [`WindowClass`]. Window titles are intentionally never stored or logged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowRef {
    pub handle_hash: u64,
    pub class: WindowClass,
}

/// Runtime capability snapshot for desktop delivery (used by `doctor` and delivery guards).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryCapabilities {
    pub wayland_display: bool,
    pub hyprctl_available: bool,
    pub wl_copy_available: bool,
    pub wl_paste_available: bool,
    pub wtype_available: bool,
    pub layer_shell_available: bool,
    pub quick_paste_ready: bool,
}

/// Delivery errors (never contain clipboard contents or window titles).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DeliveryError {
    #[error("clipboard tool unavailable: {tool}")]
    ToolUnavailable { tool: &'static str },
    #[error("failed to write clipboard: {reason}")]
    ClipboardWriteFailed { reason: String },
    #[error("failed to read clipboard: {reason}")]
    ClipboardReadFailed { reason: String },
}

/// Result of a strictly read-only `PRIMARY` selection probe.
///
/// Distinguishes confirmed empty selection from read failures so offline quick-ask
/// is never triggered accidentally when the selection cannot be inspected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrimarySelection {
    Selected(String),
    Empty,
    Unavailable,
}

/// Abstract desktop delivery backend.
pub trait DeliveryBackend: Send + Sync {
    fn probe_capabilities(&self) -> DeliveryCapabilities;
    fn capture_window_ref(&self) -> Option<WindowRef>;
    fn evaluate_preconditions(
        &self,
        quick_paste_enabled: bool,
        window_level_paste: bool,
        start_window: Option<&WindowRef>,
    ) -> DeliveryPlan;
    fn copy_to_clipboard(&self, text: &str) -> Result<(), DeliveryError>;
    fn attempt_single_paste(&self, text: &str) -> DeliveryOutcome;
    /// Explicit user-initiated paste (e.g. clicking `粘贴 ↵` in the draft bar).
    /// Allows overwriting an existing non-text clipboard (without restoring it),
    /// while still emitting at most one Ctrl+v and never touching `PRIMARY`.
    fn attempt_explicit_paste(&self, text: &str) -> DeliveryOutcome {
        self.attempt_single_paste(text)
    }
    /// Read the current `PRIMARY` selection strictly read-only (never writes `PRIMARY`).
    ///
    /// Returns [`PrimarySelection::Unavailable`] when the backend cannot confirm whether
    /// a selection exists, when decoding fails, or when the selection exceeds 8000 chars.
    fn read_primary_selection(&self) -> PrimarySelection {
        PrimarySelection::Unavailable
    }
    /// Read plain-text clipboard content ONLY when clipboard MIME classification is
    /// `SafePlainText` (never touches image/file/binary clipboards).
    fn read_plain_clipboard_text(&self) -> Option<String> {
        None
    }
    /// Return a privacy-safe non-reversible fingerprint of the current clipboard
    /// (`Ok(None)` when empty, `Ok(Some(hash))` when non-empty, `Err` when unreadable).
    ///
    /// Used to detect whether the user copied new content during recording/processing
    /// without retaining raw clipboard contents.
    fn clipboard_fingerprint(&self) -> Result<Option<u64>, DeliveryError> {
        Ok(None)
    }
}

/// Internal seam allowing deterministic offline testing of Wayland clipboard/paste logic.
trait WaylandOps: Send + Sync {
    fn list_clipboard_types(&self) -> Result<String, DeliveryError>;
    fn read_plain_clipboard(&self) -> Result<Option<String>, DeliveryError>;
    fn write_clipboard(&self, text: &str) -> Result<(), DeliveryError>;
    fn clear_clipboard(&self) -> Result<(), DeliveryError>;
    fn trigger_ctrl_v(&self) -> Result<(), PasteTriggerError>;
    fn active_window_json(&self) -> Option<String>;
    fn capabilities(&self) -> DeliveryCapabilities;
    fn supports_rich_clipboard_restore(&self) -> bool {
        false
    }
    fn snapshot_rich_clipboard(&self, _types: &str) -> Option<Vec<(String, Vec<u8>)>> {
        None
    }
    fn restore_multi_mime_clipboard(
        &self,
        _entries: &[(String, Vec<u8>)],
    ) -> Result<(), DeliveryError> {
        Err(DeliveryError::ClipboardWriteFailed {
            reason: "multi-MIME restore unsupported".to_owned(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PasteTriggerError {
    Unavailable,
    SpawnFailed,
    FailedAfterSpawn,
}

/// Evaluate target trust from start window vs current window (never exposing titles).
pub fn evaluate_target_trust(
    start_window: Option<&WindowRef>,
    current_window: Option<&WindowRef>,
) -> TargetTrust {
    target_trust_with_policy(start_window, current_window, false)
}

impl WindowClass {
    pub fn allows_paste(self, window_level_paste: bool) -> bool {
        self == Self::Regular || (self == Self::TitledMultiSurface && window_level_paste)
    }
}

fn target_trust_with_policy(
    start_window: Option<&WindowRef>,
    current_window: Option<&WindowRef>,
    window_level_paste: bool,
) -> TargetTrust {
    let Some(current) = current_window else {
        return TargetTrust::Uncertain;
    };
    if current.class == WindowClass::Terminal {
        return TargetTrust::Terminal;
    }
    let Some(start) = start_window else {
        return TargetTrust::Uncertain;
    };
    if current.handle_hash != start.handle_hash {
        return TargetTrust::FocusChanged;
    }
    if start.class == current.class && current.class.allows_paste(window_level_paste) {
        TargetTrust::TrustedRegular
    } else {
        TargetTrust::Uncertain
    }
}

/// Parse `hyprctl activewindow -j` output into a title-free [`WindowRef`].
///
/// Detect embedded terminals and include the multi-surface window title in a process-local
/// comparison token. Never retain or log the raw title.
pub fn parse_hyprctl_active_window(json_str: &str) -> Option<WindowRef> {
    let trimmed = json_str.trim();
    if trimmed.is_empty() || trimmed == "{}" {
        return None;
    }
    #[derive(Deserialize)]
    struct HyprWindow {
        #[serde(default)]
        address: String,
        #[serde(default)]
        class: String,
        #[serde(rename = "initialClass", default)]
        initial_class: String,
        #[serde(default)]
        title: String,
    }
    let parsed: HyprWindow = serde_json::from_str(trimmed).ok()?;
    if parsed.address.trim().is_empty() {
        return None;
    }
    let mut handle_hash = fnv1a_64(parsed.address.trim().as_bytes());
    let mut class = classify_window_class(&parsed.class, &parsed.initial_class);
    if class == WindowClass::MultiSurface {
        use std::hash::{BuildHasher, RandomState};
        static HASHER: std::sync::LazyLock<RandomState> =
            std::sync::LazyLock::new(RandomState::new);
        if is_embedded_terminal_host(&parsed.class, &parsed.initial_class)
            && title_indicates_embedded_terminal(&parsed.title)
        {
            class = WindowClass::Terminal;
        } else if !parsed.title.trim().is_empty() {
            class = WindowClass::TitledMultiSurface;
            let normalized_title = normalize_window_title_for_hash(&parsed.title);
            handle_hash = HASHER.hash_one((parsed.address.trim(), &parsed.class, normalized_title));
        }
    }
    Some(WindowRef { handle_hash, class })
}

/// Strip transient notification badges (e.g. `(3) Gmail`, `[1] Slack`) and
/// editor dirty markers (`● file.rs`, `* file.rs`) before hashing a multi-surface
/// window title, so background badge updates do not falsely trigger `FocusChanged`.
fn normalize_window_title_for_hash(title: &str) -> &str {
    let mut s = title.trim();
    loop {
        let prev = s;
        // Strip leading unread counts like "(1) " or "(99+) " or "[3] ".
        for (open, close) in [('(', ')'), ('[', ']')] {
            if let Some(rest) = s.strip_prefix(open)
                && let Some(end) = rest.find(close)
            {
                let badge = &rest[..end];
                if !badge.is_empty()
                    && badge.len() <= 5
                    && badge.bytes().all(|b| b.is_ascii_digit() || b == b'+')
                {
                    s = rest[end + 1..].trim_start();
                }
            }
        }
        // Strip leading dirty/activity markers commonly used by editors & browsers.
        for prefix in ["●", "•", "*", "🔴", "🔔"] {
            if let Some(rest) = s.strip_prefix(prefix) {
                s = rest.trim_start();
            }
        }
        if s == prev {
            break;
        }
    }
    loop {
        let prev = s;
        for suffix in ["●", "•", "*"] {
            if let Some(rest) = s.strip_suffix(suffix) {
                s = rest.trim_end();
            }
        }
        if s == prev {
            break;
        }
    }
    if s.is_empty() { title.trim() } else { s }
}

fn is_embedded_terminal_host(class: &str, initial_class: &str) -> bool {
    const IDE_HOSTS: &[&str] = &[
        "code",
        "code-oss",
        "codium",
        "vscodium",
        "cursor",
        "windsurf",
        "zed",
        "dev.zed.zed",
        "jetbrains-idea",
        "jetbrains-clion",
        "jetbrains-rustrover",
        "jetbrains-pycharm",
        "jetbrains-goland",
        "jetbrains-webstorm",
        "t3-code",
    ];
    let p = class.trim().to_ascii_lowercase();
    let f = initial_class.trim().to_ascii_lowercase();
    IDE_HOSTS.contains(&p.as_str()) || IDE_HOSTS.contains(&f.as_str())
}

fn is_browser_or_electron(class: &str) -> bool {
    // Hyprland reports both desktop IDs and short application classes.
    let name = class.rsplit('.').next().unwrap_or(class);
    [
        "chromium",
        "chrome",
        "google-chrome",
        "firefox",
        "brave",
        "brave-browser",
        "microsoft-edge",
        "msedge",
        "vivaldi",
        "opera",
        "librewolf",
        "waterfox",
        "zen",
        "zen-browser",
        "floorp",
        "epiphany",
        "qutebrowser",
        "electron",
        "t3code",
        "t3 code",
    ]
    .iter()
    .any(|id| {
        name == *id
            || name
                .strip_prefix(id)
                .is_some_and(|tail| tail.starts_with('-'))
    })
}

fn title_indicates_embedded_terminal(title: &str) -> bool {
    let lower = title.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    // Check explicit terminal panel markers without over-matching normal source files.
    lower.starts_with("terminal")
        || lower.contains("— terminal")
        || lower.contains("- terminal")
        || lower.contains("[terminal]")
        || lower.contains("(terminal)")
        || lower.contains("integrated terminal")
        || lower.contains(" - zsh")
        || lower.contains(" - bash")
        || lower.contains(" - fish")
        || lower.contains(" - tmux")
}

/// Classify a window as a known terminal or regular app from compositor class fields.
pub fn classify_window_class(class: &str, initial_class: &str) -> WindowClass {
    let primary = class.trim().to_ascii_lowercase();
    let fallback = initial_class.trim().to_ascii_lowercase();
    if primary.is_empty() && fallback.is_empty() {
        return WindowClass::Unknown;
    }
    if is_known_terminal_class(&primary) || is_known_terminal_class(&fallback) {
        WindowClass::Terminal
    } else if is_embedded_terminal_host(&primary, &fallback)
        || is_browser_or_electron(&primary)
        || is_browser_or_electron(&fallback)
    {
        WindowClass::MultiSurface
    } else {
        WindowClass::Regular
    }
}

fn is_known_terminal_class(app_class: &str) -> bool {
    const TERMINALS: &[&str] = &[
        "kitty",
        "alacritty",
        "foot",
        "footclient",
        "wezterm",
        "org.wezfurlong.wezterm",
        "ghostty",
        "com.mitchellh.ghostty",
        "konsole",
        "gnome-terminal",
        "gnome-terminal-server",
        "org.gnome.terminal",
        "xfce4-terminal",
        "xterm",
        "urxvt",
        "rxvt",
        "st",
        "st-256color",
        "rio",
        "contour",
        "tilix",
        "terminator",
        "warp",
        "dev.warp.warp",
    ];
    TERMINALS.contains(&app_class)
}

/// Classify `wl-paste --list-types` output for automatic quick-paste safety (PRD R07).
///
/// Only empty clipboards or strictly plain-text clipboards (plain text MIME types plus
/// harmless X11 selection metadata like `TARGETS`/`TIMESTAMP`) are classified as
/// `SafePlainText`. Rich multi-MIME sources (such as `text/plain` + `text/html`,
/// `chromium/x-web-custom-data`, or `text/x-vscode-editor-data`) and media/file
/// clipboards are classified as `NonText` so automatic quick-paste never overwrites
/// rich representations that cannot be restored with plain text.
pub fn classify_clipboard_mime_types(output: &str) -> ClipboardState {
    let types: Vec<String> = output
        .lines()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    if types.is_empty() {
        return ClipboardState::SafePlainText;
    }

    for lower in &types {
        if lower.starts_with("image/")
            || lower.starts_with("audio/")
            || lower.starts_with("video/")
            || matches!(
                lower.as_str(),
                "text/uri-list" | "x-special/gnome-copied-files"
            )
        {
            return ClipboardState::NonText;
        }
    }

    let has_plain = types.iter().any(|lower| is_plain_text_mime(lower));
    if !has_plain {
        return ClipboardState::Uncertain;
    }

    let all_plain_or_meta = types
        .iter()
        .all(|lower| is_plain_text_mime(lower) || is_harmless_x11_meta_mime(lower));
    if all_plain_or_meta {
        ClipboardState::SafePlainText
    } else {
        // Multi-MIME source (e.g. text/plain + text/html or custom editor data):
        // protect from automatic overwrite because plain-text restore would drop formats.
        ClipboardState::NonText
    }
}

fn is_plain_text_mime(lower: &str) -> bool {
    matches!(
        lower,
        "text/plain" | "text/plain;charset=utf-8" | "utf8_string" | "string" | "text"
    ) || lower.starts_with("text/plain;")
}

fn is_harmless_x11_meta_mime(lower: &str) -> bool {
    matches!(
        lower,
        "targets" | "timestamp" | "multiple" | "save_targets" | "compound_text"
    )
}

/// Return `true` when a multi-MIME clipboard contains plain text plus rich text /
/// editor formats (e.g. `text/html`, `chromium/x-web-custom-data`, `text/x-vscode-editor-data`)
/// and NO images, audio, video, or file lists — making it eligible for lossless
/// multi-MIME backup and restore.
pub fn is_restorable_rich_text_mime_types(output: &str) -> bool {
    let types: Vec<String> = output
        .lines()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    if types.is_empty() {
        return false;
    }
    for lower in &types {
        if lower.starts_with("image/")
            || lower.starts_with("audio/")
            || lower.starts_with("video/")
            || matches!(
                lower.as_str(),
                "text/uri-list" | "x-special/gnome-copied-files"
            )
        {
            return false;
        }
    }
    types.iter().any(|lower| is_plain_text_mime(lower))
        && !types
            .iter()
            .all(|lower| is_plain_text_mime(lower) || is_harmless_x11_meta_mime(lower))
}

/// Return `true` only when all MIME entries are strictly plain text (no `text/html`,
/// custom editor metadata, images, or files).
pub fn is_strictly_plain_text_mime_types(output: &str) -> bool {
    let types: Vec<String> = output
        .lines()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    if types.is_empty() {
        return false;
    }
    types.iter().any(|lower| is_plain_text_mime(lower))
        && types
            .iter()
            .all(|lower| is_plain_text_mime(lower) || is_harmless_x11_meta_mime(lower))
}

fn compute_clipboard_fingerprint<O: WaylandOps>(ops: &O) -> Result<Option<u64>, DeliveryError> {
    let types = ops.list_clipboard_types()?;
    let trimmed_types = types.trim();
    if trimmed_types.is_empty() {
        return Ok(None);
    }
    let mut hash = fnv1a_64(trimmed_types.as_bytes());
    if classify_clipboard_mime_types(trimmed_types) == ClipboardState::SafePlainText {
        let plain = ops.read_plain_clipboard()?;
        if let Some(text) = plain {
            hash ^= 0x9e37_79b9_7f4a_7c15;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3) ^ fnv1a_64(text.as_bytes());
        }
    }
    Ok(Some(hash))
}

fn is_wl_paste_empty_stderr(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("nothing is copied") || lower.contains("no selection")
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3u64);
    }
    hash
}

enum RestorePayload {
    None,
    Clear,
    Plain(String),
    MultiMime(Vec<(String, Vec<u8>)>),
}

/// Execute single-shot paste with plain-text & lossless rich-text clipboard protection.
fn execute_single_paste<O: WaylandOps>(
    ops: &O,
    text: &str,
    pre_paste_delay: Duration,
    restore_delay: Duration,
    allow_overwrite_non_text: bool,
) -> DeliveryOutcome {
    let types = match ops.list_clipboard_types() {
        Ok(t) => t,
        Err(_) => {
            if allow_overwrite_non_text {
                String::new()
            } else {
                return DeliveryOutcome::NotSent(NotSentReason::ClipboardUncertain);
            }
        }
    };
    let clip_state = classify_clipboard_mime_types(&types);
    let was_empty_or_strictly_plain =
        types.trim().is_empty() || is_strictly_plain_text_mime_types(&types);
    let restore_payload = match clip_state {
        ClipboardState::SafePlainText if !was_empty_or_strictly_plain => RestorePayload::None,
        ClipboardState::SafePlainText if types.trim().is_empty() => RestorePayload::Clear,
        ClipboardState::SafePlainText => match ops.read_plain_clipboard() {
            Ok(Some(prev)) => RestorePayload::Plain(prev),
            Ok(None) => RestorePayload::Clear,
            Err(_) if allow_overwrite_non_text => RestorePayload::None,
            Err(_) => return DeliveryOutcome::NotSent(NotSentReason::ClipboardUncertain),
        },
        ClipboardState::NonText
            if !allow_overwrite_non_text
                && ops.supports_rich_clipboard_restore()
                && is_restorable_rich_text_mime_types(&types) =>
        {
            match ops.snapshot_rich_clipboard(&types) {
                Some(entries) if !entries.is_empty() => RestorePayload::MultiMime(entries),
                _ => return DeliveryOutcome::NotSent(NotSentReason::NonTextClipboard),
            }
        }
        ClipboardState::NonText if allow_overwrite_non_text => RestorePayload::None,
        ClipboardState::Uncertain if allow_overwrite_non_text => RestorePayload::None,
        ClipboardState::NonText => {
            return DeliveryOutcome::NotSent(NotSentReason::NonTextClipboard);
        }
        ClipboardState::Uncertain => {
            return DeliveryOutcome::NotSent(NotSentReason::ClipboardUncertain);
        }
    };

    if ops.write_clipboard(text).is_err() {
        return DeliveryOutcome::NotSent(NotSentReason::ClipboardUncertain);
    }

    if !pre_paste_delay.is_zero() {
        thread::sleep(pre_paste_delay);
    }

    let trigger_res = ops.trigger_ctrl_v();
    match trigger_res {
        Ok(()) => {
            if !matches!(restore_payload, RestorePayload::None) {
                if !restore_delay.is_zero() {
                    thread::sleep(restore_delay);
                }
                restore_if_unchanged(ops, text, &restore_payload);
            }
            // A simulated keystroke can never confirm target insertion.
            DeliveryOutcome::Dispatched
        }
        Err(PasteTriggerError::Unavailable | PasteTriggerError::SpawnFailed) => {
            if !matches!(restore_payload, RestorePayload::None) {
                restore_if_unchanged(ops, text, &restore_payload);
            }
            DeliveryOutcome::NotSent(NotSentReason::UncertainTarget)
        }
        Err(PasteTriggerError::FailedAfterSpawn) => {
            // Uncertain whether Ctrl+v was emitted; do NOT retry or silently switch backend.
            DeliveryOutcome::Unknown(UnknownReason::BackendError)
        }
    }
}

/// Restore previous clipboard ONLY when the clipboard still holds strictly
/// plain text equal to `written_text`. Never overwrites newer user copies.
fn restore_if_unchanged<O: WaylandOps>(ops: &O, written_text: &str, payload: &RestorePayload) {
    let Ok(cur_types) = ops.list_clipboard_types() else {
        return;
    };
    if !cur_types.trim().is_empty() && !is_strictly_plain_text_mime_types(&cur_types) {
        return;
    }
    let Ok(Some(current)) = ops.read_plain_clipboard() else {
        return;
    };
    if current != written_text {
        return;
    }
    match payload {
        RestorePayload::None => {}
        RestorePayload::Clear => {
            let _ = ops.clear_clipboard();
        }
        RestorePayload::Plain(prev) => {
            let _ = ops.write_clipboard(prev);
        }
        RestorePayload::MultiMime(entries) => {
            let _ = ops.restore_multi_mime_clipboard(entries);
        }
    }
}

/// Live Linux Wayland + Hyprland delivery backend using `hyprctl`, `wl-copy`, `wl-paste`, and optional `wtype`.
pub struct WaylandDeliveryBackend {
    pre_paste_delay: Duration,
    restore_delay: Duration,
}

impl Default for WaylandDeliveryBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl WaylandDeliveryBackend {
    pub fn new() -> Self {
        Self {
            pre_paste_delay: Duration::from_millis(DEFAULT_PRE_PASTE_DELAY_MS),
            restore_delay: Duration::from_millis(DEFAULT_RESTORE_DELAY_MS),
        }
    }

    pub fn with_restore_delay(restore_delay: Duration) -> Self {
        Self {
            pre_paste_delay: Duration::from_millis(DEFAULT_PRE_PASTE_DELAY_MS),
            restore_delay,
        }
    }
}

impl WaylandOps for WaylandDeliveryBackend {
    fn list_clipboard_types(&self) -> Result<String, DeliveryError> {
        if !command_in_path("wl-paste") {
            return Err(DeliveryError::ToolUnavailable { tool: "wl-paste" });
        }
        // Strictly omit `--primary` so PRIMARY selection is never touched.
        let out = Command::new("wl-paste")
            .arg("--list-types")
            .stdin(Stdio::null())
            .output()
            .map_err(|e| DeliveryError::ClipboardReadFailed {
                reason: e.to_string(),
            })?;
        // wl-paste exits non-zero with "Nothing is copied" on stderr when empty.
        // Any other error (e.g. broken Wayland connection) MUST stay Uncertain.
        if !out.status.success() {
            let stderr_text = String::from_utf8_lossy(&out.stderr);
            if is_wl_paste_empty_stderr(&stderr_text) {
                return Ok(String::new());
            }
            return Err(DeliveryError::ClipboardReadFailed {
                reason: format!("wl-paste exited with status {}", out.status),
            });
        }
        String::from_utf8(out.stdout).map_err(|_| DeliveryError::ClipboardReadFailed {
            reason: "wl-paste --list-types returned non-UTF-8 output".to_owned(),
        })
    }

    fn read_plain_clipboard(&self) -> Result<Option<String>, DeliveryError> {
        if !command_in_path("wl-paste") {
            return Err(DeliveryError::ToolUnavailable { tool: "wl-paste" });
        }
        // Strictly omit `--primary`.
        let out = Command::new("wl-paste")
            .args(["--no-newline", "--type", "text/plain"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .map_err(|e| DeliveryError::ClipboardReadFailed {
                reason: e.to_string(),
            })?;
        if !out.status.success() {
            return Ok(None);
        }
        let text =
            String::from_utf8(out.stdout).map_err(|_| DeliveryError::ClipboardReadFailed {
                reason: "clipboard text is not valid UTF-8".to_owned(),
            })?;
        Ok(Some(text))
    }

    fn write_clipboard(&self, text: &str) -> Result<(), DeliveryError> {
        if !command_in_path("wl-copy") {
            return Err(DeliveryError::ToolUnavailable { tool: "wl-copy" });
        }
        // Strictly omit `--primary`.
        let mut child = Command::new("wl-copy")
            .args(["--type", "text/plain;charset=utf-8"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| DeliveryError::ClipboardWriteFailed {
                reason: e.to_string(),
            })?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(text.as_bytes())
                .map_err(|e| DeliveryError::ClipboardWriteFailed {
                    reason: e.to_string(),
                })?;
        }
        let status = child
            .wait()
            .map_err(|e| DeliveryError::ClipboardWriteFailed {
                reason: e.to_string(),
            })?;
        if !status.success() {
            return Err(DeliveryError::ClipboardWriteFailed {
                reason: format!("wl-copy exited with status {status}"),
            });
        }
        Ok(())
    }

    fn clear_clipboard(&self) -> Result<(), DeliveryError> {
        if !command_in_path("wl-copy") {
            return Err(DeliveryError::ToolUnavailable { tool: "wl-copy" });
        }
        let status = Command::new("wl-copy")
            .arg("--clear")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| DeliveryError::ClipboardWriteFailed {
                reason: e.to_string(),
            })?;
        if !status.success() {
            return Err(DeliveryError::ClipboardWriteFailed {
                reason: format!("wl-copy --clear exited with status {status}"),
            });
        }
        Ok(())
    }

    fn trigger_ctrl_v(&self) -> Result<(), PasteTriggerError> {
        // Prefer native Hyprland Lua shortcut dispatch when running inside Hyprland
        // (avoids requiring `wtype` while sending ONLY Ctrl+V, never Return).
        let in_hyprland =
            std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some_and(|v| !v.is_empty());
        if in_hyprland && command_in_path("hyprctl") {
            let out = Command::new("hyprctl")
                .args([
                    "eval",
                    r#"hl.dispatch(hl.dsp.send_shortcut({ mods = "CTRL", key = "v" }))"#,
                ])
                .stdin(Stdio::null())
                .output()
                .map_err(|_| PasteTriggerError::SpawnFailed)?;
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            return if hyprctl_eval_succeeded(out.status.success(), &stdout, &stderr) {
                Ok(())
            } else {
                // Uncertain whether shortcut fired; do NOT retry or silently switch backends.
                Err(PasteTriggerError::FailedAfterSpawn)
            };
        }

        if !command_in_path("wtype") {
            return Err(PasteTriggerError::Unavailable);
        }
        // Send ONLY Ctrl+V; never emit Return / Enter.
        let mut child = Command::new("wtype")
            .args(["-M", "ctrl", "-k", "v", "-m", "ctrl"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| PasteTriggerError::SpawnFailed)?;
        let status = child
            .wait()
            .map_err(|_| PasteTriggerError::FailedAfterSpawn)?;
        if status.success() {
            Ok(())
        } else {
            Err(PasteTriggerError::FailedAfterSpawn)
        }
    }

    fn active_window_json(&self) -> Option<String> {
        if !command_in_path("hyprctl") {
            return None;
        }
        let out = Command::new("hyprctl")
            .args(["activewindow", "-j"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8(out.stdout).ok()
    }

    fn capabilities(&self) -> DeliveryCapabilities {
        let wayland_display = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
        let hyprctl_available = command_in_path("hyprctl");
        let wl_copy_available = command_in_path("wl-copy");
        let wl_paste_available = command_in_path("wl-paste");
        let wtype_available = command_in_path("wtype");
        let layer_shell_available = detect_gtk4_layer_shell();
        let quick_paste_ready = wayland_display
            && wl_copy_available
            && wl_paste_available
            && (hyprctl_available || wtype_available);

        DeliveryCapabilities {
            wayland_display,
            hyprctl_available,
            wl_copy_available,
            wl_paste_available,
            wtype_available,
            layer_shell_available,
            quick_paste_ready,
        }
    }

    fn supports_rich_clipboard_restore(&self) -> bool {
        cfg!(target_os = "linux") && command_in_path("wl-paste")
    }

    fn snapshot_rich_clipboard(&self, types: &str) -> Option<Vec<(String, Vec<u8>)>> {
        if !command_in_path("wl-paste") {
            return None;
        }
        let mut seen = Vec::<String>::new();
        for raw_line in types.lines() {
            let mime = raw_line.trim();
            let lower = mime.to_ascii_lowercase();
            if mime.is_empty()
                || is_harmless_x11_meta_mime(&lower)
                || seen.iter().any(|s| s.eq_ignore_ascii_case(mime))
            {
                continue;
            }
            seen.push(mime.to_owned());
            if seen.len() > MAX_RICH_CLIPBOARD_MIMES {
                return None;
            }
        }
        if seen.is_empty() {
            return None;
        }
        let mut total_bytes = 0usize;
        let mut entries = Vec::with_capacity(seen.len());
        for mime in seen {
            let out = Command::new("wl-paste")
                .args(["--no-newline", "--type", &mime])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output()
                .ok()?;
            if !out.status.success() {
                continue;
            }
            total_bytes = total_bytes.saturating_add(out.stdout.len());
            if total_bytes > MAX_RICH_CLIPBOARD_BYTES {
                return None;
            }
            entries.push((mime, out.stdout));
        }
        if entries.is_empty() {
            None
        } else {
            Some(entries)
        }
    }

    #[cfg(target_os = "linux")]
    fn restore_multi_mime_clipboard(
        &self,
        entries: &[(String, Vec<u8>)],
    ) -> Result<(), DeliveryError> {
        use wl_clipboard_rs::copy::{ClipboardType, MimeSource, MimeType, Options, Source};
        let sources: Vec<MimeSource> = entries
            .iter()
            .map(|(mime, data)| MimeSource {
                source: Source::Bytes(data.clone().into_boxed_slice()),
                mime_type: MimeType::Specific(mime.clone()),
            })
            .collect();
        let mut opts = Options::new();
        // Strictly Regular clipboard — NEVER touch PRIMARY selection.
        opts.clipboard(ClipboardType::Regular);
        opts.copy_multi(sources)
            .map_err(|e| DeliveryError::ClipboardWriteFailed {
                reason: format!("wl-clipboard-rs multi-MIME restore failed: {e}"),
            })
    }
}

impl DeliveryBackend for WaylandDeliveryBackend {
    fn probe_capabilities(&self) -> DeliveryCapabilities {
        self.capabilities()
    }

    fn capture_window_ref(&self) -> Option<WindowRef> {
        let json = self.active_window_json()?;
        parse_hyprctl_active_window(&json)
    }

    fn evaluate_preconditions(
        &self,
        quick_paste_enabled: bool,
        window_level_paste: bool,
        start_window: Option<&WindowRef>,
    ) -> DeliveryPlan {
        let current = self.capture_window_ref();
        let target_trust =
            target_trust_with_policy(start_window, current.as_ref(), window_level_paste);
        let clipboard_state = match self.list_clipboard_types() {
            Ok(types) => {
                let raw = classify_clipboard_mime_types(&types);
                if raw == ClipboardState::NonText
                    && self.supports_rich_clipboard_restore()
                    && is_restorable_rich_text_mime_types(&types)
                {
                    ClipboardState::SafePlainText
                } else {
                    raw
                }
            }
            Err(_) => ClipboardState::Uncertain,
        };
        DeliveryPlan {
            quick_paste_enabled,
            target_trust,
            clipboard_state,
            sensitive: false,
        }
    }

    fn copy_to_clipboard(&self, text: &str) -> Result<(), DeliveryError> {
        self.write_clipboard(text)
    }

    fn attempt_single_paste(&self, text: &str) -> DeliveryOutcome {
        execute_single_paste(self, text, self.pre_paste_delay, self.restore_delay, false)
    }

    fn attempt_explicit_paste(&self, text: &str) -> DeliveryOutcome {
        execute_single_paste(self, text, self.pre_paste_delay, self.restore_delay, true)
    }

    fn read_primary_selection(&self) -> PrimarySelection {
        if !command_in_path("wl-paste") {
            return PrimarySelection::Unavailable;
        }
        // Strictly read-only: NEVER write to `PRIMARY`.
        let Ok(out) = Command::new("wl-paste")
            .args(["--primary", "--no-newline"])
            .stdin(Stdio::null())
            .output()
        else {
            return PrimarySelection::Unavailable;
        };
        classify_wl_paste_primary_output(out.status.success(), &out.stdout, &out.stderr)
    }

    fn read_plain_clipboard_text(&self) -> Option<String> {
        let types = self.list_clipboard_types().ok()?;
        if types.trim().is_empty()
            || classify_clipboard_mime_types(&types) != ClipboardState::SafePlainText
        {
            return None;
        }
        self.read_plain_clipboard().ok().flatten()
    }

    fn clipboard_fingerprint(&self) -> Result<Option<u64>, DeliveryError> {
        compute_clipboard_fingerprint(self)
    }
}

const MAX_SELECTION_CHARS: usize = 8_000;

fn filter_selection_text(text: String) -> PrimarySelection {
    if text.trim().is_empty() {
        PrimarySelection::Empty
    } else if text.chars().count() > MAX_SELECTION_CHARS {
        PrimarySelection::Unavailable
    } else {
        PrimarySelection::Selected(text)
    }
}

/// Classify `wl-paste --primary --no-newline` output into [`PrimarySelection`].
///
/// Only explicit empty-selection stderr (matching [`is_wl_paste_empty_stderr`]) or
/// blank UTF-8 stdout is reported as [`PrimarySelection::Empty`]; any other error,
/// non-UTF-8 data, or oversized selection is [`PrimarySelection::Unavailable`].
pub fn classify_wl_paste_primary_output(
    exit_ok: bool,
    stdout: &[u8],
    stderr: &[u8],
) -> PrimarySelection {
    if !exit_ok {
        let stderr_text = String::from_utf8_lossy(stderr);
        return if is_wl_paste_empty_stderr(&stderr_text) {
            PrimarySelection::Empty
        } else {
            PrimarySelection::Unavailable
        };
    }
    let Ok(text) = std::str::from_utf8(stdout) else {
        return PrimarySelection::Unavailable;
    };
    filter_selection_text(text.to_owned())
}

/// Determine whether a `hyprctl eval` invocation succeeded cleanly.
pub fn hyprctl_eval_succeeded(exit_ok: bool, stdout: &str, stderr: &str) -> bool {
    if !exit_ok {
        return false;
    }
    let out_l = stdout.to_ascii_lowercase();
    let err_l = stderr.to_ascii_lowercase();
    !(out_l.contains("error:")
        || out_l.contains("warning:")
        || err_l.contains("error:")
        || err_l.contains("warning:"))
}

fn command_in_path(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|dir| {
        let candidate = dir.join(name);
        candidate.is_file() && is_executable(&candidate)
    })
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(_path: &Path) -> bool {
    true
}

fn detect_gtk4_layer_shell() -> bool {
    const LIB_DIRS: &[&str] = &[
        "/usr/lib",
        "/usr/lib64",
        "/usr/local/lib",
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
    ];
    for dir in LIB_DIRS {
        let p = Path::new(dir);
        if p.join("libgtk4-layer-shell.so.0").exists() || p.join("libgtk4-layer-shell.so").exists()
        {
            return true;
        }
    }
    if let Ok(out) = Command::new("pkg-config")
        .args(["--exists", "gtk4-layer-shell-0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        return out.success();
    }
    false
}

/// Offline fake delivery backend for deterministic state/delivery tests.
#[derive(Clone)]
pub struct FakeDeliveryBackend {
    inner: Arc<Mutex<FakeDeliveryState>>,
}

struct FakeDeliveryState {
    capabilities: DeliveryCapabilities,
    active_window_json: Option<String>,
    mime_types: Result<String, DeliveryError>,
    clipboard_text: Option<String>,
    primary_selection: PrimarySelection,
    /// Optional newer text injected right after `trigger_ctrl_v` to simulate
    /// a user copying new text during processing/paste.
    concurrent_user_copy: Option<String>,
    paste_trigger_result: Result<(), PasteTriggerError>,
    primary_touched: bool,
    paste_count: usize,
    written_history: Vec<String>,
}

impl fmt::Debug for FakeDeliveryBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Ok(st) = self.inner.lock() {
            f.debug_struct("FakeDeliveryBackend")
                .field("paste_count", &st.paste_count)
                .field("primary_touched", &st.primary_touched)
                .field("written_count", &st.written_history.len())
                .finish()
        } else {
            f.write_str("FakeDeliveryBackend(<locked>)")
        }
    }
}

impl Default for FakeDeliveryBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDeliveryBackend {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(FakeDeliveryState {
                capabilities: DeliveryCapabilities {
                    wayland_display: true,
                    hyprctl_available: true,
                    wl_copy_available: true,
                    wl_paste_available: true,
                    wtype_available: true,
                    layer_shell_available: false,
                    quick_paste_ready: true,
                },
                active_window_json: Some(
                    r#"{"address":"0x1234","class":"editor","title":"PRIVATE_TITLE"}"#.to_owned(),
                ),
                mime_types: Ok("text/plain;charset=utf-8\n".to_owned()),
                clipboard_text: Some("original-clipboard".to_owned()),
                primary_selection: PrimarySelection::Empty,
                concurrent_user_copy: None,
                paste_trigger_result: Ok(()),
                primary_touched: false,
                paste_count: 0,
                written_history: Vec::new(),
            })),
        }
    }

    pub fn set_active_window_json(&self, json: Option<String>) {
        self.inner.lock().unwrap().active_window_json = json;
    }

    pub fn set_mime_types(&self, mime_types: Result<String, DeliveryError>) {
        self.inner.lock().unwrap().mime_types = mime_types;
    }

    pub fn set_clipboard_text(&self, text: Option<String>) {
        self.inner.lock().unwrap().clipboard_text = text;
    }

    pub fn set_primary_selection(&self, text: Option<&str>) {
        self.inner.lock().unwrap().primary_selection = match text {
            Some(t) => PrimarySelection::Selected(t.to_owned()),
            None => PrimarySelection::Empty,
        };
    }

    pub fn set_primary_selection_state(&self, state: PrimarySelection) {
        self.inner.lock().unwrap().primary_selection = state;
    }

    pub fn set_concurrent_user_copy(&self, text: Option<String>) {
        self.inner.lock().unwrap().concurrent_user_copy = text;
    }

    pub fn set_wtype_available(&self, available: bool) {
        let mut st = self.inner.lock().unwrap();
        st.capabilities.wtype_available = available;
        st.capabilities.quick_paste_ready = available;
        st.paste_trigger_result = if available {
            Ok(())
        } else {
            Err(PasteTriggerError::Unavailable)
        };
    }

    pub fn set_paste_failed_after_spawn(&self) {
        self.inner.lock().unwrap().paste_trigger_result = Err(PasteTriggerError::FailedAfterSpawn);
    }

    pub fn clipboard_text(&self) -> Option<String> {
        self.inner.lock().unwrap().clipboard_text.clone()
    }

    pub fn paste_count(&self) -> usize {
        self.inner.lock().unwrap().paste_count
    }

    pub fn primary_touched(&self) -> bool {
        self.inner.lock().unwrap().primary_touched
    }
}

impl WaylandOps for FakeDeliveryBackend {
    fn list_clipboard_types(&self) -> Result<String, DeliveryError> {
        self.inner.lock().unwrap().mime_types.clone()
    }

    fn read_plain_clipboard(&self) -> Result<Option<String>, DeliveryError> {
        Ok(self.inner.lock().unwrap().clipboard_text.clone())
    }

    fn write_clipboard(&self, text: &str) -> Result<(), DeliveryError> {
        let mut st = self.inner.lock().unwrap();
        st.clipboard_text = Some(text.to_owned());
        st.written_history.push(text.to_owned());
        Ok(())
    }

    fn clear_clipboard(&self) -> Result<(), DeliveryError> {
        self.inner.lock().unwrap().clipboard_text = None;
        Ok(())
    }

    fn trigger_ctrl_v(&self) -> Result<(), PasteTriggerError> {
        let mut st = self.inner.lock().unwrap();
        st.paste_count += 1;
        if let Some(newer) = st.concurrent_user_copy.take() {
            st.clipboard_text = Some(newer);
        }
        st.paste_trigger_result
    }

    fn active_window_json(&self) -> Option<String> {
        self.inner.lock().unwrap().active_window_json.clone()
    }

    fn capabilities(&self) -> DeliveryCapabilities {
        self.inner.lock().unwrap().capabilities.clone()
    }
}

impl DeliveryBackend for FakeDeliveryBackend {
    fn probe_capabilities(&self) -> DeliveryCapabilities {
        self.capabilities()
    }

    fn capture_window_ref(&self) -> Option<WindowRef> {
        let json = self.active_window_json()?;
        parse_hyprctl_active_window(&json)
    }

    fn evaluate_preconditions(
        &self,
        quick_paste_enabled: bool,
        window_level_paste: bool,
        start_window: Option<&WindowRef>,
    ) -> DeliveryPlan {
        let current = self.capture_window_ref();
        let target_trust =
            target_trust_with_policy(start_window, current.as_ref(), window_level_paste);
        let clipboard_state = match self.list_clipboard_types() {
            Ok(types) => {
                let raw = classify_clipboard_mime_types(&types);
                if raw == ClipboardState::NonText
                    && self.supports_rich_clipboard_restore()
                    && is_restorable_rich_text_mime_types(&types)
                {
                    ClipboardState::SafePlainText
                } else {
                    raw
                }
            }
            Err(_) => ClipboardState::Uncertain,
        };
        DeliveryPlan {
            quick_paste_enabled,
            target_trust,
            clipboard_state,
            sensitive: false,
        }
    }

    fn copy_to_clipboard(&self, text: &str) -> Result<(), DeliveryError> {
        self.write_clipboard(text)
    }

    fn attempt_single_paste(&self, text: &str) -> DeliveryOutcome {
        execute_single_paste(self, text, Duration::ZERO, Duration::ZERO, false)
    }

    fn attempt_explicit_paste(&self, text: &str) -> DeliveryOutcome {
        execute_single_paste(self, text, Duration::ZERO, Duration::ZERO, true)
    }

    fn read_primary_selection(&self) -> PrimarySelection {
        match self.inner.lock().unwrap().primary_selection.clone() {
            PrimarySelection::Selected(text) => filter_selection_text(text),
            PrimarySelection::Empty => PrimarySelection::Empty,
            PrimarySelection::Unavailable => PrimarySelection::Unavailable,
        }
    }

    fn read_plain_clipboard_text(&self) -> Option<String> {
        let types = self.list_clipboard_types().ok()?;
        if types.trim().is_empty()
            || classify_clipboard_mime_types(&types) != ClipboardState::SafePlainText
        {
            return None;
        }
        self.read_plain_clipboard().ok().flatten()
    }

    fn clipboard_fingerprint(&self) -> Result<Option<u64>, DeliveryError> {
        compute_clipboard_fingerprint(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_terminals_and_never_exposes_window_titles() {
        let json = r#"{"address":"0xabc","class":"kitty","initialClass":"kitty","title":"SECRET_WINDOW_TITLE"}"#;
        let win = parse_hyprctl_active_window(json).expect("valid window");
        assert_eq!(win.class, WindowClass::Terminal);
        assert!(!format!("{win:?}").contains("SECRET_WINDOW_TITLE"));

        let plan = evaluate_target_trust(Some(&win), Some(&win));
        assert_eq!(plan, TargetTrust::Terminal);
    }

    #[test]
    fn ambiguous_windows_cannot_establish_field_identity() {
        for host in [
            "Chromium",
            "org.mozilla.firefox",
            "google-chrome-stable",
            "code",
            "t3-code",
            "Electron",
        ] {
            let win = WindowRef {
                handle_hash: 1,
                class: classify_window_class("custom", host),
            };
            assert_eq!(
                evaluate_target_trust(Some(&win), Some(&win)),
                TargetTrust::Uncertain,
                "{host}"
            );
        }
    }

    #[test]
    fn detects_focus_change_between_regular_windows() {
        let start = parse_hyprctl_active_window(r#"{"address":"0x111","class":"editor"}"#).unwrap();
        let other = parse_hyprctl_active_window(r#"{"address":"0x222","class":"editor"}"#).unwrap();
        assert_eq!(
            evaluate_target_trust(Some(&start), Some(&start)),
            TargetTrust::TrustedRegular
        );
        assert_eq!(
            evaluate_target_trust(Some(&start), Some(&other)),
            TargetTrust::FocusChanged
        );
        assert_eq!(
            evaluate_target_trust(Some(&start), None),
            TargetTrust::Uncertain
        );
    }

    #[test]
    fn classifies_non_text_multi_mime_and_plain_clipboard_mime_types() {
        assert_eq!(
            classify_clipboard_mime_types("image/png\ntext/plain"),
            ClipboardState::NonText
        );
        // Multi-MIME rich text (text/plain + text/html or custom editor metadata) MUST be
        // protected as NonText so automatic quick-paste never destroys rich formats.
        assert_eq!(
            classify_clipboard_mime_types(
                "text/plain;charset=utf-8\ntext/html\nchromium/x-web-custom-data\ntext/x-vscode-editor-data\nTARGETS\nTIMESTAMP"
            ),
            ClipboardState::NonText
        );
        assert_eq!(
            classify_clipboard_mime_types("text/uri-list"),
            ClipboardState::NonText
        );
        // Strictly plain text plus harmless X11 selection metadata stays SafePlainText.
        assert_eq!(
            classify_clipboard_mime_types(
                "text/plain;charset=utf-8\nUTF8_STRING\nTARGETS\nTIMESTAMP"
            ),
            ClipboardState::SafePlainText
        );
        assert_eq!(
            classify_clipboard_mime_types(""),
            ClipboardState::SafePlainText
        );
        assert_eq!(
            classify_clipboard_mime_types("x-custom/opaque"),
            ClipboardState::Uncertain
        );
    }

    #[test]
    fn explicit_paste_allows_overwriting_non_text_clipboard_without_restore() {
        let backend = FakeDeliveryBackend::new();
        backend.set_mime_types(Ok("image/png\n".to_owned()));
        // Auto-paste must still protect the screenshot.
        assert_eq!(
            backend.attempt_single_paste("dictated"),
            DeliveryOutcome::NotSent(NotSentReason::NonTextClipboard)
        );
        assert_eq!(backend.paste_count(), 0);

        // Explicit user paste proceeds once and skips restoring the non-text clipboard.
        assert_eq!(
            backend.attempt_explicit_paste("dictated"),
            DeliveryOutcome::Dispatched
        );
        assert_eq!(backend.paste_count(), 1);
        assert_eq!(backend.clipboard_text().as_deref(), Some("dictated"));
    }

    #[test]
    fn single_paste_restores_unchanged_plain_clipboard_and_preserves_newer_copy() {
        let backend = FakeDeliveryBackend::new();
        assert_eq!(
            backend.attempt_single_paste("dictated"),
            DeliveryOutcome::Dispatched
        );
        assert_eq!(backend.paste_count(), 1);
        assert!(!backend.primary_touched());
        assert_eq!(
            backend.clipboard_text().as_deref(),
            Some("original-clipboard"),
            "unchanged clipboard should be restored"
        );

        // User copies newer text during paste -> must NOT be overwritten!
        backend.set_clipboard_text(Some("before-paste".to_owned()));
        backend.set_concurrent_user_copy(Some("user-newer-copy".to_owned()));
        assert_eq!(
            backend.attempt_single_paste("dictated-2"),
            DeliveryOutcome::Dispatched
        );
        assert_eq!(
            backend.clipboard_text().as_deref(),
            Some("user-newer-copy"),
            "newer copy must never be overwritten"
        );
    }

    #[test]
    fn non_text_clipboard_and_missing_wtype_return_not_sent() {
        let backend = FakeDeliveryBackend::new();
        backend.set_mime_types(Ok("image/png\n".to_owned()));
        assert_eq!(
            backend.attempt_single_paste("dictated"),
            DeliveryOutcome::NotSent(NotSentReason::NonTextClipboard)
        );
        assert_eq!(backend.paste_count(), 0);

        let backend2 = FakeDeliveryBackend::new();
        backend2.set_wtype_available(false);
        assert_eq!(
            backend2.attempt_single_paste("dictated"),
            DeliveryOutcome::NotSent(NotSentReason::UncertainTarget)
        );
        assert_eq!(
            backend2.clipboard_text().as_deref(),
            Some("original-clipboard")
        );
    }

    #[test]
    fn failure_after_spawn_returns_unknown_without_retry() {
        let backend = FakeDeliveryBackend::new();
        backend.set_paste_failed_after_spawn();
        assert_eq!(
            backend.attempt_single_paste("dictated"),
            DeliveryOutcome::Unknown(UnknownReason::BackendError)
        );
        assert_eq!(backend.paste_count(), 1);
    }

    #[test]
    fn hyprctl_eval_detects_error_and_warning_outputs() {
        assert!(hyprctl_eval_succeeded(true, "ok\n", ""));
        assert!(hyprctl_eval_succeeded(true, "", ""));
        assert!(!hyprctl_eval_succeeded(false, "ok", ""));
        assert!(!hyprctl_eval_succeeded(
            true,
            "error: unknown dispatcher\n",
            ""
        ));
        assert!(!hyprctl_eval_succeeded(
            true,
            "",
            "warning: shortcut ignored"
        ));
    }

    #[test]
    fn auto_paste_protects_multi_mime_clipboard_while_explicit_paste_skips_degraded_restore() {
        let backend = FakeDeliveryBackend::new();
        backend.set_mime_types(Ok("text/plain;charset=utf-8\ntext/html\n".to_owned()));
        backend.set_clipboard_text(Some("rich-origin".to_owned()));

        // Automatic quick-paste MUST NOT overwrite a multi-MIME (`text/plain` + `text/html`) clipboard.
        assert_eq!(
            backend.attempt_single_paste("dictated"),
            DeliveryOutcome::NotSent(NotSentReason::NonTextClipboard)
        );
        assert_eq!(backend.paste_count(), 0);
        assert_eq!(backend.clipboard_text().as_deref(), Some("rich-origin"));
        assert!(!is_strictly_plain_text_mime_types(
            "text/plain;charset=utf-8\ntext/html\n"
        ));
        assert!(is_strictly_plain_text_mime_types(
            "text/plain;charset=utf-8\nutf8_string\nTARGETS\n"
        ));

        // Explicit user-initiated paste may proceed once and must NOT try to restore rich HTML as plain text.
        assert_eq!(
            backend.attempt_explicit_paste("dictated"),
            DeliveryOutcome::Dispatched
        );
        assert_eq!(backend.paste_count(), 1);
        assert_eq!(backend.clipboard_text().as_deref(), Some("dictated"));
    }

    #[test]
    fn detects_embedded_terminal_in_ide_without_retaining_title() {
        let editor = parse_hyprctl_active_window(
            r#"{"address":"0x111","class":"code","title":"main.rs - miaotype - Visual Studio Code"}"#,
        )
        .unwrap();
        assert_eq!(editor.class, WindowClass::TitledMultiSurface);

        let embedded = parse_hyprctl_active_window(
            r#"{"address":"0x111","class":"code","title":"miaotype — Terminal - zsh"}"#,
        )
        .unwrap();
        assert_eq!(embedded.class, WindowClass::Terminal);
        assert!(!format!("{embedded:?}").contains("miaotype"));
        assert_eq!(
            evaluate_target_trust(Some(&editor), Some(&embedded)),
            TargetTrust::Terminal
        );
    }

    #[test]
    fn clipboard_fingerprint_detects_new_copy_and_read_failure() {
        let backend = FakeDeliveryBackend::new();
        let fp1 = backend.clipboard_fingerprint().unwrap();
        backend.set_clipboard_text(Some("copied-during-processing".to_owned()));
        let fp2 = backend.clipboard_fingerprint().unwrap();
        assert_ne!(fp1, fp2);

        backend.set_mime_types(Err(DeliveryError::ClipboardReadFailed {
            reason: "wayland disconnect".to_owned(),
        }));
        assert!(backend.clipboard_fingerprint().is_err());
        assert_eq!(
            backend.attempt_single_paste("dictated"),
            DeliveryOutcome::NotSent(NotSentReason::ClipboardUncertain)
        );
        assert_eq!(backend.paste_count(), 0);
    }

    #[test]
    fn primary_selection_distinguishes_selected_empty_and_unavailable() {
        assert_eq!(
            classify_wl_paste_primary_output(true, b"hello world", b""),
            PrimarySelection::Selected("hello world".to_owned())
        );
        assert_eq!(
            classify_wl_paste_primary_output(true, b"   \n", b""),
            PrimarySelection::Empty
        );
        assert_eq!(
            classify_wl_paste_primary_output(false, b"", b"Nothing is copied\n"),
            PrimarySelection::Empty
        );
        assert_eq!(
            classify_wl_paste_primary_output(false, b"", b"wl-paste: connection reset"),
            PrimarySelection::Unavailable
        );
        assert_eq!(
            classify_wl_paste_primary_output(true, &[0xff, 0xfe], b""),
            PrimarySelection::Unavailable
        );
        let oversized = "a".repeat(MAX_SELECTION_CHARS + 1);
        assert_eq!(
            classify_wl_paste_primary_output(true, oversized.as_bytes(), b""),
            PrimarySelection::Unavailable
        );
    }

    #[test]
    fn browser_tab_titled_terminal_is_not_misclassified_as_terminal() {
        let chrome_tab = parse_hyprctl_active_window(
            r#"{"address":"0x333","class":"google-chrome","title":"Terminal Emulator Setup - GitHub - Google Chrome"}"#,
        )
        .unwrap();
        assert_eq!(chrome_tab.class, WindowClass::TitledMultiSurface);
        assert_eq!(
            target_trust_with_policy(Some(&chrome_tab), Some(&chrome_tab), true),
            TargetTrust::TrustedRegular
        );
    }

    #[test]
    fn normalizes_transient_notification_and_dirty_badges_in_multi_surface_titles() {
        let start = parse_hyprctl_active_window(
            r#"{"address":"0x444","class":"google-chrome","title":"(1) Inbox - Gmail - Google Chrome"}"#,
        )
        .unwrap();
        let badge_updated = parse_hyprctl_active_window(
            r#"{"address":"0x444","class":"google-chrome","title":"(2) Inbox - Gmail - Google Chrome"}"#,
        )
        .unwrap();
        let different_tab = parse_hyprctl_active_window(
            r#"{"address":"0x444","class":"google-chrome","title":"Settings - GitHub - Google Chrome"}"#,
        )
        .unwrap();

        assert_eq!(
            target_trust_with_policy(Some(&start), Some(&badge_updated), true),
            TargetTrust::TrustedRegular
        );
        assert_eq!(
            target_trust_with_policy(Some(&start), Some(&different_tab), true),
            TargetTrust::FocusChanged
        );

        let ide_clean = parse_hyprctl_active_window(
            r#"{"address":"0x555","class":"code","title":"polish.rs - miaotype - Visual Studio Code"}"#,
        )
        .unwrap();
        let ide_dirty = parse_hyprctl_active_window(
            r#"{"address":"0x555","class":"code","title":"● polish.rs - miaotype - Visual Studio Code"}"#,
        )
        .unwrap();
        assert_eq!(
            target_trust_with_policy(Some(&ide_clean), Some(&ide_dirty), true),
            TargetTrust::TrustedRegular
        );
    }

    #[test]
    fn distinguishes_restorable_rich_text_from_protected_media_and_files() {
        assert!(is_restorable_rich_text_mime_types(
            "text/plain;charset=utf-8\ntext/html\nchromium/x-web-custom-data\nTARGETS"
        ));
        assert!(is_restorable_rich_text_mime_types(
            "text/plain\ntext/html\ntext/x-vscode-editor-data"
        ));
        // Pure plain text does not need multi-MIME restore.
        assert!(!is_restorable_rich_text_mime_types(
            "text/plain;charset=utf-8\nUTF8_STRING\nTARGETS"
        ));
        // Images, files, audio, and video MUST NEVER be marked restorable rich text.
        assert!(!is_restorable_rich_text_mime_types("image/png\ntext/plain"));
        assert!(!is_restorable_rich_text_mime_types(
            "text/uri-list\ntext/plain"
        ));
        assert!(!is_restorable_rich_text_mime_types("audio/wav\ntext/plain"));
        assert!(!is_restorable_rich_text_mime_types("x-custom/opaque"));
    }
}
