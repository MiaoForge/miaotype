//! Non-intrusive read-only diagnostics (never opens microphone or accesses network).

use miaotype_asr::{inspect_qwen3_asr_model_dir, probe_sherpa_runtime};
use miaotype_audio::probe_audio_capability;
use miaotype_core::Config;
use miaotype_delivery::{DeliveryBackend, WaylandDeliveryBackend};

/// Run a non-intrusive read-only diagnostic check (no microphone, no network).
pub fn run_inline_diagnostics(config: &Config) -> Vec<(&'static str, bool, String)> {
    let mut rows = Vec::new();

    match config.model_dir.as_deref() {
        Some(dir) => {
            let report = inspect_qwen3_asr_model_dir(dir);
            if report.valid {
                rows.push(("ASR 模型", true, "目录完整（只读校验通过）".to_owned()));
            } else {
                rows.push((
                    "ASR 模型",
                    false,
                    format!("缺失文件：{}", report.missing.join(", ")),
                ));
            }
        }
        None => rows.push(("ASR 模型", false, "未配置 model_dir".to_owned())),
    }

    let rt_probe = probe_sherpa_runtime(config.asr_runtime_lib.as_deref());
    rows.push(("ASR 运行库", rt_probe.available, rt_probe.detail));

    let audio_probe = probe_audio_capability();
    rows.push((
        "音频工具",
        audio_probe.backend.is_some(),
        format!(
            "pw-record={}, parecord={}（未开麦实测）",
            audio_probe.pw_record_available, audio_probe.parecord_available
        ),
    ));

    let caps = WaylandDeliveryBackend::new().probe_capabilities();
    rows.push((
        "剪贴板",
        caps.wl_copy_available && caps.wl_paste_available,
        format!(
            "wl-copy={}, wl-paste={}, hyprctl={}",
            caps.wl_copy_available, caps.wl_paste_available, caps.hyprctl_available
        ),
    ));

    match &config.polish {
        Some(pc) if pc.enabled => rows.push((
            "整理端点",
            !pc.is_remote(),
            format!("已配置 {}（未联网探测）", pc.model),
        )),
        Some(_) => rows.push(("整理端点", true, "已暂停（当前走纯离线规则）".to_owned())),
        None => rows.push(("整理端点", true, "未启用（纯离线规则模式）".to_owned())),
    }

    rows
}
