<p align="center">
  <img src="./docs/images/banner.webp" width="100%" alt="bilinux — 专为 Linux（Wayland）打造的原生高性能第三方 Bilibili 桌面客户端">
</p>

**专为 Linux（Wayland）打造的原生高性能第三方 Bilibili（B站/哔哩哔哩）桌面客户端**

*A native, performance-first third-party Bilibili desktop client for Linux (Wayland), built with Rust, GTK4, libadwaita, and libmpv.*

> **声明 / Disclaimer**
>
> 此项目（bilinux）是个人为了兴趣而开发，仅用于学习和测试，请于下载后 24 小时内删除。
> 所用 API 皆收集自哔哩哔哩官方网站公开端点，不提供任何破解或付费绕过内容，不提供批量爬取与下载功能。
> 本项目与哔哩哔哩官方无任何隶属、授权或合作关系，感谢使用。

## 核心特性

### 1. 原生、轻量与高性能

- **非套壳网页**：采用原生 Rust、GTK4 / libadwaita 与 `libmpv` 构建，界面流畅、响应迅捷，告别浏览器与套壳客户端的高内存与高风扇噪音。
- **硬件加速与高刷弹幕**：自动适配 NVIDIA / AMD / Intel 硬件解码；在高刷新率显示器上弹幕平滑滚动，静态界面与后台驻留时几乎零额外开销。
- **跨环境无缝运行**：在支持的 Wayland 合成器（如 `niri`、GNOME、Hyprland、Sway、KDE Plasma）上自动启用低开销零拷贝路径，其余环境自动无感切换至兼容渲染路径。

### 2. 独立播放窗口与垂直标签页

- **独立播放窗口**：播放视频时，可以在主窗口继续浏览推荐、搜索视频。
- **垂直标签页**：用鼠标中键在新标签页打开视频，或右键选择在后台打开或替换当前标签页。每个标签页都保留各自的播放进度。

### 3. 完整功能

- **日常浏览全覆盖**：首页推荐、热门与排行榜、分区浏览、动态、直播与醒目留言（SC）、搜索、收藏夹、关注与分组、历史记录、稍后再看、番剧/影视以及消息中心。
- **多账号与游客模式**：支持扫码登录、多账号切换与独立游客浏览模式。

## 播放性能对比

三款播放器依次全屏播放[同一段视频](https://www.bilibili.com/video/BV1kMxM6FECM)，均选择 **1080P 60 帧**、1 倍速。测试使用 CachyOS、niri 和 RTX 4060 Laptop GPU，屏幕为 2560 × 1600、240 Hz，缩放 1.5 倍。

| 播放器 | 弹幕 | 播放器 CPU | 合成器 CPU（niri） | GPU 功耗 |
|---|---|---:|---:|---:|
| **bilinux** | 关闭 | 10.0% | 6.5% | 11.6 W |
| 独立 mpv | 关闭 | 9.0% | 7.0% | 13.3 W |
| B 站客户端（Linux 移植版） | 关闭 | 143.5% | 18.0% | 9.9 W |
| **bilinux** | 开启（240 Hz） | 21.0% | 18.0% | 14.4 W |
| 独立 mpv | 开启（ASS） | 28.0% | 7.0% | 13.2 W |
| B 站客户端（Linux 移植版） | 开启（正常密度） | 193.9% | 18.0% | 10.8 W |

CPU 占用以单个逻辑核心为 100%。GPU 功耗为整张独显的读数，桌面空闲时约 4.6 W。各端弹幕过滤和显示数量不同，建议用关闭弹幕的结果比较视频播放开销。详见[测试条件与逐秒数据](./docs/architecture/perf-measurement.md#三端全屏实测)。

## 安装

### 软件源安装（推荐，支持包管理器自动更新）

配置一次官方静态软件源（说明页面见 <https://12331ms.github.io/bilinux/>）后，后续可通过系统包管理器自动获取新版本：

- **Ubuntu 24.04 LTS / Ubuntu 26.04 / Debian 13 (Trixie)（APT）**

  将下面命令中的 `<suite>` 替换为 `ubuntu24.04`、`ubuntu26.04` 或 `debian13`：

  ```bash
  sudo mkdir -p /etc/apt/keyrings
  curl -fsSL https://12331ms.github.io/bilinux/gpg.asc | sudo tee /etc/apt/keyrings/bilinux.asc >/dev/null
  curl -fsSL https://12331ms.github.io/bilinux/apt/bilinux-<suite>.sources | sudo tee /etc/apt/sources.list.d/bilinux.sources >/dev/null
  sudo apt update && sudo apt install bilinux
  ```

- **Fedora 42（DNF）**（`mpv-libs` 需先启用 RPM Fusion Free）

  ```bash
  sudo curl -fsSL https://12331ms.github.io/bilinux/rpm/bilinux.repo -o /etc/yum.repos.d/bilinux.repo
  sudo dnf install bilinux
  ```

### 预编译安装包

前往 [GitHub Releases](https://github.com/12331ms/bilinux/releases/latest) 下载对应发行版的最新安装包（可选同时下载 `SHA256SUMS` 校验完整性），在下载目录执行：

- **Ubuntu 24.04 LTS / Ubuntu 26.04 / Debian 13 (Trixie)（`.deb`）**

  下载对应系统后缀（`ubuntu24.04` / `ubuntu26.04` / `debian13`）的安装包后安装：

  ```bash
  sha256sum -c --ignore-missing SHA256SUMS
  sudo apt install ./bilinux_*_amd64.deb
  ```

- **Fedora 42（`.rpm`）**（`mpv-libs` 需先启用 RPM Fusion Free）

  ```bash
  sha256sum -c --ignore-missing SHA256SUMS
  sudo dnf install ./bilinux-*.x86_64.rpm
  ```

- **Arch Linux / CachyOS / EndeavourOS（预编译 `.pkg.tar.zst` 或本地打包）**

  AUR 当前暂停新账号注册，恢复后将补充上架；现可直接下载预编译包安装：

  ```bash
  sha256sum -c --ignore-missing SHA256SUMS
  sudo pacman -U ./bilinux-*-x86_64.pkg.tar.zst
  ```

  也可以克隆仓库后使用内置 `packaging/arch/PKGBUILD` 本地打包安装：

  ```bash
  cd packaging/arch
  makepkg -si
  ```

### 从源码构建

最低 Rust 版本（MSRV）：**Rust 1.92**（`edition = "2024"`）。

#### 1. 安装系统依赖

- **Arch Linux / CachyOS**

  ```bash
  sudo pacman -S --needed gtk4 libadwaita mpv glib2 pkgconf base-devel
  ```

- **Ubuntu 24.04+ / Debian 13+**

  ```bash
  sudo apt install build-essential pkg-config libglib2.0-dev-bin libgtk-4-dev libadwaita-1-dev libmpv-dev
  ```

- **Fedora**（`mpv-libs-devel` 需先启用 RPM Fusion Free）

  ```bash
  sudo dnf install gcc pkgconf-pkg-config glib2-devel gtk4-devel libadwaita-devel mpv-libs-devel
  ```

#### 2. 编译与安装

```bash
cargo build --release -p bilinux
sudo install -Dm755 target/release/bilinux /usr/local/bin/bilinux
sudo install -Dm644 app/packaging/io.github._12331ms.Bilinux.desktop /usr/local/share/applications/io.github._12331ms.Bilinux.desktop
sudo install -Dm644 app/packaging/io.github._12331ms.Bilinux.svg /usr/local/share/icons/hicolor/scalable/apps/io.github._12331ms.Bilinux.svg
```

## 运行说明

- **渲染与硬解参数**：默认自动选择硬件解码（NVIDIA 优先 `nvdec`，非 NVIDIA 优先 `vaapi`）及最佳渲染路径；排障时可手动指定 `--hwdec <nvdec,vaapi|nvdec|vaapi|vulkan|auto|no>` 或 `--video-path <surface|offload|glarea>`。
- **钥匙环服务**：登录功能依赖可用的 Secret Service（推荐 `gnome-keyring` 或 `kwallet6`）；无钥匙环时仍可使用游客模式浏览与播放。
- **常用命令行**：

  ```bash
  bilinux --help
  bilinux --version
  bilinux BV1xxxxxxxxx                        # 直接打开点播视频
  bilinux https://live.bilibili.com/12345    # 直接打开直播间
  ```

  诊断开关：环境变量 `BILINUX_STATS=1` 可按秒打印帧率与渲染统计；`BILINUX_DM_RENDER=auto|compat|ass` 可切换弹幕渲染模式。

## 仓库结构

- `app/` — GTK4 / libadwaita 桌面应用（页面、控件、独立播放窗口、图标与桌面资源）
- `crates/player/` — `libmpv` 封装、独立渲染线程、弹幕合成与日志脱敏
- `crates/bili-api/` — Bilibili 接口客户端、登录与会话、WBI 签名与钥匙环存储
- `crates/bili-live/` — 直播弹幕 WebSocket 与有界事件队列
- `crates/danmaku/` — 点播弹幕解析、排轨与屏蔽规则过滤
- `packaging/` — 多发行版打包配置（`deb/`、`rpm/`、`arch/PKGBUILD`）
- `docs/` — 架构契约、性能测量口径与 UI 设计规范（见 [docs/README.md](./docs/README.md)）
- `scripts/` — 自动化验收、UI 审计、性能采样与打包验证脚本

## 文档与贡献

- 工程规范与文档索引：[docs/README.md](./docs/README.md)
- 贡献指南与本地门禁：[CONTRIBUTING.md](./CONTRIBUTING.md)
- 代理 / 自动化协作契约：[AGENTS.md](./AGENTS.md)
- 安全问题报告：[SECURITY.md](./SECURITY.md)
- 变更记录：[CHANGELOG.md](./CHANGELOG.md)

## 许可证与第三方致谢

- 本项目以 **[GNU General Public License v3.0 or later (GPL-3.0-or-later)](./LICENSE)** 开源。
- 感谢 [PiliPlus](https://github.com/bggRGjQaUbCoE/PiliPlus) 为部分功能和交互设计提供灵感。
- 内置界面图标来自 Google [Material Symbols](https://fonts.google.com/icons) Rounded，遵循 **Apache License 2.0**（见 [app/assets/icons/LICENSE](./app/assets/icons/LICENSE) 与 [app/assets/icons/README.md](./app/assets/icons/README.md)）。
- 感谢 [mpv / libmpv](https://mpv.io/)、[GTK](https://www.gtk.org/)、[libadwaita](https://gnome.pages.gitlab.gnome.org/libadwaita/) 及相关 Rust 生态社区。
- 感谢 [LINUX DO](https://linux.do/) 社区提供的推广和交流平台。
