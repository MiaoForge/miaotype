# MiaoType v0.1.1

本次小版本重点补齐 **Linux 发行版原生安装包与便携 AppImage 自动化发布**，方便不同发行版用户直接安装或免安装体验。

## 发布产物（x86_64）

| 文件 | 适用环境 | 说明 |
| --- | --- | --- |
| `miaotype_0.1.1_amd64.deb` | Debian / Ubuntu 等 | 原生 `.deb` 包，含 `/usr/bin/miaotype{,d}`、桌面入口、图标与 `systemd --user` 单元 |
| `miaotype-0.1.1-1.x86_64.rpm` | Fedora / openSUSE / RHEL 系 | 原生 `.rpm` 包，目录与系统单元布局同上 |
| `miaotype-0.1.1-1-x86_64.pkg.tar.zst` | Arch Linux / CachyOS / Manjaro | 原生 pacman 安装包，安装后可直接 `systemctl --user enable --now miaotyped.service` |
| `MiaoType-0.1.1-x86_64.AppImage` | 通用 Linux Wayland 便携包 | 双击自动拉起后台进程并打开「喵言设置」；也支持 CLI 子命令 |
| `miaotype-linux-x86_64.tar.gz` | 手动安装与应用内更新 | 保持严格普通文件结构，供 `v0.1.0` 用户在 **通用 → 版本与更新** 中一键校验下载并升级至 `v0.1.1` |
| `SHA256SUMS` / `miaotype-linux-x86_64.tar.gz.sha256` | 校验文件 | 覆盖全部发布产物的 SHA-256 摘要 |

> **运行时说明**：发布产物在 `ubuntu-24.04` 环境中构建（需要 `glibc >= 2.39`），复用宿主机自带的 GTK4（`4.12+`）、PipeWire / PulseAudio 与 Wayland 剪贴板组件，不包含录音模型或 `libsherpa-onnx-c-api.so`（模型可在应用内或通过 `miaotype models download` 按需下载）。

## 安装与使用速览

### 原生发行版包（推荐）

- **Debian / Ubuntu**：`sudo apt install ./miaotype_0.1.1_amd64.deb`
- **Fedora**：`sudo dnf install ./miaotype-0.1.1-1.x86_64.rpm`
- **Arch / CachyOS**：`sudo pacman -U ./miaotype-0.1.1-1-x86_64.pkg.tar.zst`

安装后启用用户级开机自启（或直接在「喵言设置 → 通用」中切换）：

```bash
systemctl --user daemon-reload
systemctl --user enable --now miaotyped.service
```

### 便携 AppImage

```bash
chmod +x MiaoType-0.1.1-x86_64.AppImage
./MiaoType-0.1.1-x86_64.AppImage            # 启动后台服务并打开「喵言设置」
./MiaoType-0.1.1-x86_64.AppImage daemon     # 仅运行常驻守护进程 miaotyped
./MiaoType-0.1.1-x86_64.AppImage toggle     # 转发 CLI 子命令给 miaotype
./MiaoType-0.1.1-x86_64.AppImage --demo-ui settings  # 转发 -- 参数给 miaotyped
```

### 从 `v0.1.0` 升级

- 使用 `tar.gz` / `~/.local/bin` 安装的 `v0.1.0` 用户，可打开 **喵言设置 → 通用 → 检查更新**，通过 SHA-256 校验后自动完成 `v0.1.0 → v0.1.1` 原子升级。

## 变更清单

- 新增系统包专用用户级服务单元 `packaging/systemd/miaotyped.pkg.service`（`ExecStart=/usr/bin/miaotyped`），保留 `miaotyped.service.example` 供手动安装使用。
- 新增 `packaging/nfpm.yaml`，统一生成 `.deb`、`.rpm` 与 Arch `.pkg.tar.zst` 安装包。
- 新增 `packaging/appimage/AppRun` 与 GitHub Actions `AppImage` 打包流程（`APPIMAGE_EXTRACT_AND_RUN=1` 无 FUSE2 构建）。
- 升级工作区版本号至 `0.1.1`，并同步统一 `SHA256SUMS` 与 `miaotype-linux-x86_64.tar.gz.sha256` 校验产物。

## 已知边界与文档

- 实机验证环境：**CachyOS + Hyprland 0.57.2 + PipeWire**；其他桌面环境（GNOME / KDE / Sway）、桌面自动锁屏事件监听及发行版安装包实机安装测试仍待进一步验证。
- 完整文档与排障指引：[文档总索引](https://github.com/MiaoForge/miaotype/blob/main/docs/README.md) · [安装与快速上手](https://github.com/MiaoForge/miaotype/blob/main/docs/getting-started.md) · [常见问题与排障](https://github.com/MiaoForge/miaotype/blob/main/docs/troubleshooting.md)
