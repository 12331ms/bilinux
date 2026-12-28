# 弹幕渲染（方案 B：缓存位图层）

> 点播弹幕的默认渲染路径：排轨结果交给视频上方的 `DanmakuOverlay`，每条弹幕光栅化一次，之后按视频时钟逐帧平移；弹幕时钟（`app/src/danmaku_clock.rs`）、预取与缓存、出帧条件。默认 `--video-path surface` 下两种呈现都由 dm-compose 线程按距离场（danmaku-sdf）画进弹幕子 surface；`DanmakuOverlay` 的位图层（本文的光栅化与缓存、tick）只在兜底路径（`--video-path offload|glarea`、弹幕子 surface 失败后）画。两者同一套时钟与位置规则，见 [video-surface](./video-surface.md)。libass 兜底见 libass 兜底路径。

## 适用场景

- 改 `app/src/widgets/danmaku_overlay.rs`、`app/src/danmaku_clock.rs`，或 `danmaku_layer.rs` 里 overlay 相关的接线。
- 改弹幕开关、样式设置在画面上的效果，或评估弹幕成本、弹幕与画面的同步时。

## 必须

### 方案与模式

- 方式在建页时由纯函数 `danmaku_layer::resolve` 决定一次（`RenderPlan`，`player.rs` 建页开头读 `danmaku.json` 的 `render` 和环境变量），运行中不切换；面板改选项只存盘，下次打开视频生效（`apply_settings` 不看 `render`，不重排、不清缓存）：
  - 有效方式 = `BILINUX_DM_RENDER`（`ass` / `compat` / `auto`）否则设置项 `render`（`auto` 默认 / `compat` / `ass`）。环境变量未设置、空串或其他值都跟随设置（其他值 warn 一次）。
  - `auto`：overlay（本文）；`--video-path surface` 且 probe 通过才请求自管视频子 surface，否则原因记为命令行 / probe 失败。`compat`：overlay，建页即不用自管视频子 surface（不调 probe），弹幕走 GTK 位图层。`ass`：libass 兜底，自管视频照旧按 `--video-path surface` + probe。`--video-path offload|glarea` 只让 `auto` 与 `compat` 结果相同，不限制选 libass（libass 画进视频缓冲，与视频怎么呈现无关）。
  - `VideoView::new` 失败退到 GLArea 时原因记为 GLArea 兜底。建页打一行 info `danmaku render plan`（`requested`、`env`、`dm`、`own_video`、`reason`）。
- 弹幕面板（`popover.bilinux-dm-popover`，宽 340、`has_arrow(false)`、`MenuButton` 设 `direction(ArrowType::Up)`）：`--osd-line` 分三段（显示：显示弹幕 / 不透明度 / 显示区域 4 段 / 覆盖黑边；样式：字号 / 滚动时长 / 描边 3 段 / 粗体；高级：渲染方式 › / 点播屏蔽 N 条 › / libass 帧率上限 ›；底栏「恢复默认」，不改 `render`/`block_*`），禁用 `DropDown`。关弹幕时显示非开关项与样式段置灰不可调、高级段可用，OSD 按钮 `StatIcon` 切 `DanmakuOff`。`render`/`fps` 共用头部与 16px 单选圆点行，`Stack` 200ms 滑动、关闭无动画回主页。`render` 底部显 `path_status` + GTK 版本；`BILINUX_DM_RENDER` 覆盖时三项置灰并显覆盖提示，否则异于建页时显「下次打开视频时生效」。
- overlay 下视频不加帧率滤镜、不 `sub-add` ASS，视频按片源帧率出帧；排轨（`layout_timed`）不变，输出 `Arc<[Placed]>`（按 `time_ms` 排序）交给弹幕层。
- 弹幕层是 `gtk4::Overlay` 的首个 overlay 子控件（在 OSD 下方），`can_target(false)`，按 `cover_letterbox` 画在整格或画面矩形内（danmaku-frame）：取 `frame_in`（只在 `video-reconfig`、帧缓冲变、`set_fill_crop` 重算）；无视频参数时不画。

### GTK 弹幕层成本（2026-11-01，最大化列，240 Hz，缩放 1.5，历史测量记录；默认路径的成本见 dm-compose）

- 详情页 BV1z9Jy6rE4y（30fps）：overlay 16.0% CPU / GPU 较空闲 +7.2 W（原型三次 14.0–15.0%）；libass 240 帧 32% / +10.1 W（原型时测）。renders 30/s，弹幕层 ≈ 240/s，`Attaching`、0 🗙。
- 本地 1080p60 + 同屏约 86 条：弹幕开 18–19% / 弹幕关 10.5%；mpv + 同一份 ASS 16% / mpv 无弹幕 8.5%。**弹幕增量两边相同（约 +7.5 个百分点）**：bilinux 主线程 +7.8（240 帧 / 秒的 GTK 帧时钟、snapshot、GSK 渲染和呈现，每帧约 0.33 ms CPU，其中 snapshot 约 30 µs）、`dm-raster` +1.6；mpv vo 线程 +7.3。与 mpv 总量的差距来自不带弹幕的底座（GTK 窗口 + offload 呈现，约 +2）。
- 后台光栅化每条滚动弹幕 p50 1.2 ms（p99 2.5–7.2 ms），描边约占 57%、填充约 20%、4 相位列平均约 8%。
- 改弹幕样式会让全部位图失效，屏幕上的弹幕在主线程同步补画（每帧最多 `SYNC_PER_FRAME` 条），那几秒会漏 vsync；稳定播放时几乎不漏。改尺寸 / 缩放不清空（见下）。

### 弹幕时钟（`DmClock`）

- 单位：位置用视频秒，时刻用 µs（`glib::monotonic_time()`，与帧时钟同一时基）。`pos_at(t) = anchor_pos + (t − anchor_us)/1e6 × (rate + slew)`；暂停 / 卡缓存时恒为 `anchor_pos`。
- 硬重置（读一次 `time-pos`）：开弹幕、`speed` 变化，以及时钟没在走时的暂停 / 恢复。状态机是 `danmaku_layer.rs` 的纯函数 `clock_step`。
- 暂停正在走的时钟：**冻结在时钟当前的外推位置**，不读 `time-pos`（它比外推位置落后 0…1 帧加上 slew 残差，读了会回跳，恢复时再前跳）。恢复时立即（不等首帧，画面上的帧已是当前帧）用 `DmClock::resume_from_freeze`，规则同下面的卡缓存恢复。暂停期间 seek 丢掉冻结，停在新的 `time-pos`。
- **首帧后对时钟**：
  - `FileLoaded` 到 `PlaybackRestart` 之间时钟停在 `time-pos` 不走（mpv 起播前就先显示第一帧，从那一帧开始走会超前、随后回跳）。
  - seek 开始（`PlayerEvent::Seeking` = `MPV_EVENT_SEEK`，覆盖循环、章节等非 app 发起的 seek）即停在时钟当前外推位置，不读 `time-pos`（此时已是目标位置），直到 `PlaybackRestart`；期间采样器不跑，漂移硬重置不能让时钟开走。事件经事件线程转发有延迟，采样器每次先读 mpv `seeking`，为真同样进入保持。
  - `PlaybackRestart`（起播、seek）时如在播放：停在新的 `time-pos`，不跑 tick，等视频控件下一次真正出新帧。信号是 `connect_next_frame`（主线程、一次性；offload 在 `dispatch` 挂上新纹理时，GLArea 在 `render` 画了新帧时），不新增跨线程投递。
  - 回调里读 `time-pos`，以下一次 `after-paint` 的 `frame_time` + 一个刷新间隔（与 snapshot 同一时刻）为 `anchor_us` 对时钟，然后启动 tick。500 ms 内没有新帧就按当时的 `time-pos` 照常对时钟。
  - 等待期间暂停、卡缓存、再次 seek、teardown 都取消这次等待；等待期间（时钟没在走）暂停后恢复直接按 `time-pos` 对时钟（画面上的帧已是当前帧）。
  - trace 的 R 行：`load` / `seek` / `restart` / `cache-resume` 是停住的行，开始走的那一行是 `first-frame` 或 `first-frame-timeout`。
- 卡缓存（`PlayerEvent::CacheStall`，mpv `paused-for-cache`）：mpv 报告时画面通常已停了约 100 ms，所以进入时**冻结在时钟当前的外推位置**，不读 `time-pos`（否则回跳）。恢复时保持冻结、同样等首帧（或 500 ms），再由 `DmClock::resume_from_freeze` 用那一帧的 `time-pos` 和呈现时刻：落后冻结位置 0…0.5 s 就原地等画面追上再走；不落后或落后 > 0.5 s 就按 `time-pos` 硬重置。卡住期间用户暂停 / 恢复仍保持冻结；卡住期间 seek 则丢掉冻结，停在新的 `time-pos`。
- 漂移修正：播放中每 250 ms 读一次 `time-pos`（只采样，不触发绘制）。`time-pos` 有 0…1 帧的量化，取最近 8 个「样本 − 预测」的最大值为偏差：≤ 1 帧不动；1 帧…0.5 s 时 `slew = clamp(偏差 / 2 s, ±0.02)`，回到 ½ 帧内置 0；> 0.5 s 硬重置。修正只改速率，位置不跳。
- 每帧的绘制时刻 = `frame_clock.frame_time()` + 一个刷新间隔（预计呈现时刻）。

### 光栅化与缓存（GTK 位图层）

- 每条弹幕在第一次需要前光栅化一次：cairo `ImageSurface`（设备像素）+ pangocairo，先描边再填充（自己的弹幕再画边框），透明度乘进位图；主线程转成 `gdk::MemoryTexture`（`B8g8r8a8Premultiplied`）入缓存。
- 后台线程 `dm-raster`（自己线程里的 pangocairo FontMap）：snapshot 把 `LOOKAHEAD_MS`（1 s）内开始、还没缓存的条目提交给它，同时在途最多 `MAX_IN_FLIGHT`（48）；结果带 `style_gen`，不一致就丢弃。
- 滚动弹幕在 x 方向 4× 分辨率画一次，按列平均出 4 个子像素相位（0、¼、½、¾ 设备像素）；每帧按 x 选最近相位、画在整设备像素位置。顶部 / 底部只有相位 0。y 取整到设备像素；设备像素用 `native().surface().scale()`（分数缩放），不用 `scale_factor()`。
- 透明度、描边、粗体、字号变化：`style_gen` 递增并清空缓存。`sy`、surface scale 变化（光栅化键）不清空：旧位图转为旧代拉伸显示并冻结到键稳定，契约见 位图缓存与拖动冻结。已离开屏幕、且不在 `KEEP_AHEAD_MS`（2 s）预取范围内的条目每帧淘汰。
- 可见时完全没有位图（`Missing`）的条目才同步光栅化（每帧最多 `SYNC_PER_FRAME`（2）条）；有旧代位图的先拉伸显示，不占这个预算。
- snapshot 只用 `append_texture` 与 `append_scaled_texture` + `Linear`（旧代位图），`pic` 未占满控件时加一次 clip；不用 opacity / shadow / blur 节点。`play_w` 与 `bottom_reserve` 变化不清位图缓存。
- 弹幕子 surface 存在时（两种呈现）不画位图、不加 tick、不做预取、清空位图缓存；snapshot 只放一个透明 color 节点（作用见 [video-surface](./video-surface.md)），`set_items` 也不 `queue_draw`；tick 的门控判断改经 `Msg::Run` 转给 dm-compose，空档预取点发 `Msg::Prefetch`。子 surface 失败后位图层接手，靠同步补画 + `dm-raster` 补齐。

### 出帧

- tick callback 只 `queue_draw()`；位置在 snapshot 里按 `pos_at(绘制时刻)` 算。
- tick 只在「弹幕开 + 正在播放且不在卡缓存、不在等首帧 + 控件已映射 + 有条目 + 屏幕上有弹幕或下一条即将开始」时存在。空档停帧（纯函数 `idle_step`）：tick 中画出空帧、下一条（任意类型，滚动弹幕从右缘入场，开始前不可见）又不在 2 个刷新间隔内时移除 tick，一次性 `glib::timeout` 先在开始前 `IDLE_PREFETCH_MS`（0.5 s）提交预取（不绘制，停帧期间 snapshot 不跑预取），再在开始前 2 个刷新间隔重新加 tick；墙钟按 `rate + MAX_SLEW` 换算，只会早醒、醒后重算。没有下一条就一直停。tick 中 snapshot 没有可画的画面矩形（没有视频参数、没有 surface、尺寸为 0）时同样移除 tick，不设 timeout（trace 记 `I,…,nan,-1,nopic`）。`set_playing` / `redraw`（暂停、seek、首帧、卡缓存、对时钟、漂移硬重置）、`set_items` / `clear_items`（设置、重载）、开关、映射、尺寸变化、GLArea 画面矩形重算（`VideoArea::connect_picture_changed`：`video-reconfig`、帧缓冲尺寸变化、`set_fill_crop`；只重绘弹幕层，不让视频重渲）、teardown 都取消 timeout 并重新判断。trace：`I,t_us,pos,next_pos,delay_us[,reason]`、`W,t_us,pos,reason`。
- 暂停 / seek 后重绘一次静止位置，之后 0 帧。

### 弹幕关闭

不加 tick、不画、清缓存，出帧与无弹幕相同（`d` 键见 按键）。

## 禁止

- 用帧间隔累加或墙钟单独推进弹幕位置；逐帧读 `video-pts` / `time-pos` 定位（2026-10-22 实测会「重复一帧再跳一帧」）。
- 在 snapshot 或主线程每帧重排文字、画描边（v1 否决的 **GSK 文字节点**方案：每帧重排 + 8 方向描边，28–39% CPU）。方案 B 与它的区别是每条只光栅化一次、之后只平移位图。
- 弹幕层重绘时让视频控件 `queue_render` / 重渲，或用 offscreen 节点（opacity / shadow / blur）让 offload 降级；旧代位图之外用 `append_scaled_texture`。
- 在 `dm-raster` 线程碰任何 GTK / GDK 对象（`MemoryTexture` 在主线程建）。

## 验证

- `BILINUX_STATS=1`：播放且有弹幕时 renders = 片源帧率、`dmp` ≈ 显示器刷新率（弹幕子 surface 存在时计其提交，两种呈现都是；兜底路径计弹幕层 snapshot）；暂停、卡缓存、弹幕关、屏幕上没有弹幕时 `dmp=0`。`GDK_DEBUG=offload` 下 `Attaching`、无 `🗙`。
- `BILINUX_DM_TRACE=<path>` 写逐帧 trace，用 `scripts/probes/dm_overlay_trace.py <trace> --fps <片源帧率>` 分析：起播 / seek 1 秒后漂移 < 1 帧（P2 `after 1 s` 行，估计值 p99）；有效位置误差 p99 ≤ 0.125 px + 时钟误差；`sync_raster` ≈ 0；空档样片 `Idle` 段 `late (> 1 frame)=0`。
- 上屏用 `scripts/accept/dm-overlay-onscreen.sh`（空闲、B1 详情页、B3 暂停与操作、B2 1080p60 与 mpv 对照，B4 目测问答），按 [测量规则](./perf-measurement.md)。

## 相关

- libass 兜底路径与 `fps_cap`
- [出帧硬规定](./frame-pacing.md)
- 位图缓存与拖动冻结、dm-compose
- [video-surface](./video-surface.md)、video-offload、video-glarea
- 弹幕框与覆盖黑边、让出字幕区
- 线程模型（`dm-raster` 投递）
- VOD 播放窗（弹幕分段预取定时器）
- 弹幕接口
