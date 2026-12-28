# Changelog

本项目变更记录遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/) 风格，版本号遵循语义化版本。

## [0.1.0] - 2026-12-28

首个公开发布版本。

### Added

- **零拷贝播放引擎**：基于 `libmpv` render API 的独立渲染线程与 dmabuf 导出；默认 `--video-path surface` 自管 `wl_subsurface` 呈现（稳态 `paints=0`），OSD/Toast 覆盖时自动切换 `GtkGraphicsOffload`，不可用或运行期故障时自动回退至 `GtkGLArea` 并恢复播放状态。
- **高性能弹幕引擎**：独立 `dm-compose` 线程（自有 EGL 上下文 + SDF 距离场图集 + fence fd）实现 240 Hz 视频时钟驱动弹幕；支持弹幕开关、密度/字号/透明度/区域调节、覆盖黑边、关键词/正则/用户屏蔽与 `libass` 兜底路径。
- **完整 Bilibili 桌面端体验**：首页推荐、热门与排行榜、分区浏览、动态（话题、图片查看器、专栏文集、多列虚拟化瀑布流）、直播与醒目留言（SC）、搜索、收藏夹、关注分组、历史记录、稍后再看、番剧/影视（PGC）、消息中心（系统通知与私信收发/撤回）、多账号切换与游客模式。
- **独立播放窗口与垂直标签栏**：可折叠垂直标签栏（240 px ↔ 64 px），单活跃 `mpv` 多标签本地断点切流，支持右键后台新标签/替换当前标签与中键快捷打开。
- **播放与桌面交互**：画面比例/缩放持久化、多 P 连播与字幕切换、自定义快捷键、自定义详情页布局、Telegram 风格倒计时撤销 Toast、内置 Material Symbols Rounded 图标与三档配色模式。
- **跨平台与打包工程**：GitHub Actions PR CI（`fmt` / `clippy` / `test` / `ui_audit`），以及支持 Ubuntu 24.04 LTS / Ubuntu 26.04 / Debian 13 `.deb`、Fedora 42 `.rpm` 自动构建验证与 GitHub Release + `SHA256SUMS` 发布的流水线，另附 Arch Linux `packaging/arch/PKGBUILD`。

### Changed

- **默认硬解与 GPU 选卡**：默认 `--hwdec nvdec,vaapi`（非 NVIDIA EGL 设备自动优先 `vaapi,nvdec`），选卡优先尊重合成器 `preferred_render_node`（同节点 NVIDIA 优先 `EGL_NV_device_cuda`）。
- **Wayland 兼容性**：接入 `zwp_linux_dmabuf_feedback_v1` 能力协商与异步 `params.create`（取代 `create_immed`），使用 `pread`（偏移 0）读取共享 `format_table` fd；按 Wayland display 缓存并复用 `wl_registry`。
- **`libmpv 0.37+` 兼容**：运行时跳过未知 `mpv` 选项并按 `mpv_client_api_version()` 适配 4/5 参数 `loadfile`。
- **CLI 与启动体验**：`-h` / `--help` 正常输出至 stdout 并退出 0；启动恢复会话失败时弹出中文 Toast 说明原因；明确标注 MSRV 为 Rust `1.92`。

### Security & Reliability

- 修复 `eglExportDMABUFImageQueryMESA` 多平面 `modifiers` 栈缓冲越界写；`fence_wait` 改用 2 s 有界超时；`GtkGLArea` 回调补充 `make_current()` 与 reparent 后视频轨恢复。
- HTTP 响应流式字节上限（JSON 16 MiB / 二进制 32 MiB / 文本 2 MiB），拒绝 HTTPS→HTTP 降级重定向，登录 Cookie 附加 `Secure`（`SESSDATA` 另附 `HttpOnly`）。
- Keyring 全局操作加 10 s 超时；`guest.json` 损坏/不可读时 fail-closed 保持游客态；6 处配置文件原子写改用唯一独占临时文件。
- 图片解码预检尺寸与内存预算且超限不回退；直播 `EventQueue` 增加 4 MiB 字节上限；弹幕正则限制 64 条 / 1024 字节源码 / 128 KiB 编译预算；`--live-mpv` 强制 `http(s)://` 主机校验与 `extra_opts` 白名单。
- 强化 `Error::Api`、`Error::Network`、`Session`、`RichTarget`、`UrlKind`、`ParsedInput`、`Route` 的 `Display`/`Debug` 脱敏。
- 移除 `fav.rs` 中的 GTK object data `unsafe` 访问；`malloc_trim` 添加 `#[cfg(target_env = "gnu")]` 门控；消除 `layout_config.rs` 单测中的进程级环境变量竞争。
