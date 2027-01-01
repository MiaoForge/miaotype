# MiaoType v0.1.4

本次更新将官方支持聚焦于 Linux 桌面，新增全新共享桌面设置与草稿客户端、一键下载推理后端与本地整理服务托管、长段防 LLM 回答漂移兜底、自适应改词/风格学习，以及更稳妥的 Hyprland 浏览器直贴体验。

## 一键开箱与桌面客户端

- **全新共享设置与草稿客户端**：Linux 安装包新增 `miaotype-desktop`（6 页设置窗）与 `miaotype-overlay`（草稿编辑器），保留原生 GTK 浮窗胶囊与完整回退路径；优化卡片分组层级、暗色细滚动条，并修复下载模型时切换设置页导致进度条丢失的问题。
- **推理后端一键下载与本地整理服务托管**：在「本地模型」页与 `miaotype models` 中新增 `sherpa-onnx`（Linux x64 共享库）与 `llama.cpp`（Vulkan / CPU `llama-server`）一键下载；下载完成后自动发现 `sherpa-onnx`，并支持一键启停本机回环 `miaotype-llm.service`（`127.0.0.1:18080`）与自动写入 `[polish]` 配置。
- **Hyprland 快捷键编辑**：设置页「快捷键与指令」支持直接录入、核对并保存受管的 Hyprland 快捷键绑定。

## 文字整理与自适应学习

- **长段多问句防胡答兜底**：本地整理请求改为 `<transcript>` 隔离封装，并新增确定性语义漂移校验；当本地模型在长口述中误切换为问答助手、大幅扩写或过度摘要时，自动丢弃漂移结果并无损回退到 Layer 1 原文。
- **多处改词与含糊误识学习**：支持单次提取一句话中的多处改词与局部片段对齐，粘贴后学习窗口延长至 30 秒；新增本地频次计数存储（仅存词条与次数，不存正文），高频纠错自动写入词表并热重载，同时仅向本机回环整理模型注入个人常见误识映射。
- **原处改词与表达习惯自动学习**：新增默认开启的 Linux AT-SPI2 原处改词学习（粘贴后 30 秒内免按 `Ctrl+C`，严格跳过密码框与终端）；自动从修改中学习高频删除的口癖词与安全风格范例，并在「表达风格」页提供透明展示与一键删除。

## 录音、投递与 Hyprland 优化

- **默认不限录音时长与尾帧排空**：录音上限默认改为不限时（仍支持手动选 30/60/120 秒），停止录音时排空尾段音频缓冲，减少尾字被截断。
- **浏览器与编辑器窗口级粘贴优化**：新增显式可选的 `window_level_paste` 开关；修复浏览器标签含 `Terminal` 标题被误判为终端、以及未读数/脏标记微变误触发切窗拦截的问题。
- **无损多 MIME 富文本剪贴板恢复**：在 Linux Wayland 上通过 `zwlr-data-control-v1` 对常见富文本剪贴板（如网页/编辑器复制的 `text/plain` + `text/html`，2 MiB 上限内）做粘贴前后无损备份与恢复；图片、文件与音视频剪贴板仍严格保护，绝不触碰 `PRIMARY` 或覆盖并发新复制。
- **`miaotype doctor` 自检增强**：新增 `hyprland_windowrules` 与 `atspi_inplace_learn` 只读检查项。

## 平台定位与验证说明

MiaoType 专注 Linux 平台的深度优化（不再主动维护 Windows / macOS 官方端，保留通用分层架构供社区按需扩展）。安装包提供 Linux x86_64 的 DEB、RPM、Arch Linux 包、AppImage 和 tar.gz，附 `SHA256SUMS`。

核心逻辑、客户端构建与隔离显示冒烟测试均已通过离线自动化验证；AT-SPI2 在各浏览器/Electron 应用中的原处读取、跨桌面锁屏/休眠、物理麦克风热插拔及外网一键下载链路仍需更多真实桌面环境持续验证。

[配置与快捷键](https://github.com/MiaoForge/miaotype/blob/v0.1.4/docs/configuration.md) · [使用手册](https://github.com/MiaoForge/miaotype/blob/v0.1.4/docs/usage.md)
