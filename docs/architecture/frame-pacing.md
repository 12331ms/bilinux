# 出帧硬规定

> 一切涉及视频区、弹幕或界面动画的改动（`app/`、`crates/player` 渲染相关文件）。这是本项目存在的理由：用比浏览器和官方客户端低得多的成本看 B 站。违反本文件的改动，功能再好也不合入。

## 适用场景

- 改视频控件、渲染线程、mpv render 调用、弹幕、OSD 或任何界面动画之前必读。
- 判断一项改动会不会增加出帧次数或每帧绘制成本时。

## 必须

- 这些规定依据的实测成本（出帧次数决定大部分成本、合成器每呈现一帧的开销、各方案的 CPU 数字）在 出帧成本模型。估算或论证一项改动的成本时读它。

### 三条硬规定

1. **视频区只在 libmpv 通知有新帧时重绘。** 链路是：`mpv_render_context_set_update_callback`（在 mpv 自己的线程里被调用，只做唤醒）→ 拥有 render context 的线程（surface / offload 路径是渲染线程；GLArea 路径是 GTK 主线程，经 glib 投递）调用 `mpv_render_context_update()`，返回值包含 `MPV_RENDER_UPDATE_FRAME` 时才渲染 → 主线程只对视频控件 `queue_draw()` / `queue_render()`，或在自管呈现时把新帧 attach + commit 到视频子 surface（不经过 GTK 帧时钟）。呈现切换允许按新缓冲尺寸重渲一次当前帧（同改尺寸）。唤醒要合并：上一次还没处理完时不重复投递（投递模式见 线程模型）。
   - **弹幕层例外**：弹幕层（默认路径两种呈现都是 dm-compose 弹幕子 surface，由自己的 frame callback 驱动；兜底路径是 `DanmakuOverlay` 的 tick；同一门控）可以按显示器刷新重绘，tick callback 只在「弹幕开 + 正在播放且不在卡缓存 + 窗口已映射 + 屏幕上有弹幕或下一条即将开始」时存在，条件不成立就移除。弹幕层重绘不能带动视频重渲（每秒 renders 仍 = 片源帧率），也不能让 offload 降级。契约见 [弹幕渲染](./danmaku-render.md)。
2. **弹幕位置按视频时钟计算**（mpv 的播放位置），不按墙钟时间。位置从锚点外推、按 `time-pos` 平滑修正；帧时钟只决定什么时候画、画在哪个呈现时刻，不累加帧间隔、不单独推进位置。
3. **普通界面**（列表滚动、页面切换动画）可以跟随 240Hz，这是想要的跟手感；但静止时必须完全不出帧，而且界面动画不能连带视频区一起重绘。普通界面动效只能是一次性的，驱动方式、参数与持续动画限制见 视觉规范。

## 禁止

- 用 `gtk_widget_add_tick_callback`、`adw::TimedAnimation`、定时器或任何按帧时钟触发的动画去驱动视频，或推进弹幕**位置**（硬规定 2）。弹幕层只能按硬规定 1 的例外用 tick callback 决定重绘时机。
- 用 WebView / WebKit 渲染任何播放相关的内容。
- 降低显示器刷新率、给整个程序或浏览器限帧 —— 用户已经明确拒绝。
- 调试时擅自切换显示模式。

## 验证

- 测「静止 `paints` 为 0」时让输入框失焦（单击视频）或等光标停止闪烁：获得焦点的 `GtkText` / `GtkTextView` 用 tick callback 画光标闪烁，最后一次按键后 `gtk-cursor-blink-timeout`（默认 10 s）内每个刷新都出帧（2026-11-17 实测，见 @ 联想列表）。 这是 GTK 标准行为，不带动视频重渲（实测 `renders=0`），用户已接受保留（2026-11-17），不要为此关闭或缩短闪烁。
- `BILINUX_STATS=1` 下播放时每秒 `renders` = 片源帧率（libass 兜底路径弹幕开启时为弹幕目标帧率），暂停时为 0；弹幕层的重绘看 `dmp=` 列：播放且有弹幕时 ≈ 显示器刷新率，暂停、卡缓存、弹幕关或屏幕上无弹幕时为 0。`paints` 是窗口帧时钟的出帧次数：GTK 呈现且弹幕层运行时 ≈ 刷新率，自管呈现时播放中为 0。
- 改动渲染路径时：按 [测量规则](./perf-measurement.md) 给出改动前后的 CPU / GPU 功率数据，屏幕上只有一个窗口。
- `scripts/accept/m0.sh` 通过。

## 相关

- 出帧成本模型
- [默认视频路径（自管子 surface）](./video-surface.md)、offload 路径、GLArea 兜底路径
- dm-compose
- [解码与显卡](./decode-and-gpu.md)
- [弹幕渲染](./danmaku-render.md)、libass 兜底路径
- OSD 出帧与样式
- 普通界面视觉与动效规范
- 线程模型与跨线程投递
- [性能测量](./perf-measurement.md)
