# 默认视频路径：自管子 surface 与呈现切换

> `--video-path surface`（默认）：视频进自管 `wl_subsurface`（`app/src/widgets/video_surface.rs`），弹幕进 dm-compose 线程的第二个子 surface（契约见 dm-compose），以及在自管呈现与 GTK 呈现之间切换的状态机（`app/src/presentation.rs`）、启动 / 运行时兜底。

## 适用场景

- 改 `video_surface.rs`、`presentation.rs`、`video_offload.rs` 里的 own 呈现分支（`set_own`、`fail_own`、`ensure_own` / `drop_own`）、`pages/player.rs` 的 `Presenter` 接线。
- 在播放页上方加任何 GTK 内容（OSD 控件、toast、对话框、浮层），或改 OSD 显隐。
- 改 `--video-path` 解析、默认值或兜底顺序。

## 必须

### 结构与缓冲

```text
自管呈现（下 → 上）                     GTK 呈现（下 → 上）
 GTK 主 surface                          GTK offload 视频子 surface ▽
 视频子 surface：XB24，与 offload 共用   弹幕子 surface（place_below(toplevel)）
   对齐几何与缓冲尺寸                    GTK 主 surface：OSD / toast，画面区是透明洞
 弹幕子 surface（place_above(视频)）      （自管视频子 surface attach null）
```

- 视频子 surface：dmabuf `wl_buffer`（XB24），desync，空输入区。弹幕子 surface（`dm_surface.rs`）：AB24 预乘，viewport 随 `cover_letterbox` 取对齐整格或画面（danmaku-frame），desync，空输入区；均由 dm-compose 画（dm-compose）。
- 自管与 GTK 呈现共用 `offload_geometry()` 的网格对齐矩形与设备缓冲尺寸（默认覆画面、`cover_letterbox` 时覆对齐整格）；黑边由 `GraphicsOffload` CSS 黑底画，OSD 切换 0 位移、0 槽位重建。
- 自管呈现时两个子 surface 都在 GTK 主 surface **之上**（niri 剔掉被盖住的主 surface）；不采用「降到主 surface 之下 + 透明洞」。
- 每个槽位经 dmabuf feedback 校验后异步 `create` 建 `wl_buffer` 并复用（`created` 后提交，`failed` 回退）；重分配销毁旧对象。attach 后持 `FrameRelease`，`release` 后归还；销毁时 retire 槽位。
- 视频只在 mailbox 交来新帧时 attach + commit（[硬规定 1](./frame-pacing.md)）。
- 事件：自己的 `EventQueue` 挂在 GTK 的连接上；主线程 glib fd 源（`prepare_read` → 零超时 poll 有数据才 `read` → `dispatch_pending`）、每次 GTK paint 后、每次 attach 前及 `set_own(false)` 切换前主动 `dispatch_pending()` 回收已释放槽位。不加周期定时器。
- 位置 / 层叠是父 surface 状态，随 GTK 下一次提交生效：需要父提交时（见下条）`force_next_commit`（可用时）+ `queue_draw` 一次；位置除 `size_allocate` 外还跟随帧时钟 `layout` 信号（只移动不改尺寸时不会 `size_allocate`）。
- 是否等父提交由纯函数 `view_change(old, new, attached, layout)` 决定：
  - 已挂缓冲时布局变化（`set_placement`）引起的任何 view 变化（位置、viewport destination 或 source，包括位置不变、只改尺寸，如横屏贴紧拖动、缩放）：子 surface 先 `set_sync`，位置、viewport 和缓冲随 GTK 那次父提交（同一帧重画兄弟面板）一起生效，调用方 `commit_own_view`（`force_next_commit` + `queue_draw`）。否则缩小时视频先缩、兄弟面板晚一帧，露出下面 `GraphicsOffload` 的 CSS 黑底。
  - 新帧（`attach`）引起的 view 变化：位置变了（旧缓冲曾居中显示）同上；位置不变（只是旧缓冲视图结束）随这一帧自己的提交 desync 生效，不要父提交。view 不变的普通帧一律 desync、不强制 GTK 提交（[硬规定 1](./frame-pacing.md)：静止播放不增加主 surface 提交）。
  - 未挂缓冲时只有位置变化需要父提交，不 `set_sync`。
  - GTK 下一次 `after-paint` 再 `set_desync` 并空提交一次子 surface（那次 paint 没提交父 surface 时，缓存的帧也不会滞留）。同步等待期间已挂上 `MAX_SYNCED_FRAMES`（2）帧仍没等到 paint（帧时钟停住）时，下一帧先 `set_desync` 再提交，不让缓存的帧占住渲染线程的槽；不加定时器。同步等待中 attach null（`clear`）先 `set_desync`，立即生效。
- 尺寸不符的旧缓冲（全屏 / 铺满窗口进出、缩放后，新尺寸帧还在渲染）：`VideoSurface` 记录当前已挂缓冲自身烘焙的 DAR（`buf_dar`，随该尺寸缓冲提交更新，并在尺寸切换时保留上一次 `placement` 的 `(buffer, dar)` 供在途旧帧复用），按 `Placement`、已挂缓冲尺寸与 `buf_dar` 算 viewport（`view_for`）：比例差 ≤ 1% 时铺满；否则全格模式旧缓冲按自身 `buf_dar` 裁掉旧黑边（即使新 `Placement` 因恢复贴紧裁切已将 `dar` 置为 `None`，仍继续裁旧缓冲黑边、不出现四面黑边闪缩），纯画面模式 `buf_dar = None` 不误裁，均按自身比例居中。新尺寸首帧在同次提交换回满目标 viewport。弹幕子 surface 仍按 `own_picture` 定位。
- 视频子 surface 在 `map` 时创建（弹幕子 surface 才能叠在它上面），`unmap` / `unrealize` 时销毁（desync，立即生效并归还全部槽）。

### 两种呈现

- **自管**：视频帧给视频子 surface，弹幕子 surface `place_above(视频子 surface)`；`VideoView` 不给 GTK 纹理。GTK 主 surface 播放时每秒 0 次重绘（`paints=0`）。
- **GTK**：视频走 offload 路径（`GraphicsOffload` ▽，覆盖黑边时扩到对齐整格，使主 surface 透明洞覆盖黑边），自管视频 attach null；弹幕子 surface `place_below(toplevel)`，叠在视频之上、OSD / toast 之下。
  - 弹幕子 surface 存在时 `DanmakuOverlay` 的 snapshot 只放一个覆盖自身的透明 color 节点：GSK 因此总把视频降到 ▽，否则只有不与画面重叠的 toast 时视频会升到 △ 盖住弹幕。节点不变时没有 damage。
  - GTK 呈现期间每次 GTK paint 之后（`after-paint`）重发一次 `place_below(toplevel)`（只是请求，随下一次父提交生效，不 flush、不 `queue_draw`）：GTK 重排自己的视频子 surface 时弹幕最多被盖住一帧。
  - GTK 主 surface 不随弹幕重绘：只在视频新帧与 OSD 变化时画。
- 由单一状态「视频上方有 GTK 内容」决定（`Presenter::set_cover`）：`Cover::Osd`（底栏 `visible`）、`Cover::Toast`（按所属窗口走 `toasts::any_on`/`watch_on`，主窗 toast 不影响播放窗）、运行时失败。任一成立 → GTK 呈现。
- 不算盖住：`adw::MessageDialog`（独立顶层窗口）、popover / tooltip（popup surface）。crate 只开到 libadwaita 1.4，没有 `AdwDialog` / `visible-dialog`。NavigationView 无转场、Stack 转场 None，被盖住的页面 unmap，子 surface 随之销毁。

### 切换状态机（`presentation.rs`：`Gtk → DmToOwn → VideoToOwn → Own → ToGtk → Gtk`）

允许几帧重叠，不允许出现空帧。弹幕子 surface 全程在画，切换只改它的叠放：`DanmakuOverlay::place_dm(DmPlace, placed)` 发叠放请求（`DmSurface::set_place`，同时 `Msg::Place` 给线程记诊断）并 `queue_draw`；请求帧之后的某一帧 `after-paint` 时（这次 GTK 提交已带上叠放）调用 `placed`，info `danmaku subsurface stacking applied`。新请求丢弃旧的 `placed`（不调用）；没有子 surface 时立即调用。叠放不变时 GTK 的空帧不提交（暂停时就没有别的提交），所以请求时必须强制下一帧提交：
  - 运行时 GTK ≥ 4.18：对窗口的 Wayland `GdkSurface` 调 `gdk_wayland_surface_force_next_commit`（`widgets/force_commit.rs`：首次需要时在已加载的进程里 `dlopen(NULL)` 查一次符号，缓存到进程结束；不打开 crate 的 `v4_18` 特性，编译期最低版本仍是 4.14），不制造 damage。
  - GTK < 4.18、查不到符号、surface 不是 Wayland，或 `BILINUX_FORCE_COMMIT=0`（调试用，只写在这里，不进界面；其他值或未设置 = 自动选择）：把透明节点高度在 `h` / `h − 0.5` 之间翻转一次，制造这一帧的 damage。
  - 每进程一行 info `danmaku stacking commit: force_next_commit` 或 `… place_flip (…)`（括号里写明是被环境变量强制，还是版本 / 符号不可用）。

- **GTK → 自管**：`DmToOwn` 请求 `AboveVideo`，应答后 → `VideoToOwn`：`VideoView::set_own(true)` → 自管视频帧提交后才丢 GTK 纹理 → `Own`。视频要等叠放，否则自管视频会盖住弹幕。没有弹幕层（libass 方式）或弹幕子 surface 不可用时直接 `VideoToOwn`。
- **自管 → GTK**（`ToGtk`）：`set_own(false)` 先 `dispatch_pending()` 再非阻塞重绘；GTK 首帧带 `force_next_commit`，保持 `own_presented=true` 直至 `after-paint` 或 50ms 单次兜底（防全屏遮挡帧时钟冻结；`after-paint`/反转/销毁即取消）才 `own.clear()`；完成后请求 `BelowMain` → `Gtk`。
- 中途反向：`DmToOwn` 想回 GTK → 直接 `Gtk` + `BelowMain`；`ToGtk` 想回自管 → 已发 `BelowMain` 走 `DmToOwn`，否则取消释放、丢弃待绘 GTK 纹理直回 `Own` / `VideoToOwn`。
- 切换复用对齐缓冲尺寸，非阻塞（`block_for_target=false`）重渲当前帧（暂停也出帧，0 槽位重建）；完成 info `video presentation switched presentation=own|gtk`（超时/兜底记 warn）。
- 弹幕由同一个子 surface 按同一 `DmClock` 连续画，切换不跳（见 [弹幕渲染](./danmaku-render.md)）。

### 兜底

- 每个 Wayland 显示连接只探测一次，主线程缓存 `wl_registry`、队列和能力，关闭时清除。绑定前非阻塞分发，子 surface 各用独立队列。非 Wayland 或缺必需全局对象退 offload，建 `VideoView` 失败退 GLArea。
- 子 surface 导入失败、dm-compose 初始化失败或 dm-compose / dm-sdf 退出走 `Presenter::fail`，永久改 GTK 呈现和位图弹幕。无原生 fence 时由 CPU 等待。
- 视频槽分配或 GTK 导入失败先撤自管层，再异步保存进度和暂停状态，卸载旧控件并等渲染线程释放 mpv 上下文，再建 GLArea，realize 后恢复播放并提示。
- `--video-path offload|glarea` 保留为手动兜底 / A/B 对照。
- 渲染方式「兼容」（`danmaku.json` 的 `render: "compat"` 或 `BILINUX_DM_RENDER=compat`）：建页即不用自管视频子 surface（不 probe），视频走 GTK 呈现（`--video-path glarea` 时仍是 GLArea），弹幕走 GTK 位图层。自管视频叠在 GTK 主 surface 之上会盖住 GTK 弹幕层，两者不能同时用。规则见 [弹幕渲染](./danmaku-render.md)。

### 成本（2026-11-03，全屏 1707×1067、240 Hz、缩放 1.5，1080p60 + 约 86 条，任务 历史测量记录）

| 轮 | 播放器 CPU | niri CPU | GPU W |
|---|---|---|---|
| mpv + 同一份 ASS | 16.0 | 7 | 10.3 |
| B0 默认，无弹幕 | 8.0 | 7 | 11.4 |
| B0G offload，无弹幕 | 9.0 | 11.5 | 11.5 |
| B2 默认，弹幕 | 14.0 | 19 | 12.7 |
| B2G offload，弹幕 | 18.0 | 23 | 14.2 |

- 固定 `wl_buffer` 去掉了 niri 每帧导入 / 销毁 dmabuf（B0 niri 与 mpv 持平）。仍是 niri 合成而非扫描输出：渲染线程导出的 modifier 是压缩 block-linear，primary 平面不接受。

### 已知限制（已接受）

- GTK 呈现下（OSD 或 toast 可见）拖动改窗口尺寸时，GTK 每一步都整窗重画（paint 平均 6–8 ms）。弹幕由 dm-compose 画、不经 GTK 帧时钟；兜底路径的 GTK 位图层在这种拖动下降到约 95–110 帧 / 秒（2026-11-03）。

## 禁止

- 让自管子 surface 在 GTK 内容可见时继续呈现，或在某个控件里单独判断「是否盖住视频」绕开 `Presenter`。
- 新增盖在视频上的 GTK 内容而不接入 `Cover`（toast 的接法见 控件与页面）。
- 切换时先撤旧侧再等新侧出帧（会露底 / 出现无弹幕的帧）；切换时让弹幕子 surface attach null。
- GTK 呈现时让弹幕层回到 GTK 帧时钟上画，或去掉透明节点 / paint 后的 `place_below`。
- 用定时器、帧时钟驱动视频子 surface 的提交；在主线程上抢读连接（必须走 `prepare_read` 协议）。
- 给子 surface 非空输入区域（OSD 会唤不出）。
- 运行时失败后再尝试切回自管。

## 验证

- `BILINUX_STATS=1`：自管呈现播放时 `paints=0`、renders = 片源帧率；两种呈现下 `dmp` ≈ 刷新率（弹幕子 surface 提交数）；每次切换一行 `danmaku subsurface stacking applied` 和 `video presentation switched`。`cargo test -p bilinux force_commit`：环境变量与版本门控。`cargo test -p bilinux video_surface`：旧缓冲的 viewport（竖屏进 / 出全屏、未知 DAR、同比例铺满）、`view_change`（只改尺寸的布局变化同步等父提交，普通帧和只结束旧视图的帧不要父提交）。上屏：横屏贴紧来回拖动分割条（尤其往小拖）视频边缘不闪黑边。
- `GDK_DEBUG=offload`：GTK 呈现时 `Attaching ▽`、0 个 🗙。
- Xvfb（X11）冒烟：自动退回 offload / glarea、不崩。
- 上屏（用户安排）：`scripts/accept/dm-baseline-fullscreen.sh --only M,B0,B2,B1`（`B0G` / `B2G` 为 offload 对照），`scripts/probes/plane_fb.sh` 看 primary 平面 FB_ID；目测 OSD 显隐、toast、窗口化详情页、拖动改尺寸、全屏切换、弹幕开关时无闪烁、无露底、弹幕不跳、控制条能唤出。

## 相关

- [出帧硬规定](./frame-pacing.md)
- dm-compose 弹幕子 surface、[弹幕渲染](./danmaku-render.md)、弹幕位图缓存与拖动冻结
- offload 路径（GTK 呈现）、GLArea 兜底路径
- OSD、线程模型、生命周期
