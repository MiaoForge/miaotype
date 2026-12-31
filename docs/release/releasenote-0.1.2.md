# MiaoType v0.1.2

**v0.1.2** 补齐了面向日常桌面使用的核心系统集成能力：**原生系统托盘、Waybar 状态流、草稿条追说修改、麦克风设备选择与热插拔兜底、真实 `systemd-logind` 锁屏清理监听，以及可选 MPRIS 自动暂停与 XDG GlobalShortcuts Portal 适配**。同时补齐仓库标准双许可证（`MIT OR Apache-2.0`）。

## 本次新增亮点

1. **原生 Linux 系统托盘（SNI）**：内置纯 Rust 渲染的 `32×32` ARGB32 兜底图标（紫渐变圆角底 + 白色猫耳轮廓与声波），即使在 AppImage 或未安装 hicolor 图标主题的桌面也清晰显示；左键弹出设置窗，右键提供开始/停止听写、查看最近草稿与退出菜单，悬浮提示不含正文或窗口标题。
2. **Waybar JSON 状态流**：`miaotype status --waybar` 与 `--watch` 输出不含正文的实时状态 JSON（`offline` / `idle` / `recording` / `processing` / `pending` / `risk`），遇管道关闭（`BrokenPipe`）优雅退出。
3. **草稿条「追说修改」（`Alt+R`）**：存在待取草稿时可追说一句修改指令（仅限本地回环整理模型），保留最初 `original_text` 供 `Tab` 对照；在采集/ASR/LLM 阻塞期间取消均可无损还原原草稿，锁屏则严格清零不复活。
4. **麦克风选择与热插拔回退**：新增 `audio_input_device` 与 `audio_fallback_to_default`；设置页「通用」异步枚举麦克风（自动过滤 `.monitor` 并固定 `LC_ALL=C` 兼容中文环境），设备拔出时按配置自动回退默认麦并轻提示或严格拒绝。
5. **真实 `systemd-logind` 锁屏与休眠监听**：通过纯 Rust `zbus`（无 `libdbus` / 无 `tokio`）先订后查监听 `Lock` / `Unlock` / `LockedHint` / `PrepareForSleep`；锁屏立即关麦、清空草稿与 clipboard watcher 并在锁屏期间拒绝新录音，唤醒查询失败时保持 fail-closed。
6. **可选 MPRIS 自动暂停与 XDG GlobalShortcuts Portal**：
   - `mpris_pause_enabled`（默认关闭）：仅暂停当前 `Playing` 且记录唯一 owner 的播放器，采音停止后**异步**复核 `Paused` 状态与 owner 再恢复；锁屏时清空列表不自动放歌。
   - `global_shortcuts_portal_enabled`（默认关闭）：纯切换模式（toggle）监听 Portal `Activated` 信号，`miaotype doctor` 新增只读 `portal_shortcuts` 探测（不触发绑定弹窗）。

## 安全与隐私边界

- 默认 100% 本地离线；划词指令、离线快问与草稿追说修改均严格限定本地回环模型。
- 默认不保存录音、转写原文或窗口标题，绝不污染 `PRIMARY`，绝不自动发送回车。
- 本次补齐根目录 `LICENSE-MIT` 与 `LICENSE-APACHE` 并随全部安装包一同分发。

## 发布产物（x86_64）

| 文件 | 适用环境 | 说明 |
| --- | --- | --- |
| `miaotype_0.1.2_amd64.deb` | Debian / Ubuntu 等 | 原生 `.deb` 包，含 `/usr/bin/miaotype{,d}`、桌面入口、图标、`systemd --user` 单元与许可证 |
| `miaotype-0.1.2-1.x86_64.rpm` | Fedora / openSUSE / RHEL 系 | 原生 `.rpm` 包 |
| `miaotype-0.1.2-1-x86_64.pkg.tar.zst` | Arch Linux / CachyOS / Manjaro | 原生 pacman 安装包 |
| `MiaoType-0.1.2-x86_64.AppImage` | 通用 Linux Wayland 便携包 | 双击自动拉起后台进程并打开「喵言设置」 |
| `miaotype-linux-x86_64.tar.gz` | 手动安装与应用内更新 | 严格普通文件结构，支持 **通用 → 版本与更新** SHA-256 校验原子升级 |
| `SHA256SUMS` / `miaotype-linux-x86_64.tar.gz.sha256` | 校验文件 | 覆盖全部发布产物的 SHA-256 摘要 |

> **运行时说明**：发布产物基于 `ubuntu-24.04` 构建（需要 `glibc >= 2.39`），复用宿主机 GTK4（`4.12+`）、PipeWire / PulseAudio 与 Wayland 组件，不含语音模型或 `libsherpa-onnx-c-api.so`（请按需通过设置页或 `miaotype models download` 下载）。

## 实测范围与已知边界

- **自动化验证**：146 项工作区测试（145 passed，1 项 `#[ignore]` 实机 WAV 用例），`clippy -D warnings` 与 `fmt --check` 全部通过。
- **实机已验证**：CachyOS + Hyprland 0.57.2 + PipeWire（本地 `Qwen3-ASR 0.6B INT8` + `Qwen3-4B-Instruct-2507` Vulkan `llama-server`、SNI 托盘注册、Waybar JSON 输出、Portal 只读探测与常规听写/草稿条流程）。
- **待更多环境实测**：GNOME / KDE / Sway 桌面环境、`logind` 锁屏/休眠与 MPRIS 真实播放器联动、USB 麦热插拔切换及 Portal 绑定弹窗交互。

## 文档

- [文档总索引](https://github.com/MiaoForge/miaotype/blob/main/docs/README.md) · [配置与快捷键](https://github.com/MiaoForge/miaotype/blob/main/docs/configuration.md) · [日常使用手册](https://github.com/MiaoForge/miaotype/blob/main/docs/usage.md) · [常见问题与排障](https://github.com/MiaoForge/miaotype/blob/main/docs/troubleshooting.md)
