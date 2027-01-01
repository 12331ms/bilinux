# Bilibili 高能进度条实现方案

## 目标与边界

在正常打开 Bilibili 点播视频后，播放器 OSD 的现有进度条上方显示该视频、该分 P 的真实高能曲线。曲线表达平台返回的相对热度，不显示未经证实的绝对观看人数或弹幕数量。默认随 OSD 显隐，无需新开关；弹幕关闭、退出登录或关闭观看记录不应关闭这项只读能力。

首要验收范围为普通投稿及多分 P，包括详情页、独立播放窗口标签、相关推荐、播放队列和命令行打开 Bilibili 视频等复用 `PlayerPage` 的入口。PGC 只能使用其真实 `PgcMediaTarget` 的 `aid/cid`，接口无数据或时间轴不能确认时隐藏；不得把 PGC 伪装成投稿。本地文件、任意媒体 URL 和直播不请求、不展示。新增设置、悬停预览、自动跳高能、弹幕密度回算、发版均不在本次范围。

## 已确认条件（2026-12-31）

- 工作目录为 `/home/zurrl/prj/bilinux-worktrees/kettu-bilibili-37a16919`，不是主检出目录；初始工作区干净。
- 当前分支 `kettu/bilibili`、本地 `main`、本地 `origin/main` 和只读 `git ls-remote origin refs/heads/main` 均为 `0b9be80c18bce9227e04224c475772bd99ca93bb`。第一次沙箱内联网因代理失败，提升权限后的只读核验成功。
- 本步遵守工作流指定，保持 `kettu/bilibili`，只提交方案，不切分支、不推送、不创建 PR。后续只有其步骤明确允许时，才从重新核验的最新 `main` 建立 `feat/high-energy-progress` 并保留本方案提交；若步骤继续固定工作流分支，应遵循该步骤要求并说明分支命名例外，不擅自迁移。
- 此 worktree 没有 `.trellis`；不创建影子 Trellis 任务，不修改主检出目录。
- 已阅读 `AGENTS.md`、`/home/zurrl/.codex/RTK.md`、`CONTRIBUTING.md`、PC 桌面规范、出帧规定和日志脱敏规定。可用 `cargo`、`xvfb-run`；系统依赖版本探测为 GTK 4.24.2、libadwaita 1.10.0、libmpv 2.6.0。

## 数据源与核验依据

生产候选固定为 HTTPS `GET https://bvc.bilivideo.com/pbp/data`，参数使用真实数字 `aid`、`cid` 和 `r=loader`。不要从 BV 号自行推算 AV 号，也不为此增加元数据请求：投稿准备流程已经拿到 `VideoInfo.aid`，最终恢复播放选择的分 P 已有正确 `cid`。

本步未发送 Cookie、未读取账号存储、未请求任何媒体或图片，仅探测公开热度元数据并输出字段和数值摘要：

| 探测 | 实际结果 | 实现约束 |
| --- | --- | --- |
| `aid=170001,cid=279786,bvid=BV17x411w7KC,r=loader` | 根字段 `modules`；`pbp` 模块中 `step_sec=3`、68 个数值采样且存在正值 | 使用模块包装结构 |
| 同一视频仅 `aid,cid,r=loader` | 同样返回 68 个采样、间隔 3 秒 | 无需额外传 `bvid` |
| 同一视频仅 `bvid,cid,r=loader` | HTTP 400 | 不能照搬仅 BV 标识的播放请求 |
| 旧示例只带 `cid`，不带 `r=loader` | BVC 及旧 API 主机均 HTTP 404 | 不使用旧示例作为生产请求 |
| 旧示例 `cid` 加 `r=loader` | HTTP 400 | 不能只带分 P 标识 |

必须从 `modules` 中按 `name == "pbp"` 查找 `params.data`，再读取 `step_sec` 和 `events.default`。不要假设模块顺序、标准 `code/message/data` 信封或 Context7 概要中提及的 `x/y` 结构。忽略并且不保存、打印模块脚本地址、`debug`、`tagstr` 等无关字段；不下载或执行响应中的脚本。缺少模块或空数组属于无曲线；错误 HTTP、损坏 JSON 或异常字段走可选功能降级。

外部资料仅为辅助，实测优先：

- [社区旧版接口文档](https://gitea.s1f.ren/shiran/bilibili-API-collect/src/commit/69ba9bea19bcfa598402de4ce7c50afd0ac57a39/video/pbp.md)：记录采样间隔与数值数组，但请求示例及响应包装已不足以直接使用。
- [当前客户端类型定义](https://pkg.go.dev/github.com/rongyuio/bilibili/miscellaneous)：记录 `r=loader` 和 `modules/params/data` 包装，可与本次匿名响应交叉核对。

## 源码接入点与拟改文件

| 文件 | 当前职责与拟改内容 |
| --- | --- |
| `crates/bili-api/src/heatmap.rs`（新增） | 新增有界数据模型，例如 `VideoHeatmap { step_sec, values }`，以及 `Client::video_heatmap(aid, cid)`；解析真实模块结构，校验数值，返回 `Result<Option<VideoHeatmap>>`，附本地 HTTP 契约测试 |
| `crates/bili-api/src/client.rs` | `ClientConfig` 增加默认 BVC HTTPS origin，例如 `pbp_base`；测试工厂指向本地 mock。复用 `send_raw` 和有大小限制的 `json_value`，不要走会拆标准信封的 `get_json`，不另建客户端、轮询或签名流程 |
| `crates/bili-api/src/lib.rs` | 登记模块与公开数据模型 |
| `app/src/vod.rs` | 投稿 `VodSession` 保存从 `VideoInfo` 得到的 `archive_aid`，提供只读热度目标访问器；`cid` 始终从当前 `PlaybackIdentity` 读取。PGC 目标从已有真实成员读取，不新增身份来源；同步更新结构体构造和测试 |
| `app/src/vod/playback/tests.rs` | 更新已有 `VodSession` 测试构造，并验证热度目标不随画质请求票据变化 |
| `app/src/seek_heatmap.rs`（新增） | 静态非交互 GTK 曲线与纯几何函数；封装可测试的请求代次、目标和中止状态，供 `PlayerPage` 持有。可把控制器独立成同模块类型，避免继续膨胀播放器文件 |
| `app/src/main.rs` | 登记新模块 |
| `app/src/controls.rs` | 沿用当前 `scale_overlay`，增加曲线层与数据/时长/尺寸接口；保持原生 `GtkScale`、章节层、鼠标和键盘处理，清理时移除曲线数据 |
| `app/src/pages/player.rs` | 首次创建、`restream`、当前文件加载成功和 `teardown` 的生命周期接线；按需调整 OSD CSS，为曲线提供小窗/全屏空间、语义色，不改视频渲染链 |
| `app/src/pages/player/tests.rs`、相关模块测试 | 覆盖切换、延迟结果、清理、布局、已有拖动与章节交互回归 |
| `docs/ui/theme-classes.md`、必要的 UI 文档 | 若添加 CSS class，同步登记用途及 OSD 颜色例外；按最终实现更新本方案 |

已追踪正常路径：`pages/detail.rs::DetailPage::new` → `PlayerPage::new(PageSource::Vod)`；页内切视频/分 P → `DetailPage::apply_prepared_inner` → `PlayerPage::restream`；独立窗口 `player_window.rs` 同样准备真实 VOD 后进入详情页；CLI 的 `window.rs` 也使用 `PlayerPage`。集中在播放器接入，避免每个入口重复请求。无需为了曲线阻塞 `vod::prepare_cid`、`playurl` 或首帧。

## 执行顺序

1. 重新确认工作区、当前步骤授权和远端 main，保留已有改动。实现 API 模块及测试；以本次真实 loader 响应为契约，测试数据仅保留必要数值字段，绝不把模拟曲线接入产品运行路径。
2. 补齐真实 `aid/cid` 的只读目标并实现异步加载状态。播放器已有 `runtime::spawn` 处理网络、`glib::spawn_future_local` 回到主线程的模式，沿用其账号身份隔离与错误脱敏。新请求独立于弹幕、观看记录与画质代次。
3. 实现静态曲线和 OSD 接线，覆盖窄/中/宽布局、全屏与充满窗口；补齐正常播放与切换/清理路径。保留现有章节刻度叠层和事件控制器。
4. 运行针对性测试、五项必跑检查及无头 UI 验证，修复失败。把实现、验证证据、未验证项交给工作流后续独立审查；审查修复后再按允许的 Git 步骤准备 PR、等待绿色 CI，不发布版本。

## 请求与状态契约

- 每次真正换媒体目标开始一个请求，不周期刷新。相同 `aid/cid` 的画质切换、CDN 回退、OSD 显隐、缩放和暂停均不重新请求；不新增持久化缓存，最多保留当前目标的内存结果。
- 新目标提交时立即清空旧曲线、旧有效时长、中止旧请求并增加独立代次。请求结果仅在目标、代次、账号身份、组件存活均匹配时接受；A → B → A 也不得接收第一轮 A 的迟到结果。不要复用 `quality_gen`，避免画质切换误丢热度结果。
- `restream(&self, ...)` 不持有 `Rc<Self>`：优先让页面持有 `Rc<HeatmapController>`，由控制器使用弱引用接收结果，以适应现有签名；避免为了这项功能改全套页面方法签名或制造引用环。
- 数据可以先于新文件加载完成返回，但必须等当前文件的有效时长就绪再显示。复用现有 `FileLoaded`/加载状态和时间线更新，不把前一个文件残留的 mpv `duration` 套到新曲线。质量重载只同步当前时长，不重新清空同目标数据。
- 超时、HTTP 400/404/412、网络错误、解码失败、无模块、无有效数据：安静隐藏曲线，普通播放与进度条照常工作。只记安全操作名/状态/错误类别，不弹反复失败通知；复用现有有界网络重试/风控，不额外重试或轮询。
- `teardown` 与控制器销毁时取消待处理任务、使结果失效并释放缓存；取消之外仍保留代次判断，防止已完成但未投递的结果覆盖新目标。

## 绘制与交互契约

- 参照 `seek_chapters.rs::ChapterTicks` 使用原生静态叠层，`can_target(false)`、不聚焦、不注册新手势。曲线位于槽道上方、滑块和章节刻度下方，基线与实际槽道对齐；提供约 12px 小窗、18px 全屏的曲线空间，布局断言后可调整具体值。缺少数据时回到原有布局，不留空白占位。
- 小窗保留现有 24px 进度条热区，全屏仍至少 34px；不要用曲线层缩小或截断 `GtkScale`。采用已有 OSD/accent 语义色、低透明度填充，不新增常驻边框、图例、标题或动画。
- 采样横坐标明确按 `i * step_sec` 的秒数映射当前有效时长并裁剪，不能仅按数组长度拉伸整个视频；最后不足一个采样间隔的尾部可延续末值，不外推新的高峰。用几何测试约束首点、采样峰值和尾部。PGC 如有裁剪/试看时间轴且无法确认与 CID 原始秒数对应，则隐藏而非强行拉伸。
- 数值使用可表示小数的类型，要求有限、非负；间隔必须有限且大于零。空数组、少于两个有效点、全零、异常间隔或非法数值隐藏，不生成假曲线；HTTP 响应已有读取上限，并另设采样数量上限，拒绝异常超大输入。
- 高度按当前有效最大值归一化；需要简化时按像素分桶保留极值，控制路径规模与像素宽度同阶，不用丢峰值的跨点抽样。缓存几何/绘制节点，只在数据、有效时长、布局或颜色改变时失效。
- 现有 `Controls::apply_timeline_display`/章节更新可传递时长，但相同时长须快速返回。播放位置、原有 1Hz OSD 刷新、拖动和暂停不重算热度路径，不给曲线传逐帧位置；全屏/拖动导致滑块半径变化时只更新几何。
- 不新增 timer、tick callback、刷新动画或视频 `queue_draw/queue_render`，不改变 `Cover::Osd` 的呈现切换策略。OSD 关闭、页面卸载、窗口未映射或静止时，不因曲线产生新的唤醒或重绘。

## 验证与完成标准

API 本地契约测试必须验证请求路径、真实 `aid/cid/r` 参数、模块不在第一项、小数样本、缺失/空/全零、非法间隔/数值、损坏 JSON、错误 HTTP、超大响应/数组。使用本地服务器和合成数值作测试输入，不保存响应中的脚本、媒体/图片 URL、凭据或原始正文。真实联网探测应显式 opt-in，不进入普通 `cargo test`。

纯状态/几何测试覆盖：正确目标构造、最后恢复到的分 P、快速 A/B/A、旧请求取消但迟到完成、失败隐藏、页面销毁、同 CID 画质切换不重取、数据先于当前文件时长到达；按秒映射、末尾不足一格、超出时长裁剪、窄宽度保峰、无效时长、相同输入不失效。至少一项集成断言通过正常页面/播放器接线路径接收数据，避免只测孤立组件。

无头 GTK 验证优先使用项目现有 `gtk4::test_synced`/`xvfb-run` 模式与无媒体播放器；仅运行本次新增及必要的进度条/章节回归用例，不能全量启动所有忽略的 GUI 测试。检查三档布局、全屏尺寸、深浅主题与三档配色、曲线/槽道对齐、事件穿透、章节刻度、拖动释放、跳转与隐藏时无额外刷新。GTK 外部几何用 `compute_bounds`，不能把内容盒当外径。测试计数器不要在被 `ui_audit.py` 扫描的结构体字段上使用 `#[cfg(test)]`，该脚本当前会误解析逗号终止的字段。

执行阶段必须实际运行并保存结果：

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 scripts/dev/ui_audit.py
python3 -B -m unittest scripts/dev/test_ui_audit.py
```

若增加 UI 文档或审计规则，还应检查对应文档契约；PC 规范提到的 `scripts/dev/context_audit.py` 本次文件检索未发现，执行时确认存在性，不把缺失脚本写成通过。不得擅自打开用户可见的 Wayland 窗口。无头测试不能证明真实 Wayland 呈现或性能；需要显示环境的核验留作明确未验证项，由后续步骤按用户授权处理。没有按 `perf-measurement.md` 实测，不宣称性能提升或实测零出帧。

最终验收要求：真实数据可进入正常入口；曲线只对应当前视频/分 P；无数据/失败安全降级；拖动、点击、键盘跳转和章节功能可用；新增路径无周期唤醒；五项检查通过；后续独立审查通过并按授权准备 PR、确认 `CI / check`（以及实际触发的打包检查）绿色。网络、系统依赖、远端权限或显示环境造成的阻塞必须报告实际命令与状态，不假报完成。

## 本步交接状态

本步仅完成源码/规范分析、远端基线核验和匿名真实接口探测，并形成此方案。尚未修改业务代码、运行五项完整实现检查、进行独立代码审查、推送、开 PR 或发版。无阻止执行方案的产品歧义；后续执行前须重新核验基线和步骤授予的分支/远端操作权限。


## 执行交接（2026-12-31）

已在工作流指定的 `kettu/bilibili` 分支实现，未切换分支、推送、开 PR 或发版。执行前重新只读核验远端 `main` 仍为 `0b9be80c18bce9227e04224c475772bd99ca93bb`，工作区干净。分支命名沿用本步骤的明确要求；后续交付步骤再处理项目要求的主题分支与 PR。

### 实际实现

- `crates/bili-api/src/heatmap.rs` 新增真实 BVC loader 请求和有界 `VideoHeatmap`，保留采样间隔与数值，不保留无关模块、脚本或响应正文；缺失、非法、全零或过大数组返回无曲线。`client.rs` 提供 BVC origin 配置与账号代次读数，`lib.rs` 导出数据模型。
- `app/src/vod.rs` 保存已有投稿元数据中的 AV 标识，热度目标始终组合当前实际 CID；PGC 只允许完整 DASH 时间轴并使用其真实目标，试看及分段时间轴隐藏。
- `app/src/seek_heatmap.rs` 提供静态 GTK 曲线和可取消的异步控制器。按目标和账号代次去重，每次变更递增独立请求代次；旧请求取消，迟到结果仍需通过代次检查。切分 P 清空旧数据和有效时长；只有当前文件的 `FileLoaded` 能开启时长门控；退出时取消请求并释放数据。
- `controls.rs` 将曲线放在原生 `GtkScale` 和章节刻度下层，保留原有输入控制器。有效曲线时增加 12px／18px 空间，不缩小 24px／34px 热区。按采样秒数映射，裁剪到当前文件时长，像素分桶保留极值；绘制节点按数据、时长、尺寸、颜色与滑块尺寸缓存。相同时长直接返回，播放位置不传给曲线。
- `pages/player.rs` 接入首次打开、`restream`、有效文件加载、媒体访问状态变化与清理路径。画质重载和 CDN 重试不重复请求同目标数据。新增路径没有定时器、tick、动画或视频区重绘调用。
- 补充 API 契约、纯几何、真实目标、PGC 降级、异步取消和无头播放器回归；同步登记 `docs/ui/theme-classes.md`。既有 PGC 无头加载失败测试增加独立的热度只读请求断言，保留投稿取流接口不可误调用等原有限制。

### 相对方案的必要调整

原方案建议直接复用 `send_raw`。实现检查发现其 HTTP 412 会设置共享 API 冷却，可能使可选热度请求影响随后切分 P 的取流。因此增加 `optional_metadata_json`：仍复用原 HTTP 客户端、超时、身份隔离、响应大小上限与脱敏解码，但 BVC 请求单次执行，不额外重试，也不读写主 API 冷却。契约测试在 BVC 412 后调用普通 API，要求仍能成功。正常取流的重试和风控逻辑保持原样。

### 验证与剩余边界

最终版本实际运行并通过：

| 检查 | 结果 |
| --- | --- |
| `cargo fmt --all --check` | 通过 |
| `cargo clippy --workspace --all-targets -- -D warnings` | 通过，无警告 |
| `cargo test --workspace` | 通过；各主测试集：bili-api 757、bili-live 55、app 1419、danmaku 59、player 70 项通过；保留项目原有忽略项，新增显示／联网测试单独运行 |
| `python3 scripts/dev/ui_audit.py` | `PASS errors=0 warnings=0` |
| `python3 -B -m unittest scripts/dev/test_ui_audit.py` | 45 项通过 |
| 显式联网 `heatmap_live_loader_contract` | 通过；生产 API 代码匿名请求已知公开样本，`step_sec=3`，68 个有效采样 |
| Xvfb 新增热度条测试 | 3 项通过：正常 `PlayerPage` 入口、真实分 P 目标与原有跳转／拖动／键盘调用；静态几何、三档宽度与六套主题组合、事件穿透与节点缓存；挂起请求取消及实际 A→B→A 代次 |
| Xvfb 既有必要回归 | 5 项通过：章节与分 P 操作、四档 OSD 布局和生命周期、竖屏布局、章节刻度绘制抑制、PGC 同步加载失败 |
| `git diff --check` | 通过 |

无头测试使用临时配置、`GDK_BACKEND=x11`、`GSK_RENDERER=cairo`、`GDK_SCALE=1`、`GDK_DPI_SCALE=1`，Xvfb 参数 `-screen 0 2560x1440x24`。初次沿用默认虚拟显示时窗口分配宽度被限制到 640px，导致两个既有宽窗断言失败；固定上述虚拟显示参数后，两项原样通过，未削弱断言。MESA 在 Xvfb 下提示缺少 DRI3，未阻止这些无头检查。

真实联网检查是显式运行的忽略测试，不进入普通离线测试；只输出采样间隔与数量。未启动用户可见的 Wayland 窗口，未做硬件性能测量，也未作性能提升或实测零出帧声明。

后续独立审查应重点检查请求代次与账号失效、恢复到其他分 P 后的目标、当前文件时长门控、PGC 时间轴限制、像素保峰及原生输入的保留。真实 Wayland 下的视觉与静止出帧验证仍需后续按授权核验；`scripts/dev/context_audit.py` 在本工作区不存在，未声称该项通过。PR、远端 CI 和合并属于后续步骤，本步骤明确禁止执行。
