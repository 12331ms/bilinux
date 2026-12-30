# Changelog

本项目变更记录遵循 [Keep a Changelog](https://keepachangelog.com/zh-CN/1.1.0/) 风格，版本号遵循语义化版本。

## [0.2.0] - 2026-12-30

面向桌面端的全面 UI/UX 精修、性能提速与播放交互优化。

### Added

- **单击视频暂停/播放**：单击视频画面即可回收焦点（保留评论草稿）并切换暂停/继续，同时显示 OSD；双击全屏自动取消待触发单击（慢双击自动恢复播放态），静止零出帧。
- **评论热度/时间双轨缓存**：按评论目标独立缓存「热度」与「时间」列表、分页状态及滚动位置，切排序零重载且「xx 条评论」不闪烁，赞/踩、发新评、回复预览与删评跨双缓存同步。
- **视频简介增强**：普通视频简介 UP 区统一对齐直播间样式（48 px 头像与粉丝数），播放统计下方显示可点击复制的 14 px 等宽 BV 号。
- **直播间与「我的」入口增强**：直播间展示实时在线人数并以竖线分隔元数据；支持在「我的」历史记录预览中直接点击或右键新标签打开直播间。
- **独立「关于」页**：新增全彩应用图标与独立的关于页面，精简设置页入口。

### Changed

- **播放详情互动栏与三连体验**：点赞/投币/收藏与稍后再看/分享放大至网页端比例（28 px 图标、16/500 计数、48 px 热区、36 px / 2.5 px 三连环），窄宽自动整组换行右对齐；长按三连新增 280 ms 起充延迟，防止轻点误闪进度环。
- **OSD 统一发弹幕**：合并底栏弹幕输入与点播样式调节为单一发送按钮弹出层（所有宽度档与全屏常驻），并对齐图标视觉权重。
- **导航与弹出菜单统一**：加宽竖排导航轨与播放窗垂直标签栏（80 px 折叠 / 272 px 展开，参考 MD3 平板导航比例）；统一自定义弹出菜单与账号切换菜单；搜索主页分栏展示并统一各页搜索框样式；设置页默认展开分区目录。
- **未读红点与私信同步**：所有未读角标与圆点统一改为语义红，修正顶栏角标正圆形状并将竖排导航角标锚定到图标右上；私信页切回或活跃态收到新消息时事件驱动原地刷新会话列表与当前聊天记录。
- **HiDPI 清晰度与响应速度**：绕开 GTK 4.24 分数缩放下 `TextureScaleNode` 与裸头像的模糊问题，接入高分辨率封面与 3840×400 UP 主空间横幅（支持 WebP）；一次性初始化图标主题、并行化点播初始化、增加私信 LRU 缓存与延迟加载隐藏页，显著减少页面切换卡顿。
- **文档与发版流水线**：精简 README 预编译安装指引（直连最新 Releases、移除写死版本号与内部流程描述）；GitHub Release 自动提取 `CHANGELOG.md` 当版变更日志；补充 `ui_audit.py` 弹出菜单与视觉规范审计守卫。

### Fixed

- **竖屏播放画面过小与 OSD 不全**：优化简介统计行与评论输入工具栏折行以降低左右面板最小宽度，修复 `PortraitCapped` 窗口拉宽后宽度被锁死的问题，解析 `view` 接口 `dimension.rotate` 旋转维度，并新增 `< 380 px` 竖屏 OSD 档，在 200 px 窄宽下完整呈现全部核心控制按钮。
- **空间页与多行折叠**：修复空间页横幅弹簧折叠时的圆角与布局偏移；修复个人简介与视频简介按真实视觉总行数折叠（而非逐段计数）的问题；修复动态页 UP 头像栏滚动条遮挡。
- **libmpv 0.37 兼容与校验**：兼容 `libmpv 0.37` 的画面比例覆盖处理，统一 `.deb` 校验文件名格式。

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
