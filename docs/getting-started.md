# 安装与快速上手

本指南帮助你在 Linux Wayland 桌面上完成 MiaoType 的构建、模型准备、环境自检与开机自启配置。

> 目前实机已验证环境为 **CachyOS + Hyprland 0.57.2 + PipeWire**。其他 Wayland 桌面（GNOME / KDE / Sway）的基础内存草稿与显式复制流程可用，自动快投仍待实机验证。

---

## 1. 系统依赖

### 构建依赖

- Rust 工具链（`rustc` / `cargo`，项目使用 Rust 2024 edition）
- GTK4 开发包（4.12+，如 Arch/CachyOS 的 `gtk4`、Fedora 的 `gtk4-devel`、Ubuntu/Debian 的 `libgtk-4-dev`）
- `pkg-config`、`gcc` / `clang`

### 运行时依赖

| 组件 | 用途 | 是否必需 |
| --- | --- | --- |
| `pw-record`（PipeWire）或 `parecord`（PulseAudio） | 默认麦克风采集 | 必需（二选一，优先 `pw-record`） |
| `wl-copy` / `wl-paste`（`wl-clipboard`） | 剪贴板安全读写与只读 `PRIMARY` 选区 | 强烈推荐 |
| `hyprctl`（Hyprland）或 `wtype` | 窗口焦点/终端识别与单次 `Ctrl+v` 触发 | 开启自动粘贴时需要 |
| `libsherpa-onnx-c-api.so`（**2.x ABI**） | 本地运行 `Qwen3-ASR 0.6B INT8` | 本地听写必需（运行时动态加载） |
| `tar`、`bzip2`、`sha256sum` | 解压与校验自动下载的模型 | 使用 `models download` 时需要 |
| `llama-server`（来自 `llama.cpp`） | 运行本地整理小模型（Qwen3-4B / 1.7B） | 可选（不装也能纯规则离线听写） |

> 编译本身对 `sherpa-onnx`、`wtype`、`gtk4-layer-shell` **均无强依赖**；缺少外部工具时会在运行时明确提示并安全降级。

---

## 2. 从源码构建并安装

```bash
git clone https://github.com/MiaoForge/miaotype.git
cd miaotype

cargo build --workspace --release

mkdir -p ~/.local/bin
install -m755 target/release/miaotype target/release/miaotyped ~/.local/bin/
```

确认 `~/.local/bin` 已在你的 `PATH` 中：

```bash
which miaotype miaotyped
```

> 若系统已安装 `gtk4-layer-shell-0` 开发包并希望启用 layer-shell 锚定，可改用：
> `cargo build -p miaotype-app --release --features layer-shell`

---

## 3. 初始化配置

```bash
mkdir -p ~/.config/miaotype
cp config.example.toml ~/.config/miaotype/config.toml
```

配置文件默认启用严格校验（遇到未知字段会直接报错，避免拼写错误被静默忽略），且保存时会设为 `0600` 仅当前用户可读写。

---

## 4. 按需下载模型

MiaoType 内置 3 个经实测验证的模型条目，支持 `.part` 断点续传（HTTP Range `206`）、主备源回退及校验：

| 模型 ID | 类型 | 大小 | 适用场景 |
| --- | --- | --- | --- |
| `qwen3-asr-0.6b-int8` | ASR | 约 838 MiB | 必需 · 中英混排本地语音识别（`sherpa-onnx`） |
| `qwen3-4b-instruct-2507-q4_k_m` | LLM | 约 2.33 GiB | 推荐 · 纯指令无 `<think>` 延迟，适合独显/高配（内置 SHA-256 校验） |
| `qwen3-1.7b-q4_k_m` | LLM | 约 1.03 GiB | 轻量 · 适合核显或纯 CPU 笔记本 |

查看当前模型状态与默认存放目录（`$XDG_DATA_HOME/miaotype/models`，通常为 `~/.local/share/miaotype/models`）：

```bash
miaotype models list
```

下载语音识别模型与整理模型：

```bash
# 语音识别模型（GitHub Releases）
miaotype models download qwen3-asr-0.6b-int8

# 整理模型（主源 HuggingFace；国内网络推荐加 --mirror 优先走 hf-mirror.com）
miaotype models download qwen3-4b-instruct-2507-q4_k_m --mirror

# 核显或纯 CPU 笔记本可改下轻量档：
# miaotype models download qwen3-1.7b-q4_k_m --mirror
```

也可以在启动守护进程后，打开 `miaotype settings` → **本地模型**，在图形界面一键下载并实时查看进度条。

下载完成后，在 `~/.config/miaotype/config.toml` 中填好展开后的绝对路径（TOML 不展开 `~` 缩写）和动态库路径（若 `libsherpa-onnx-c-api.so` 不在系统库搜索路径中）：

```toml
model_dir = "/home/<your-user>/.local/share/miaotype/models/sherpa-onnx-qwen3-asr-0.6B-int8-2026-03-25"
# asr_runtime_lib = "/usr/local/lib/libsherpa-onnx-c-api.so"
```

---

## 5. 只读环境自检（`doctor`）

```bash
miaotype doctor
```

`miaotype doctor` **默认不会打开麦克风、也不会发起任何网络请求**，每一项都会诚实标注为 `READY` / `UNCONFIGURED` / `UNAVAILABLE` / `UNTESTED`。各项含义与常见处理方法见 [常见问题与排障](troubleshooting.md)。

你也可以先用演示模式预览各个界面，无需麦克风和模型：

```bash
miaotyped --demo-ui settings
# 可选：recording | processing | dispatched | pending | draft-normal | draft-multiline | draft-risk
# 设置页直达：settings | settings-style | settings-shortcuts | settings-glossary | settings-models | settings-general
```

---

## 6. 安装桌面入口（`.desktop`）与开机自启

### 桌面应用菜单入口

```bash
install -Dm644 packaging/desktop/miaotype.desktop ~/.local/share/applications/miaotype.desktop
install -Dm644 assets/icons/miaotype.svg ~/.local/share/icons/hicolor/scalable/apps/miaotype.svg
```

安装后即可在应用启动器中搜索 **MiaoType 喵言** 直接打开设置窗口。

### `systemd --user` 开机自动启动

仓库在 `packaging/systemd/` 下提供了不含任何私有路径的通用模板（使用 `%h` 表示用户主目录）：

```bash
mkdir -p ~/.config/systemd/user
cp packaging/systemd/miaotyped.service.example ~/.config/systemd/user/miaotyped.service

# 可选：若使用本地 llama-server 提供整理模型，一并复制并按需修改模型文件名与参数
cp packaging/systemd/miaotype-llm.service.example ~/.config/systemd/user/miaotype-llm.service

systemctl --user daemon-reload
systemctl --user enable --now miaotyped.service
# 如需同步启动本地整理模型服务：
systemctl --user enable --now miaotype-llm.service
```

启用后也可以直接在 `miaotype settings` → **快捷键与指令** 页面通过「开机自动启动」开关管理。

---

## 下一步

- 绑定快捷键与调整窗口规则：阅读 [配置与快捷键](configuration.md)
- 掌握日常听写、划词指令、风格调整与一键记词：阅读 [日常使用手册](usage.md)
