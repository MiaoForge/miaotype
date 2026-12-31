//! Hyprland Lua adapter. Only replace a known MiaoType block, never arbitrary user Lua.
use crate::{config_store::atomic_write_private, probes::run_command_with_timeout};
use serde::Deserialize;
use std::{fs, path::Path, sync::Mutex, time::Duration};

type Keys = [String; 4];
const ACTIONS: [&str; 4] = ["toggle", "command", "cancel", "show"];
const BEGIN: &str = "-- MiaoType shortcuts: ";
const END: &str = "-- End MiaoType shortcuts\n";
const LEGACY_HELP: &str = r#"-- Single-key tap-to-toggle on Right Alt (`Alt_R`) for pure dictation, plus
-- `Right Alt + Space` (`ALT + Space`) for selection voice commands / offline quick-ask.
-- Suppress the trailing `Alt_R` release immediately after `ALT + Space` so it never
-- double-triggers normal dictation.
"#;
const LEGACY: &str = r#"local suppressNextAltRelease = false

hl.bind("ALT + Space", function()
    suppressNextAltRelease = true
    hl.dispatch(hl.dsp.exec_cmd(miaotypeBin .. " command"))
end)

hl.bind("Alt_R", function()
    if suppressNextAltRelease then
        suppressNextAltRelease = false
        return
    end
    hl.dispatch(hl.dsp.exec_cmd(miaotypeBin .. " toggle"))
end, {
    release = true,
})
"#;

fn chord(key: &str) -> Result<(u32, &str), String> {
    if key == "Alt_R" {
        return Ok((8, key));
    }
    let mut rest = key;
    let mut mask = 0;
    for (prefix, bit) in [
        ("CTRL + ", 4),
        ("ALT + ", 8),
        ("SHIFT + ", 1),
        ("SUPER + ", 64),
    ] {
        if let Some(tail) = rest.strip_prefix(prefix) {
            mask |= bit;
            rest = tail;
        }
    }
    let function = (1..=24).any(|i| rest == format!("F{i}"));
    let normal = matches!(
        rest,
        "Space" | "Return" | "Tab" | "BackSpace" | "Up" | "Down" | "Left" | "Right"
    ) || (rest.len() == 1
        && (rest.as_bytes()[0].is_ascii_uppercase() || rest.as_bytes()[0].is_ascii_digit()));
    if function || (normal && mask & !1 != 0) {
        Ok((mask, rest))
    } else {
        Err("请使用组合键、F1–F24 或单独的右 Alt".into())
    }
}

fn render(keys: &Keys) -> Result<String, String> {
    let mut lua = format!("{BEGIN}{}\n", keys.join("|"));
    let tap = keys.iter().any(|k| k == "Alt_R");
    if tap {
        lua.push_str("local suppressNextAltRelease = false\n");
    }
    for (i, key) in keys.iter().enumerate() {
        if key.is_empty() {
            continue;
        }
        let (mask, _) = chord(key)?;
        if keys[..i].contains(key) {
            return Err("这个快捷键已分配给其他操作".into());
        }
        let action = ACTIONS[i];
        lua.push_str(&format!("hl.bind(\"{key}\", function()\n"));
        if key == "Alt_R" {
            lua.push_str(
                "    if suppressNextAltRelease then suppressNextAltRelease = false; return end\n",
            );
        } else if tap && mask & 8 != 0 {
            lua.push_str("    suppressNextAltRelease = true\n");
        }
        let release = key == "Alt_R";
        lua.push_str(&format!("    hl.dispatch(hl.dsp.exec_cmd(miaotypeBin .. \" {action}\"))\nend, {{ release = {release}, description = \"MiaoType: {action}\" }})\n"));
    }
    lua.push_str(END);
    Ok(lua)
}

fn parse(text: &str) -> Result<(&str, Keys, &str), String> {
    let bad = "未识别喵言快捷键区段，已保留手写配置";
    let (before, rest, keys) = if let Some((before, rest)) = text.split_once(BEGIN) {
        let keys: Keys = rest
            .lines()
            .next()
            .ok_or(bad)?
            .split('|')
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| bad)?;
        let after = text[before.len()..]
            .strip_prefix(&render(&keys)?)
            .ok_or(bad)?;
        (before, after, keys)
    } else {
        let (before, after) = text.split_once(LEGACY).ok_or(bad)?;
        let before = before.strip_suffix(LEGACY_HELP).unwrap_or(before);
        (
            before,
            after,
            ["Alt_R", "ALT + Space", "", ""].map(str::to_owned),
        )
    };
    if !before
        .lines()
        .any(|s| s.starts_with("local miaotypeBin = "))
        || rest.contains(BEGIN)
        || rest.contains(LEGACY)
    {
        return Err(bad.into());
    }
    Ok((before, keys, rest))
}

#[derive(Deserialize)]
struct Binding {
    key: String,
    modmask: u32,
    release: bool,
    description: String,
}

fn verify(live: &[Binding], keys: &Keys, legacy: bool) -> Result<(), String> {
    for (i, key) in keys.iter().enumerate() {
        let description = format!("MiaoType: {}", ACTIONS[i]);
        if !legacy
            && live.iter().filter(|b| b.description == description).count()
                != usize::from(!key.is_empty())
        {
            return Err("桌面绑定数量与喵言配置不一致".into());
        }
        if key.is_empty() {
            continue;
        }
        let (mask, symbol) = chord(key)?;
        let mut matches = live
            .iter()
            .filter(|b| b.modmask == mask && b.key.eq_ignore_ascii_case(symbol));
        if !matches.next().is_some_and(|b| {
            b.release == (key == "Alt_R") && (legacy || b.description == description)
        }) || matches.next().is_some()
        {
            return Err(format!("{key} 的绑定与桌面不一致，请检查 Hyprland 配置"));
        }
    }
    Ok(())
}

fn hypr(args: &[&str]) -> Result<Vec<u8>, String> {
    let out = run_command_with_timeout("hyprctl", args, Duration::from_secs(3))?;
    if !out.status.success() {
        return Err("Hyprland 未响应快捷键请求".into());
    }
    Ok(out.stdout)
}

fn bindings() -> Result<Vec<Binding>, String> {
    serde_json::from_slice(&hypr(&["-j", "binds"])?).map_err(|_| "无法读取 Hyprland 快捷键".into())
}

fn clean() -> Result<(), String> {
    let errors: Vec<String> = serde_json::from_slice(&hypr(&["-j", "configerrors"])?)
        .map_err(|_| "无法检查 Hyprland 配置")?;
    if errors.iter().any(|s| !s.trim().is_empty()) {
        return Err("Hyprland 配置有误，无法应用快捷键".into());
    }
    Ok(())
}

fn reload(keys: &Keys, legacy: bool) -> Result<(), String> {
    hypr(&["reload"])?;
    std::thread::sleep(Duration::from_millis(250));
    clean()?;
    verify(&bindings()?, keys, legacy)
}

fn read(path: &Path) -> Result<String, String> {
    if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err("未找到可管理的 Hyprland 喵言配置".into());
    }
    fs::read_to_string(path).map_err(|_| "无法读取喵言快捷键配置".into())
}

pub(super) fn configure(change: Option<(Keys, Keys)>) -> Result<Keys, String> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _guard = LOCK.lock().map_err(|_| "请重开设置")?;
    if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
        return Err("当前桌面由系统管理快捷键".into());
    }
    let dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| Path::new(&p).join(".config")))
        .ok_or("无法定位桌面配置")?;
    let path = dir.join("hypr/miaotype.lua");
    let original = read(&path)?;
    let (before, keys, after) = parse(&original)?;
    let live = bindings()?;
    let legacy = original.contains(LEGACY);
    verify(&live, &keys, legacy)?;
    let Some((expected, next)) = change else {
        return Ok(keys);
    };
    if keys != expected {
        return Err("快捷键已在别处更改，请刷新后重试".into());
    }
    if next == keys {
        return Ok(keys);
    }
    let updated = format!("{before}{}{after}", render(&next)?);
    for key in next.iter().filter(|k| !k.is_empty() && !keys.contains(k)) {
        let (mask, symbol) = chord(key)?;
        if live
            .iter()
            .any(|b| b.modmask == mask && b.key.eq_ignore_ascii_case(symbol))
        {
            return Err(format!("{key} 已被桌面占用，请换一个组合"));
        }
    }
    clean()?;
    if read(&path)? != original {
        return Err("文件已更改，请刷新后重试".into());
    }
    atomic_write_private(&path, updated.as_bytes())?;
    if let Err(err) = reload(&next, false) {
        if read(&path)? != updated {
            return Err("文件被其他程序修改，已停止回退".into());
        }
        atomic_write_private(&path, original.as_bytes())?;
        reload(&keys, legacy).map_err(|_| "已还原文件，但未能确认桌面绑定")?;
        return Err(format!("{err}，已还原原绑定"));
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_only_known_bindings_and_preserves_custom_rules() {
        let pre = "local miaotypeBin = 'miaotype'\n-- user note\n";
        let post = "\nhl.window_rule({name='settings'})\n";
        let old = format!("{pre}{LEGACY_HELP}{LEGACY}{post}");
        let (before, mut keys, after) = parse(&old).unwrap();
        assert_eq!((before, after), (pre, post));
        assert_eq!(keys, ["Alt_R", "ALT + Space", "", ""]);
        keys[2] = "CTRL + SHIFT + K".into();
        let new = format!("{before}{}{after}", render(&keys).unwrap());
        assert_eq!(parse(&new).unwrap(), (pre, keys, post));
        assert!(new.contains("suppressNextAltRelease = true"));
        assert!(parse(&new.replace(" cancel", " paste")).is_err());
        assert!(parse(&old.replace("ALT + Space", "ALT + F1")).is_err());
    }

    #[test]
    fn excludes_plain_text_duplicate_and_invalid_chords() {
        for invalid in [
            "Z",
            "SHIFT + Z",
            "CTRL + ALT + X\n",
            "Alt_R\")",
            "F25",
            "CTRL + F1\"]; --",
        ] {
            assert!(chord(invalid).is_err());
        }
        assert_eq!(chord("CTRL + ALT + SHIFT + SUPER + K").unwrap(), (77, "K"));
        assert!(render(&["F1", "F1", "", ""].map(str::to_owned)).is_err());
        assert!(!render(&Keys::default()).unwrap().contains("hl.bind"));
    }

    #[test]
    fn checks_registration_owner_and_removal() {
        let mut live = vec![Binding {
            key: "k".into(),
            modmask: 4,
            release: false,
            description: "other".into(),
        }];
        let keys = ["CTRL + K", "", "", ""].map(str::to_owned);
        assert!(verify(&live, &keys, false).is_err());
        live[0].description = "MiaoType: toggle".into();
        verify(&live, &keys, false).unwrap();
        assert!(verify(&live, &Keys::default(), false).is_err());
        assert!(verify(&[], &keys, false).is_err());
    }
}
