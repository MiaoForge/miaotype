//! Platform-neutral runtime capability model and conservative report evaluator.
//!
//! Capabilities use the four explicit states specified in `docs/desktop-design-zh.md`:
//! `Available`, `Unauthorized`, `Unsupported`, and `Unknown`.
//!
//! Static tool or environment probes MUST keep `verified = false` so the mere
//! presence of a binary or API is never misreported as verified runtime behavior.

use serde::{Deserialize, Serialize};

use crate::platform::LockScreenState;

/// Four-state desktop capability status.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityStatus {
    Available,
    Unauthorized,
    Unsupported,
    Unknown,
}

impl CapabilityStatus {
    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Available => "可用",
            Self::Unauthorized => "未授权",
            Self::Unsupported => "不支持",
            Self::Unknown => "未知",
        }
    }

    pub fn label_en(self) -> &'static str {
        match self {
            Self::Available => "AVAILABLE",
            Self::Unauthorized => "UNAUTHORIZED",
            Self::Unsupported => "UNSUPPORTED",
            Self::Unknown => "UNKNOWN",
        }
    }
}

/// Permission observation reported by a host platform adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionState {
    Granted,
    Denied,
    Unknown,
}

/// Non-activating overlay window capability observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlaySupport {
    /// Dedicated non-activating surface (e.g. layer-shell, Win32 no-activate, NSPanel).
    NativeNonActivating,
    /// Falls back to a standard popup/window whose focus behavior depends on compositor rules.
    StandardPopup,
    Unavailable,
}

/// Precision of target focus identity tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusScope {
    /// Can identify the specific focused input control inside a window.
    ControlLevel,
    /// Can only identify window or title changes, not sub-window controls/tabs.
    WindowLevelOnly,
    None,
}

/// Read-only selection access capability observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionProbe {
    Ready,
    PermissionDenied,
    Unsupported,
    Unknown,
}

/// Global shortcut backend capability observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShortcutState {
    Bound,
    AvailableUnbound,
    PermissionDenied,
    Unsupported,
    Unknown,
}

/// Observed platform facts passed into [`evaluate_platform_capabilities`].
///
/// The platform layer reports raw facts only; conservative downgrade decisions
/// live centrally in [`evaluate_platform_capabilities`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformCapabilityInput {
    pub platform: String,
    pub display_session_available: bool,
    pub overlay_support: OverlaySupport,
    pub audio_tools_available: bool,
    pub audio_permission: PermissionState,
    /// Must remain `false` for read-only probes that did not open a microphone.
    pub audio_capture_verified: bool,
    pub focus_scope: FocusScope,
    pub window_level_paste_enabled: bool,
    pub primary_selection: SelectionProbe,
    pub clipboard_tools_available: bool,
    pub clipboard_permission: PermissionState,
    pub paste_trigger_available: bool,
    pub paste_trigger_permission: PermissionState,
    /// Must remain `false` for read-only probes that did not observe target insertion.
    pub paste_delivery_verified: bool,
    pub global_shortcuts_enabled: bool,
    pub global_shortcuts_state: ShortcutState,
    pub lock_monitor_state: LockScreenState,
    /// `true` only when a live lock-state monitor (not a one-shot CLI probe) confirmed state.
    pub lock_monitor_verified: bool,
    pub media_pause_enabled: bool,
    /// `None` means the media-pause backend was not probed / state is unknown.
    pub media_pause_available: Option<bool>,
    pub quick_paste_enabled: bool,
}

impl Default for PlatformCapabilityInput {
    fn default() -> Self {
        Self {
            platform: std::env::consts::OS.to_owned(),
            display_session_available: false,
            overlay_support: OverlaySupport::Unavailable,
            audio_tools_available: false,
            audio_permission: PermissionState::Unknown,
            audio_capture_verified: false,
            focus_scope: FocusScope::None,
            window_level_paste_enabled: false,
            primary_selection: SelectionProbe::Unknown,
            clipboard_tools_available: false,
            clipboard_permission: PermissionState::Unknown,
            paste_trigger_available: false,
            paste_trigger_permission: PermissionState::Unknown,
            paste_delivery_verified: false,
            global_shortcuts_enabled: false,
            global_shortcuts_state: ShortcutState::Unknown,
            lock_monitor_state: LockScreenState::Unknown,
            lock_monitor_verified: false,
            media_pause_enabled: false,
            media_pause_available: None,
            quick_paste_enabled: false,
        }
    }
}

/// One capability row with explicit status, verification flag, reason, and recovery hint.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityEntry {
    pub id: String,
    pub label: String,
    pub status: CapabilityStatus,
    /// `true` only when the capability path has been directly exercised and confirmed.
    pub verified: bool,
    pub reason: String,
    pub recovery_hint: Option<String>,
}

/// Complete privacy-safe platform capability report.
#[cfg_attr(feature = "bindings", derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformCapabilityReport {
    pub platform: String,
    pub auto_paste_safe: bool,
    pub degraded_reasons: Vec<String>,
    pub capabilities: Vec<CapabilityEntry>,
    pub mic_opened: bool,
    pub clipboard_touched: bool,
}

impl PlatformCapabilityReport {
    pub fn find(&self, id: &str) -> Option<&CapabilityEntry> {
        self.capabilities.iter().find(|c| c.id == id)
    }
}

/// Evaluate raw platform observations into a conservative capability report.
///
/// Guarantees:
/// - Tool presence alone NEVER sets `verified = true` for audio capture or paste delivery.
/// - Missing focus tracking, missing clipboard guards, denied permissions, or
///   unavailable/unknown lock monitoring conservatively disable `auto_paste_safe`.
pub fn evaluate_platform_capabilities(input: &PlatformCapabilityInput) -> PlatformCapabilityReport {
    // Executables on PATH are unusable without a graphical session.
    let mut normalized;
    let input = if input.display_session_available {
        input
    } else {
        normalized = input.clone();
        normalized.focus_scope = FocusScope::None;
        normalized.overlay_support = OverlaySupport::Unavailable;
        normalized.primary_selection = SelectionProbe::Unsupported;
        normalized.clipboard_tools_available = false;
        normalized.paste_trigger_available = false;
        &normalized
    };
    let mut capabilities = Vec::with_capacity(9);
    let mut degraded_reasons = Vec::new();

    // 1. Non-activating overlay window.
    let overlay_entry = match input.overlay_support {
        OverlaySupport::NativeNonActivating => CapabilityEntry {
            id: "non_activating_overlay".to_owned(),
            label: "非激活浮窗".to_owned(),
            status: CapabilityStatus::Available,
            verified: false,
            reason: "已检测到原生非激活浮窗支持，尚未在当前桌面实测抢焦".to_owned(),
            recovery_hint: Some("在目标编辑器与聊天窗中验证胶囊显示与点击不抢焦".to_owned()),
        },
        OverlaySupport::StandardPopup => {
            degraded_reasons
                .push("默认普通浮窗不保证不抢焦（未启用编译期原生非激活后端）".to_owned());
            CapabilityEntry {
                id: "non_activating_overlay".to_owned(),
                label: "非激活浮窗".to_owned(),
                status: CapabilityStatus::Unknown,
                verified: false,
                reason: "未确认编译启用原生非激活后端；默认普通浮窗在无焦点规则的合成器上可能抢占焦点（如 Sway headless 实测已复现）".to_owned(),
                recovery_hint: Some(
                    "在合成器中配置胶囊无初始焦点规则，或使用启用原生非激活后端的构建并复测".to_owned(),
                ),
            }
        }
        OverlaySupport::Unavailable => {
            degraded_reasons.push("浮窗后端不可用，改用托盘与命令行取稿".to_owned());
            CapabilityEntry {
                id: "non_activating_overlay".to_owned(),
                label: "非激活浮窗".to_owned(),
                status: CapabilityStatus::Unsupported,
                verified: false,
                reason: "当前会话无可用浮窗后端".to_owned(),
                recovery_hint: Some("在图形桌面会话中启动，或通过托盘与 CLI 取稿".to_owned()),
            }
        }
    };
    capabilities.push(overlay_entry);

    // 2. Audio capture (never equate tool existence with verified recording).
    let audio_entry = if input.audio_permission == PermissionState::Denied {
        degraded_reasons.push("麦克风权限被拒绝，已阻止录音".to_owned());
        CapabilityEntry {
            id: "audio_capture".to_owned(),
            label: "麦克风采集".to_owned(),
            status: CapabilityStatus::Unauthorized,
            verified: false,
            reason: "麦克风采集权限被拒绝".to_owned(),
            recovery_hint: Some("在系统隐私设置或音频权限中重新授权麦克风后重试".to_owned()),
        }
    } else if !input.audio_tools_available {
        degraded_reasons.push("未检测到可用音频采集后端".to_owned());
        CapabilityEntry {
            id: "audio_capture".to_owned(),
            label: "麦克风采集".to_owned(),
            status: CapabilityStatus::Unsupported,
            verified: false,
            reason: "未检测到 pw-record 或 parecord 等采集工具".to_owned(),
            recovery_hint: Some("安装 PipeWire（pw-record）或 PulseAudio（parecord）".to_owned()),
        }
    } else if input.audio_capture_verified {
        CapabilityEntry {
            id: "audio_capture".to_owned(),
            label: "麦克风采集".to_owned(),
            status: CapabilityStatus::Available,
            verified: true,
            reason: "音频采集通路已通过实际录音验证".to_owned(),
            recovery_hint: None,
        }
    } else {
        CapabilityEntry {
            id: "audio_capture".to_owned(),
            label: "麦克风采集".to_owned(),
            status: CapabilityStatus::Unknown,
            verified: false,
            reason: "仅检测到音频采集工具，未开麦实测首帧与尾帧".to_owned(),
            recovery_hint: Some("通过一次手动试音确认录音通路与设备电平".to_owned()),
        }
    };
    capabilities.push(audio_entry);

    // 3. Focus & control identity tracking (tool existence never proves live focus tracking).
    let focus_entry = match input.focus_scope {
        FocusScope::ControlLevel => CapabilityEntry {
            id: "focus_tracking".to_owned(),
            label: "焦点与控件识别".to_owned(),
            status: CapabilityStatus::Unknown,
            verified: false,
            reason: "检测到控件级焦点接口，尚未实测同窗切换字段".to_owned(),
            recovery_hint: Some("在多输入框应用中实测同窗切字段是否阻止自动投递".to_owned()),
        },
        FocusScope::WindowLevelOnly => {
            degraded_reasons.push("焦点识别仅达窗口/标题级，无法确认同窗输入控件".to_owned());
            CapabilityEntry {
                id: "focus_tracking".to_owned(),
                label: "焦点与控件识别".to_owned(),
                status: CapabilityStatus::Unknown,
                verified: false,
                reason: "仅检测到窗口或标题级接口，尚未实测；无法区分同窗内不同标签页/输入框"
                    .to_owned(),
                recovery_hint: Some(
                    "保持默认关闭窗口级快投；多输入窗口场景建议手动粘贴或复制".to_owned(),
                ),
            }
        }
        FocusScope::None => {
            degraded_reasons.push("无法识别焦点窗口，自动粘贴已降级为手动复制".to_owned());
            CapabilityEntry {
                id: "focus_tracking".to_owned(),
                label: "焦点与控件识别".to_owned(),
                status: CapabilityStatus::Unsupported,
                verified: false,
                reason: "未检测到可用的焦点窗口探测接口".to_owned(),
                recovery_hint: Some("确认合成器接口（如 hyprctl）可用，或改用手动取稿".to_owned()),
            }
        }
    };
    capabilities.push(focus_entry);

    // 4. Read-only primary selection.
    let selection_entry = match input.primary_selection {
        SelectionProbe::PermissionDenied => {
            degraded_reasons.push("只读选区权限被拒绝，已禁用划词回退离线快问".to_owned());
            CapabilityEntry {
                id: "primary_selection".to_owned(),
                label: "只读选区读取".to_owned(),
                status: CapabilityStatus::Unauthorized,
                verified: false,
                reason: "无权读取当前选区；已阻止误触离线快问".to_owned(),
                recovery_hint: Some("恢复辅助功能或选区读取权限后重试".to_owned()),
            }
        }
        SelectionProbe::Unsupported => {
            degraded_reasons.push("只读选区不可用，划词指令已降级且不会误触离线快问".to_owned());
            CapabilityEntry {
                id: "primary_selection".to_owned(),
                label: "只读选区读取".to_owned(),
                status: CapabilityStatus::Unsupported,
                verified: false,
                reason: "当前环境缺少只读选区工具或协议".to_owned(),
                recovery_hint: Some("安装 wl-paste 或在支持的桌面会话中使用划词指令".to_owned()),
            }
        }
        SelectionProbe::Ready => CapabilityEntry {
            id: "primary_selection".to_owned(),
            label: "只读选区读取".to_owned(),
            status: CapabilityStatus::Unknown,
            verified: false,
            reason: "已检测到只读选区工具，未读取真实选区（读取失败不会误触快问）".to_owned(),
            recovery_hint: Some("选中一段非敏感文本后实测一次划词指令".to_owned()),
        },
        SelectionProbe::Unknown => {
            degraded_reasons.push("选区读取状态未知，已阻止误触离线快问".to_owned());
            CapabilityEntry {
                id: "primary_selection".to_owned(),
                label: "只读选区读取".to_owned(),
                status: CapabilityStatus::Unknown,
                verified: false,
                reason: "未能确认只读选区可用性；保守策略下不会回退离线快问".to_owned(),
                recovery_hint: Some("检查当前桌面会话及只读选区接口状态".to_owned()),
            }
        }
    };
    capabilities.push(selection_entry);

    // 5. Clipboard safety & fingerprint guard.
    let clipboard_entry = if input.clipboard_permission == PermissionState::Denied {
        degraded_reasons.push("剪贴板访问未授权，已降级为安全保护状态".to_owned());
        CapabilityEntry {
            id: "clipboard_safety".to_owned(),
            label: "剪贴板保护".to_owned(),
            status: CapabilityStatus::Unauthorized,
            verified: false,
            reason: "剪贴板读写权限被拒绝".to_owned(),
            recovery_hint: Some("在系统权限设置中允许访问剪贴板后重试".to_owned()),
        }
    } else if !input.clipboard_tools_available {
        degraded_reasons.push("缺少剪贴板工具，无法进行安全指纹复核".to_owned());
        CapabilityEntry {
            id: "clipboard_safety".to_owned(),
            label: "剪贴板保护".to_owned(),
            status: CapabilityStatus::Unsupported,
            verified: false,
            reason: "未检测到完整的剪贴板读写工具（如 wl-copy / wl-paste）".to_owned(),
            recovery_hint: Some("安装 wl-clipboard 套件以启用安全复制与指纹保护".to_owned()),
        }
    } else {
        CapabilityEntry {
            id: "clipboard_safety".to_owned(),
            label: "剪贴板保护".to_owned(),
            status: CapabilityStatus::Unknown,
            verified: false,
            reason: "已检测到剪贴板工具，只读探测未读写用户真实剪贴板".to_owned(),
            recovery_hint: Some("在隔离环境中实测图片/文件/富文本保护与纯文本恢复".to_owned()),
        }
    };
    capabilities.push(clipboard_entry);

    // 6. Single-shot quick-paste trigger (conservatively downgraded when any guard is missing).
    let lock_blocking = input.lock_monitor_state.is_blocking();
    let lock_unavailable = input.lock_monitor_state == LockScreenState::Unavailable;
    let paste_entry = if input.paste_trigger_permission == PermissionState::Denied {
        degraded_reasons.push("自动粘贴权限被撤销，已降级为手动取稿".to_owned());
        CapabilityEntry {
            id: "quick_paste_trigger".to_owned(),
            label: "单次粘贴触发".to_owned(),
            status: CapabilityStatus::Unauthorized,
            verified: false,
            reason: "键盘注入或辅助功能权限被拒绝".to_owned(),
            recovery_hint: Some("重新授予输入注入/辅助功能权限，或改用手动复制".to_owned()),
        }
    } else if !input.paste_trigger_available {
        degraded_reasons.push("缺少粘贴触发工具，已降级为手动复制".to_owned());
        CapabilityEntry {
            id: "quick_paste_trigger".to_owned(),
            label: "单次粘贴触发".to_owned(),
            status: CapabilityStatus::Unsupported,
            verified: false,
            reason: "未检测到可用的单次粘贴触发后端（如 hyprctl 或 wtype）".to_owned(),
            recovery_hint: Some(
                "在支持的合成器中运行或安装触发工具，否则使用 Ctrl+C 复制".to_owned(),
            ),
        }
    } else if input.focus_scope == FocusScope::None
        || !input.clipboard_tools_available
        || input.clipboard_permission == PermissionState::Denied
        || lock_unavailable
    {
        degraded_reasons.push("缺少焦点、剪贴板保护或锁屏监听，自动粘贴已保守降级".to_owned());
        CapabilityEntry {
            id: "quick_paste_trigger".to_owned(),
            label: "单次粘贴触发".to_owned(),
            status: CapabilityStatus::Unsupported,
            verified: false,
            reason: "因前置安全保护缺失（焦点/剪贴板/锁屏监听），已禁止自动粘贴".to_owned(),
            recovery_hint: Some("补齐对应安全能力前请使用草稿条手动复制".to_owned()),
        }
    } else if lock_blocking {
        degraded_reasons.push("会话已锁定或锁屏状态未确认，已暂停自动粘贴".to_owned());
        CapabilityEntry {
            id: "quick_paste_trigger".to_owned(),
            label: "单次粘贴触发".to_owned(),
            status: CapabilityStatus::Unknown,
            verified: false,
            reason: "会话已锁定或锁屏监听处于未知状态，已阻断自动粘贴".to_owned(),
            recovery_hint: Some("解锁桌面并确认锁屏监听恢复连接".to_owned()),
        }
    } else if !input.quick_paste_enabled {
        CapabilityEntry {
            id: "quick_paste_trigger".to_owned(),
            label: "单次粘贴触发".to_owned(),
            status: CapabilityStatus::Unsupported,
            verified: false,
            reason: "配置中未启用快速粘贴（quick_paste_enabled = false）".to_owned(),
            recovery_hint: Some("如需自动粘贴，请在设置中显式开启快速粘贴".to_owned()),
        }
    } else if input.focus_scope == FocusScope::WindowLevelOnly && !input.window_level_paste_enabled
    {
        degraded_reasons.push("仅能识别窗口，未授权窗口级粘贴".to_owned());
        CapabilityEntry {
            id: "quick_paste_trigger".to_owned(),
            label: "单次粘贴触发".to_owned(),
            status: CapabilityStatus::Unsupported,
            verified: false,
            reason: "仅能确认窗口，无法判断同窗内的输入框变化".to_owned(),
            recovery_hint: Some("请手动复制，或了解同窗误投风险后显式开启窗口级粘贴".to_owned()),
        }
    } else if input.paste_delivery_verified
        && input.lock_monitor_verified
        && input.paste_trigger_permission == PermissionState::Granted
        && input.clipboard_permission == PermissionState::Granted
    {
        CapabilityEntry {
            id: "quick_paste_trigger".to_owned(),
            label: "单次粘贴触发".to_owned(),
            status: CapabilityStatus::Available,
            verified: true,
            reason: "已在目标应用中观察到单次粘贴写入成功".to_owned(),
            recovery_hint: None,
        }
    } else {
        CapabilityEntry {
            id: "quick_paste_trigger".to_owned(),
            label: "单次粘贴触发".to_owned(),
            status: CapabilityStatus::Unknown,
            verified: false,
            reason: "检测到触发与保护工具，但未向目标应用实测写入".to_owned(),
            recovery_hint: Some("在目标聊天框/编辑器中实测单次粘贴且不发回车".to_owned()),
        }
    };
    let auto_paste_safe = paste_entry.status == CapabilityStatus::Available;
    capabilities.push(paste_entry);

    // 7. Global shortcuts.
    let shortcut_entry = match input.global_shortcuts_state {
        ShortcutState::PermissionDenied => {
            degraded_reasons.push("全局快捷键权限被拒绝".to_owned());
            CapabilityEntry {
                id: "global_shortcuts".to_owned(),
                label: "全局快捷键".to_owned(),
                status: CapabilityStatus::Unauthorized,
                verified: false,
                reason: "桌面拒绝了全局快捷键注册".to_owned(),
                recovery_hint: Some(
                    "检查系统快捷键授权，或改用窗口管理器外部绑定调用 CLI".to_owned(),
                ),
            }
        }
        ShortcutState::Unsupported => CapabilityEntry {
            id: "global_shortcuts".to_owned(),
            label: "全局快捷键".to_owned(),
            status: CapabilityStatus::Unsupported,
            verified: false,
            reason: if input.global_shortcuts_enabled {
                "已启用 Portal 快捷键，但当前桌面未暴露 GlobalShortcuts 接口".to_owned()
            } else {
                "当前桌面未检测到 GlobalShortcuts 接口".to_owned()
            },
            recovery_hint: Some(
                "请在窗口管理器中绑定 `miaotype toggle` / `miaotype command`".to_owned(),
            ),
        },
        ShortcutState::Bound => CapabilityEntry {
            id: "global_shortcuts".to_owned(),
            label: "全局快捷键".to_owned(),
            status: CapabilityStatus::Available,
            verified: false,
            reason: "全局快捷键已注册，尚未实测与目标应用是否冲突".to_owned(),
            recovery_hint: Some("在常用应用中实测触发、取消与冲突提示".to_owned()),
        },
        ShortcutState::AvailableUnbound => CapabilityEntry {
            id: "global_shortcuts".to_owned(),
            label: "全局快捷键".to_owned(),
            status: CapabilityStatus::Unknown,
            verified: false,
            reason: if input.global_shortcuts_enabled {
                "检测到快捷键后端，尚未完成绑定确认".to_owned()
            } else {
                "检测到快捷键后端，但配置中未启用".to_owned()
            },
            recovery_hint: Some("在设置中开启 Portal 快捷键，或继续使用 WM 外部快捷键".to_owned()),
        },
        ShortcutState::Unknown => CapabilityEntry {
            id: "global_shortcuts".to_owned(),
            label: "全局快捷键".to_owned(),
            status: CapabilityStatus::Unknown,
            verified: false,
            reason: "未能确认全局快捷键状态".to_owned(),
            recovery_hint: Some("检查会话总线与桌面快捷键配置".to_owned()),
        },
    };
    capabilities.push(shortcut_entry);

    // 8. Session lock monitor.
    let lock_entry = match input.lock_monitor_state {
        LockScreenState::Unlocked => CapabilityEntry {
            id: "session_lock_monitor".to_owned(),
            label: "会话锁屏监听".to_owned(),
            status: if input.lock_monitor_verified {
                CapabilityStatus::Available
            } else {
                CapabilityStatus::Unknown
            },
            verified: input.lock_monitor_verified,
            reason: if input.lock_monitor_verified {
                "会话锁屏监听运行中：当前未锁定".to_owned()
            } else {
                "单次只读查询显示当前未锁定，未建立持续信号监听".to_owned()
            },
            recovery_hint: if input.lock_monitor_verified {
                None
            } else {
                Some("由常驻守护进程建立持续锁屏信号监听后再评估自动保护".to_owned())
            },
        },
        LockScreenState::Locked => {
            degraded_reasons.push("当前会话已锁定，已阻断录音与粘贴".to_owned());
            CapabilityEntry {
                id: "session_lock_monitor".to_owned(),
                label: "会话锁屏监听".to_owned(),
                status: if input.lock_monitor_verified {
                    CapabilityStatus::Available
                } else {
                    CapabilityStatus::Unknown
                },
                verified: input.lock_monitor_verified,
                reason: "会话锁屏状态显示当前已锁定（fail-closed）".to_owned(),
                recovery_hint: Some("解锁桌面后恢复正常听写".to_owned()),
            }
        }
        LockScreenState::Unknown => {
            degraded_reasons.push("锁屏监听失联或查询失败，已按保守策略阻断录音与粘贴".to_owned());
            CapabilityEntry {
                id: "session_lock_monitor".to_owned(),
                label: "会话锁屏监听".to_owned(),
                status: CapabilityStatus::Unknown,
                verified: false,
                reason: "锁屏状态查询失败或连接中断，已按 fail-closed 阻断".to_owned(),
                recovery_hint: Some("检查 systemd-logind / 系统 D-Bus 服务是否正常".to_owned()),
            }
        }
        LockScreenState::Unavailable => {
            degraded_reasons.push("无可用锁屏监听，自动粘贴已降级为手动复制".to_owned());
            CapabilityEntry {
                id: "session_lock_monitor".to_owned(),
                label: "会话锁屏监听".to_owned(),
                status: CapabilityStatus::Unsupported,
                verified: false,
                reason: "当前环境未检测到可用的会话锁屏监听服务".to_owned(),
                recovery_hint: Some("在支持会话锁屏通知的桌面运行以启用自动保护".to_owned()),
            }
        }
    };
    capabilities.push(lock_entry);

    // 9. Optional media auto-pause.
    let media_entry = if !input.media_pause_enabled {
        CapabilityEntry {
            id: "media_pause".to_owned(),
            label: "媒体自动暂停".to_owned(),
            status: CapabilityStatus::Unsupported,
            verified: false,
            reason: "配置中未启用录音时自动暂停媒体".to_owned(),
            recovery_hint: Some("如需自动暂停播放，请在设置中启用此可选项".to_owned()),
        }
    } else {
        match input.media_pause_available {
            Some(true) => CapabilityEntry {
                id: "media_pause".to_owned(),
                label: "媒体自动暂停".to_owned(),
                status: CapabilityStatus::Unknown,
                verified: false,
                reason: "已启用且仅检测到会话总线，尚未实测 MPRIS 播放器暂停与恢复".to_owned(),
                recovery_hint: Some("播放音频时实测开录暂停、停录恢复及锁屏不自动恢复".to_owned()),
            },
            Some(false) => {
                degraded_reasons.push("已启用媒体暂停但未检测到可用会话总线".to_owned());
                CapabilityEntry {
                    id: "media_pause".to_owned(),
                    label: "媒体自动暂停".to_owned(),
                    status: CapabilityStatus::Unsupported,
                    verified: false,
                    reason: "已启用，但未检测到会话总线或 MPRIS 控制器".to_owned(),
                    recovery_hint: Some("确认 D-Bus 会话总线运行正常，或关闭此可选项".to_owned()),
                }
            }
            None => CapabilityEntry {
                id: "media_pause".to_owned(),
                label: "媒体自动暂停".to_owned(),
                status: CapabilityStatus::Unknown,
                verified: false,
                reason: "已启用，但尚未探测媒体暂停后端".to_owned(),
                recovery_hint: Some("检查桌面会话 D-Bus 状态".to_owned()),
            },
        }
    };
    capabilities.push(media_entry);

    PlatformCapabilityReport {
        platform: input.platform.clone(),
        auto_paste_safe,
        degraded_reasons,
        capabilities,
        mic_opened: false,
        clipboard_touched: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linux_tools_present_input() -> PlatformCapabilityInput {
        PlatformCapabilityInput {
            platform: "linux".to_owned(),
            display_session_available: true,
            overlay_support: OverlaySupport::StandardPopup,
            audio_tools_available: true,
            audio_permission: PermissionState::Unknown,
            audio_capture_verified: false,
            focus_scope: FocusScope::WindowLevelOnly,
            window_level_paste_enabled: false,
            primary_selection: SelectionProbe::Ready,
            clipboard_tools_available: true,
            clipboard_permission: PermissionState::Unknown,
            paste_trigger_available: true,
            paste_trigger_permission: PermissionState::Unknown,
            paste_delivery_verified: false,
            global_shortcuts_enabled: false,
            global_shortcuts_state: ShortcutState::AvailableUnbound,
            lock_monitor_state: LockScreenState::Unlocked,
            lock_monitor_verified: false,
            media_pause_enabled: true,
            media_pause_available: Some(true),
            quick_paste_enabled: true,
        }
    }

    #[test]
    fn tool_presence_never_claims_verified_audio_paste_or_safe_auto_paste() {
        let report = evaluate_platform_capabilities(&linux_tools_present_input());
        assert!(!report.mic_opened);
        assert!(!report.clipboard_touched);
        assert!(!report.auto_paste_safe);

        for id in [
            "non_activating_overlay",
            "audio_capture",
            "focus_tracking",
            "primary_selection",
            "clipboard_safety",
            "session_lock_monitor",
            "media_pause",
        ] {
            let entry = report.find(id).unwrap();
            assert_eq!(entry.status, CapabilityStatus::Unknown, "id={id}");
            assert!(!entry.verified, "id={id}");
        }

        // Even with Granted permissions and live lock monitor, WindowLevelOnly without
        // explicit window_level_paste_enabled or without display MUST remain unsafe.
        let mut no_display = linux_tools_present_input();
        no_display.display_session_available = false;
        no_display.clipboard_permission = PermissionState::Granted;
        no_display.paste_trigger_permission = PermissionState::Granted;
        no_display.lock_monitor_verified = true;
        no_display.paste_delivery_verified = true;
        no_display.window_level_paste_enabled = true;
        let report = evaluate_platform_capabilities(&no_display);
        assert!(!report.auto_paste_safe);
        for id in ["quick_paste_trigger", "clipboard_safety", "focus_tracking"] {
            assert_eq!(
                report.find(id).unwrap().status,
                CapabilityStatus::Unsupported
            );
        }

        let mut no_window_opt_in = no_display.clone();
        no_window_opt_in.display_session_available = true;
        no_window_opt_in.window_level_paste_enabled = false;
        let report = evaluate_platform_capabilities(&no_window_opt_in);
        assert!(!report.auto_paste_safe);
        assert_eq!(
            report.find("quick_paste_trigger").unwrap().status,
            CapabilityStatus::Unsupported
        );

        let mut verified_all = no_window_opt_in;
        verified_all.window_level_paste_enabled = true;
        assert!(evaluate_platform_capabilities(&verified_all).auto_paste_safe);
    }

    #[test]
    fn revoked_permissions_and_lock_loss_downgrade_conservatively() {
        // Microphone denied -> Unauthorized.
        let mut denied_mic = linux_tools_present_input();
        denied_mic.audio_permission = PermissionState::Denied;
        let report = evaluate_platform_capabilities(&denied_mic);
        assert_eq!(
            report.find("audio_capture").unwrap().status,
            CapabilityStatus::Unauthorized
        );

        // Paste permission revoked -> Unauthorized & auto_paste_safe = false.
        let mut denied_paste = linux_tools_present_input();
        denied_paste.paste_trigger_permission = PermissionState::Denied;
        let report = evaluate_platform_capabilities(&denied_paste);
        assert!(!report.auto_paste_safe);
        assert_eq!(
            report.find("quick_paste_trigger").unwrap().status,
            CapabilityStatus::Unauthorized
        );

        // Lock monitor disconnected -> Unknown & auto_paste_safe = false.
        let mut unknown_lock = linux_tools_present_input();
        unknown_lock.lock_monitor_state = LockScreenState::Unknown;
        let report = evaluate_platform_capabilities(&unknown_lock);
        assert!(!report.auto_paste_safe);
        assert_eq!(
            report.find("session_lock_monitor").unwrap().status,
            CapabilityStatus::Unknown
        );
        assert_eq!(
            report.find("quick_paste_trigger").unwrap().status,
            CapabilityStatus::Unknown
        );

        // Lock monitor unavailable -> Unsupported & quick_paste downgraded to Unsupported.
        let mut no_lock = linux_tools_present_input();
        no_lock.lock_monitor_state = LockScreenState::Unavailable;
        let report = evaluate_platform_capabilities(&no_lock);
        assert!(!report.auto_paste_safe);
        assert_eq!(
            report.find("session_lock_monitor").unwrap().status,
            CapabilityStatus::Unsupported
        );
        assert_eq!(
            report.find("quick_paste_trigger").unwrap().status,
            CapabilityStatus::Unsupported
        );
    }
}
