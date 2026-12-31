# MiaoType v0.1.0

MiaoType（喵言）首个公开版本：独立于输入法框架的 Linux Wayland 本地语音草稿工具，专注中英混排口语的「少改字、不改意图、诚实可控投递」。

## 核心亮点

- **100% 本地离线听写**：基于 `Qwen3-ASR 0.6B INT8`（运行时动态加载 `sherpa-onnx 2.x`）与 PipeWire/PulseAudio 采集，不耦合 Fcitx5 / IBus / Rime。
- **可调表达风格与保守整理**：支持「语言精炼度 × 语气严谨度」双维度滑块与自然语义分段、引述加引号；内置有序片段风险提示器，疑似改动数字、单位、否定词、约束词或实体配对时自动拦截快投并提供 `Tab` 一键对照原文。
- **独立双键交互**：
  - `右 Alt`（`miaotype toggle`）：纯听写模式，语音只作为草稿文本，绝不执行口述命令或自动发送回车；
  - `右 Alt + Space`（`miaotype command`）：只读系统选区的划词语音指令（翻译/改写/解释）与可选本地离线快问，强制仅限本地回环模型。
- **诚实可控的投递与分层草稿卡**：短句保持极简横条，长文与风险态自动切为通栏上下分层卡片；终端窗口、切窗、风险提示或图片/文件剪贴板保守落入待取草稿，绝不写入 `PRIMARY`、绝不自动重试。
- **6 页原生 GTK4 设置窗**：包含「总览 / 表达风格 / 快捷键与指令 / 个人词表 / 本地模型 / 通用」，内置大词表可搜索字典、一键记词、模型断点续传下载器、`systemd --user` 开机自启、只读环境自检与 SHA-256 校验更新器。

## 安装包与校验

本版本提供 Linux `x86_64` 预编译压缩包与对应校验文件：

- `miaotype-linux-x86_64.tar.gz`（包含 `miaotype`、`miaotyped`、`config.example.toml`、桌面入口与 `systemd --user` 模板）
- `SHA256SUMS` / `miaotype-linux-x86_64.tar.gz.sha256`

下载后校验示例：

```bash
sha256sum -c SHA256SUMS
```

完整安装与快捷键配置请参阅 [安装与快速上手](https://github.com/MiaoForge/miaotype/blob/main/docs/getting-started.md) 与 [配置与快捷键](https://github.com/MiaoForge/miaotype/blob/main/docs/configuration.md)。

## 当前支持范围与已知限制

- **已实机验证**：CachyOS + Hyprland 0.57.2 + PipeWire + `Qwen3-ASR 0.6B INT8` + `Qwen3-4B-Instruct-2507`（Vulkan `llama-server`）。
- **待实机验证**：GNOME / KDE / Sway 等其他桌面环境、可选 `gtk4-layer-shell` feature。
- **已知限制**：桌面锁屏事件监听（`systemd-logind` / Wayland 锁屏协议）尚未接入，计划在后续版本补齐；离线退出（`SIGINT`/`SIGTERM`）与状态机清理已就绪。
