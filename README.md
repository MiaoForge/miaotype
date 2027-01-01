<p align="center">
  <img src="assets/icons/miaotype.svg" width="88" alt="MiaoType icon" />
</p>

<h1 align="center">MiaoType 喵言</h1>

<p align="center">
  独立于输入法框架的 Linux Wayland 本地语音草稿工具。<br />
  <strong>少改字、不改意图、诚实可控地投递。</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0-7B68FF?style=flat-square" alt="License: MIT/Apache-2.0" />
  <img src="https://img.shields.io/badge/Built%20with-Rust%20%26%20GTK4-5E6AD2?style=flat-square" alt="Built with Rust & GTK4" />
  <img src="https://img.shields.io/badge/Platform-Linux%20Wayland-34D399?style=flat-square" alt="Platform: Linux Wayland" />
  <img src="https://img.shields.io/badge/Privacy-Local--First-0F172A?style=flat-square" alt="Local-First" />
</p>

<table>
  <tr>
    <td width="50%" align="center">
      <img src="docs/assets/settings-overview.png" alt="MiaoType 总览与最近 7 天听写统计" /><br />
      <sub>总览与本地 7 天统计（不存原文）</sub>
    </td>
    <td width="50%" align="center">
      <img src="docs/assets/settings-style.png" alt="MiaoType 表达风格双滑块与实时预览" /><br />
      <sub>表达风格双维度与实时预览</sub>
    </td>
  </tr>
</table>

---

## 为什么选择 MiaoType？

很多语音工具要么要求你更换整个输入法，要么喜欢替你“润色成公文”、吞掉否定词，甚至直接把没检查的话发出去。

MiaoType 只做一件事：**把你说的中英混排口语，稳妥地变成可编辑的文字草稿**——发不发送永远由你决定。

| 你口述的原话 | MiaoType 输出 | 守护了什么 |
| --- | --- | --- |
| `呃，把这个超时改成 15 秒，不，50 秒。` | `把这个超时改成 50 秒。` | 合并明确改口，去掉纯犹豫口癖 |
| `超时设 15 秒还是 50 秒，先不定。` | `超时设 15 秒还是 50 秒，先不定。` | 完整保留未决分支，绝不替你拍板 |
| `把维瓦多里的 system verilog 约束导到 xdc。` | `把 Vivado 里的 SystemVerilog 约束导到 XDC。` | 个人词表规范中英混排术语与大小写 |
| `staging 15 秒，prod 50 秒`（若模型误互换数字） | 自动拦截快投，弹出 **⚠ 风险提示** 抽屉并支持 `Tab` 切回原文 | 防止关键数字、单位、否定词被静默改错 |

---

## 核心特性

- **100% 本地离线、零输入法耦合**：不写 Fcitx5 / IBus / Rime 插件，不干扰现有打字习惯；本体轻量（release 二进制约 7 MB 级），语音识别与整理模型按需下载。
- **可调表达风格与自然排版**：通过「语言精炼度 × 语气严谨度」双滑块调整风格，支持按整段语义自然分段、显式列举与直接引述加引号，且绝不在段尾擅自补总结句。
- **改口可整理、关键意图有兜底**：合并明确的口语改口，同时比对数字、单位、否定词、约束词与实体配对；一旦发现可疑改动，立即转为待取草稿并展示原文对比，一键 `Tab` 即可切回原文。
- **划词语音指令与本地快问**：选中文本后按 `右 Alt + Space` 即可口述翻译、改写或解释（只读系统选区，结果展开在草稿条中，绝不盲目覆盖原选区）；无选区时也可开启可选的本地离线快问。
- **大词表可搜索字典 + 一键记词**：内置支持实时搜索、筛选（`全部` / `纠错` / `热词`）的统一字典视图；在草稿条改错词后可点 `+ 记词`，直出粘贴后 10 秒内复制改词也会轻提示记住，修改自动保存并即时生效。
- **草稿条追说修改（`Alt+R`）与桌面深度集成**：待取草稿支持追说一句修改指令（仅限本地回环模型，取消无损恢复）；自带原生 SNI 系统托盘（内置 32×32 ARGB32 兜底图标）、Waybar JSON 状态流、麦克风选择与热插拔回退、真实 `systemd-logind` 锁屏清理以及可选 MPRIS 暂停与 XDG Portal 全局快捷键。
- **6 页原生 GTK4 设置窗与在线更新**：包含「总览 / 表达风格 / 快捷键与指令 / 个人词表 / 本地模型 / 通用」，内置模型断点续传下载器、`systemd --user` 开机自启、环境自检以及手动触发的 SHA-256 校验更新器。

---

## 3 分钟快速上手

```bash
# 1. 构建并安装到 ~/.local/bin
cargo build --workspace --release
install -Dm755 target/release/miaotype target/release/miaotyped ~/.local/bin/

# 2. 准备配置文件与模型（国内网络可给大模型加 --mirror）
mkdir -p ~/.config/miaotype
cp config.example.toml ~/.config/miaotype/config.toml
miaotype models download qwen3-asr-0.6b-int8
miaotype models download qwen3-4b-instruct-2507-q4_k_m --mirror  # 轻量笔记本可选 qwen3-1.7b-q4_k_m

# 3. 只读检查环境状态（不会开麦、不会联网）
miaotype doctor

# 4. 启动守护进程并打开设置窗口
miaotyped &
miaotype settings
```

> 完整的系统依赖、`sherpa-onnx` 与 `llama-server` 准备、`.desktop` 入口及 `systemd --user` 自启步骤，请查看 [安装与快速上手](docs/getting-started.md)；Hyprland Lua / 经典 `.conf` 快捷键与窗口规则示例见 [配置与快捷键](docs/configuration.md)。

---

## 常用快捷键速查

### 全局双键（推荐绑定）

| 快捷键 | 命令 | 作用 |
| --- | --- | --- |
| `右 Alt` | `miaotype toggle` | 开始 / 结束纯听写；有收起态待取草稿时直接展开 |
| `右 Alt + Space` | `miaotype command` | 划词语音指令（有选区）或本地离线快问（无选区） |
| `Super + F8`（可选） | `miaotype settings` | 打开「喵言设置」窗口 |

### 草稿条内键盘操作

| 按键 | 作用 |
| --- | --- |
| `Enter` | 按草稿条主按钮执行。允许粘贴时等待焦点归还并复检后单次粘贴，其他情况复制全文 |
| `Shift + Enter` | 在草稿条内换行 |
| `Tab` | 在整理版与说话原文之间一键切换 |
| `Alt + R` | 在草稿条内追说一句修改指令（仅限本地回环模型；支持 `Alt + Z` 撤销最近一次追说） |
| `Alt + Z` | 撤销最近一次追说修改，恢复追说前的草稿文本与风险状态 |
| `Ctrl + C` | 有选区仅复制选区（保留草稿）；无选区复制全文并收起 |
| `Esc` | 丢弃当前草稿并隐藏 |

---

## 文档导航

### 用户指南

| 文档 | 内容 |
| --- | --- |
| [文档总索引](docs/README.md) | 全部用户指南与设计文档入口 |
| [安装与快速上手](docs/getting-started.md) | 系统依赖、构建安装、模型下载、`.desktop` 与 `systemd --user` 自启 |
| [日常使用手册](docs/usage.md) | 听写与草稿条、表达风格、划词指令、可搜索词表与本地统计（图文） |
| [配置与快捷键](docs/configuration.md) | `config.toml` 全字段说明、Hyprland Lua / `.conf` 绑定与窗口规则、服务调优 |
| [常见问题与排障](docs/troubleshooting.md) | `doctor` 状态说明、USB 麦灵敏度、终端/剪贴板保护与本地模型回退 |

### 产品与架构文档

| 文档 | 内容 |
| --- | --- |
| [产品需求文档（PRD）](docs/prd-zh.md) | 产品目标、核心规则（R01–R09）与目标应用矩阵 |
| [技术架构设计](docs/design-zh.md) | 状态机、三层文字管线、诚实投递模型与安全边界 |
| [桌面功能需求](docs/desktop-features-zh.md) · [桌面架构设计](docs/desktop-design-zh.md) · [任务与验收](docs/desktop-goals-zh.md) | 专注 Linux 体验，同时保持共享 UI 与平台适配层解耦，便于社区按需扩展其他平台。另见 [Linux 共享客户端试用与验收](docs/desktop-linux-zh.md) |
| [功能支持清单](docs/features-zh.md) | 逐项功能状态、启用条件与实测范围 |
| [示例配置](config.example.toml) | 无私有路径的标准 TOML 配置模板 |
| [开发协作规范](AGENTS.md) | 代码约定、验证清单与行为红线 |

---

## 当前支持矩阵与隐私承诺

### 支持状态

| 项目 | 当前状态 |
| --- | --- |
| **CachyOS + Hyprland 0.57.2 + PipeWire** | **已实机验证**（`Qwen3-ASR 0.6B INT8` + `Qwen3-4B-Instruct-2507` Vulkan `llama-server`、原生 `send_shortcut` 单次快投、双窗焦点隔离、动态声波与一键记词热加载） |
| **Sway / Niri / River（wlroots 合成器）** | **待实机验证**（无 `hyprctl` 时焦点视为不确定并保守降级待取草稿；手动复制与 `wtype` 回退可用） |
| **GNOME / KDE Plasma（Wayland）** | **待实机验证**（可绑定薄 CLI 或启用 XDG `GlobalShortcuts` Portal；默认待取草稿 + 手动复制基线可用） |
| **可选 `gtk4-layer-shell` feature** | **GitHub Actions CI 自动编译与 clippy 校验**（默认构建使用无边框浮窗，启用此特性需安装对应系统库） |
| **Windows / macOS** | **不主动官方支持**（在这两个平台上，我们认为微信输入法已经做得更好，没有必要重复造轮子；核心运行时与共享界面仍保持通用分层，欢迎有兴趣的社区开发者自行适配） |
| **桌面锁屏自动清理监听** | 已接入 `systemd-logind` 锁屏/休眠监听（先订后查、唤醒查询失败 fail-closed；启动时无可用 logind 会话则仅允许手动取稿并定期重试）；更多桌面实机验证待补 |

> **平台定位说明**：MiaoType 现阶段专注于 **Linux** 平台的日常听写体验与深度优化。如果你主要使用 Windows 或 macOS，建议直接尝试**微信输入法**等成熟方案。同时我们会继续把核心运行时、状态机和平台适配边界做得尽量通用，方便将来有需要的开发者扩展支持其他系统。

### 隐私与安全承诺

- **默认不出机**：录音识别与可选文字整理默认在本地运行；非回环地址必须显式开启 `allow_remote = true`，且划词指令与离线快问仅允许发往本地回环模型。远端整理时也不会泄露未出现在当前句子中的个人词表。
- **不存音频与正文**：默认不落盘保存录音、转写原文或窗口标题；总览统计仅记录每日聚合作业字数、次数与估算时长。
- **不污染 `PRIMARY`、绝不自动回车**：划词指令对 `PRIMARY` 严格只读；任何自动粘贴绝不附加回车提交，且遇到终端、切窗、风险提示或图片/文件剪贴板时保守落入待取草稿。

---

## 开发与评测

- 自动化检查：`cargo test --workspace`、`cargo clippy --workspace --all-targets -- -D warnings` 与 `cargo fmt --all --check`。
- 仓内文字质量与延迟评测可使用 `miaotype-eval`（仅用于开发验证，不作为稳定公开 CLI，输出不含正文与密钥）。

## 许可证与贡献

本项目采用 [MIT](LICENSE-MIT) 或 [Apache-2.0](LICENSE-APACHE) 双许可证发布。欢迎在保持隐私边界与离线可测性的前提下提交 Issue 或 PR，提交前请先阅读 [AGENTS.md](AGENTS.md)。
