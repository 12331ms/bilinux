# UI 设计系统总纲

> 范围：普通界面与共享控件视觉契约——圆角 token、图标尺寸与双态、4px 间距、同类控件形态、`theme.rs` 基础区块登记及 `scripts/dev/ui_audit.py` 门禁。语义色见 [设计 token](./design-tokens.md)，三档配色与优先级见 [配色模式](./palette-mode.md)，阴影动效见 视觉规范。

## 适用场景

- 新增或改写页面、面板、浮层、对话框或自定义控件。
- 新增 CSS class、调整圆角/间距/图标尺寸，或维护 `scripts/dev/ui_audit.py`。

## 必须

- 竖屏视频格小于 380px 时，OSD 底栏左右各留 4px，六个图标按钮保留 32px 热区，隐藏分隔线与上下集按钮。直播和全屏的弹幕组另起一行，全屏按钮热区保持 42px。

### 表面与边界

- **全局禁止灰线外描边**。卡片、设置组 `.boxed-list`、气泡、容器、按钮及导航边界不得使用 1px 灰线外描边，一律以底色层级、留白或柔和环境影区分。禁止用 `border`、`outline`、零模糊扩散阴影（含 `inset`）、多条单边线或自绘路径模拟外框。保留键盘焦点环、明确的选中强调色、头像交互环、视频 OSD 对比层、功能性分割条及组内分隔线。
- 主窗口左/右停靠时，导航轨隐藏对接边线，由 `PAGE_SURFACE` 绘制连续 L 形 1px `--bilinux-line` 边界与 14px 内圆角（`--bilinux-shell-radius`），顶/底停靠由导航轨画单边分隔线、表面画平直 1px 顶线。视频页 `PLAYER_SURFACE` 始终保持直角（`border-radius: 0`、`Overflow::Visible`）并绘制连续 L 形 1px 边界，全屏或充满窗口时同步归零。
- 导航轨、顶栏（含失焦态）、页面背景与播放窗侧栏统一使用 `--window-bg-color`。设置分组及文字容器用 `--card-bg-color`。清除四向 `overshoot`、上下 `undershoot`，保留横向内容渐隐。
- 评论、私信输入栏采用 `--window-bg-color`，仅在顶部保留单条分隔线。输入框共用 `--bilinux-fill-hover`，评论工具栏展开时底色不变。
- 独立播放窗的可调标签栏宽 200–420px，默认 272px，折叠宽 80px。右缘保留 7px 透明拖动手柄，贴紧 `PLAYER_SURFACE` 1px 竖边线（不画双线）。顶部「收起标签栏」与底部「返回主窗口」两枚按钮保持角落 8px 等距并独立于侧栏宽度，收起态均为 36×36 图标热区、展开态同步紧凑包裹图标与文字。
- 视频声明随播放统计流式换行。文字为 14px、行高 20px，图标为 18px，使用 `--bilinux-destructive-color`，避免父级透明度削弱图标。
- 视频标签为 28px 高的圆角矩形，左右各 10px，按文字自然宽度流式换行，使用 `--bilinux-radius-sm`。

### 圆角 Token 阶梯

普通界面与 OSD 统一用 `theme.rs`（`tokens` 层 `:root, window`）7 档 token，禁裸写非零像素：

| Token | 值 | 归属 |
|---|---|---|
| `--bilinux-radius-xs` | `4px` | 多图内格、细滑块、小角标（置顶/标签） |
| `--bilinux-radius-sm` | `6px` | 视频标签、浮层/菜单/下拉行、评论小标签/预览/缩略图、分段内钮 |
| `--bilinux-radius-md` | `8px` | `ICON_BTN`、筛选下拉、单行输入/搜索框、热搜行、表情格/标签 |
| `--bilinux-radius-lg` | `10px` | 卡片内封面（`14 - 4`）、评论/转发输入容器、引用/代码块、转发块 |
| `--bilinux-radius-xl` | `12px` | 全部 `Popover`/`PopoverMenu` 外框（含 OSD 弹出层）、设置 `.boxed-list`、投币卡、QR 框 |
| `--bilinux-radius-2xl` | `14px` | 顶层卡片、大列表行、空间横幅；`--bilinux-shell-radius` 对齐此档 |
| `--bilinux-radius-pill` | `9999px` | 胶囊钮、chip、徽章、圆形工具钮、头像环、时长/名次角标 |

- 例外仅 `0`/`0px`（清圆角/拼缝）与 `2px`（4px 高滑槽/进度条半高）。

### 图标阶梯与双态

- **分工**：通用 UI 与 OSD 一律用内置 Material Symbols Rounded（`crate::icons::*`，`bilinux-*-symbolic`，`wght=500`，见 [icons](./icons.md)）；等级和认证见徽章。统计/互动字形用 `StatIcon`（见 card-stats）。
- **尺寸（px）**：`10`（缩略图删 ×/OSD 单选）、`12`（行内徽章/副标题标）、`14`（`StatIcon` 默认/对勾/新动态横幅）、`16`（按钮/菜单/弹窗/OSD）、`18`（横排 Rail/播放统计/`ArticleBar`/`DynActionRow`）、`20`（全屏 OSD/竖排 Rail 账户占位/播放窗标签栏折叠与主页按钮图标）、`24`（竖排 Rail 目的地/投币大标/直播更多/嵌入占位/详情稍后再看与分享）、`28`（`InteractBar` 点赞、投币、收藏）、`32`（扫码/占位）、`64`（`STATUS_PAGE`）。
- **MD3 双态（`FILL=0` ↔ `FILL=1`）**：`Rail` 切线框/`*_FILL`；`InteractBar`、`ArticleBar`、`DynActionRow`、`ReplyRow` 随 `INTERACT_DONE` 调 `StatIcon::set_filled(bool)`（`Like`/`Dislike`/`Coin`/`Star`），仅变更时 `queue_draw()`，无定时器/动画。

### 间距与同类控件形态

- **4px 栅格**：间距/内边距取 `4 / 6 / 8 / 12 / 16 / 24`，列表行点击高 ≥ `32px`。
- **输入框**：页面搜索统一经 `widgets::search_entry::{new, clamp}` 构造 `SearchEntry` + `LIBRARY_SEARCH`（高 34、`md`、宽上限 520）；对话框单行用 `adw::EntryRow`；浮层搜索框 `md`；多行输入复用 `REPLY_INPUT`（`lg`）。
- **图标钮与互动基类**：顶栏/行内图标钮挂 `["flat", theme::ICON_BTN]`（32×32、`md`）；芯片 `CHIP_BTN`（高 32、`pill`）；状态页主钮 `STATUS_PILL`（高 40、`pill`，勿叠 `"pill"`）。使用 `theme::INTERACT_DONE` 的按钮必挂 `theme::INTERACT_BTN`（`common_buttons_css()` 统一管 `background-color` 过渡与 `* { transition: none }`，防用户 `gtk.css` 拖慢切换）。
- **详情互动行**：五个操作的热区高至少 48px。点赞、投币、收藏的图标与 16/500 计数相隔 8px，操作之间相隔 24px。稍后再看与分享靠右排列，空间不足时一起换行并保持右对齐。
- **浮层、菜单与状态页**：普通动作 / 单选列表必须遵守 [弹出菜单与列表](./pc-desktop-design.md#弹出菜单--popover-列表)，自定义菜单复用 `widgets::popup_menu`；`Popover`/`PopoverMenu` 统一 `has_arrow(false)`、外框 `xl`、行 `sm`；`MenuModel` 用 `theme::menu_button(&menu)`（关箭头）；`ComboRow` 用 `theme::style_combo_row`（关箭头、右对齐、隐藏滚动条）；`adw::StatusPage` 必挂 `theme::STATUS_PAGE`（64px 图标、17/700 标题，spinner 32×32）。焦点环 `2px solid var(--bilinux-focus-ring)`，分隔线 `var(--bilinux-line)`。
- **`theme.rs` 基础区块**：`derived_tokens_css()`、`common_buttons_css()`（`ICON_BTN`/`CHIP_BTN`/`CHIP_BADGE`/`INTERACT_BTN`）、`shell_chrome_css()`、`discover_and_filter_css()`、`account_css()`；其余见 [主题 class](./theme-classes.md)、评论 class、[配色模式](./palette-mode.md)。
- **新增控件必检**：复用 token/class → `icons::*`/`StatIcon` → `--bilinux-radius-*` → `menu_button`/`INTERACT_BTN`/`STATUS_PAGE` → 三档×深浅一致 → 静止 `paints = 0`。

## 禁止

- 普通界面 CSS 裸写非零圆角像素或未登记硬编码色（`#hex`/`rgb`/`rgba`/`hsl`/`@define-color`）。
- `app/src/`（`icons.rs` 外）传空图标名、裸写 `"-symbolic"`、留置未用图标常量，或调无图标 `add_titled(`。
- `theme.rs` 常量外用 `STYLE_PROVIDER_PRIORITY`，或残留孤儿/未登记 `.bilinux-*` class。
- `theme.rs` 外裸调 `.menu_model(...)`/`set_menu_model(...)`，或用 `theme::INTERACT_DONE` 却漏 `theme::INTERACT_BTN`。
- 构造缺 `theme::STATUS_PAGE` 的 `adw::StatusPage` 或带箭头的列表行菜单。
- 为双态切换加定时器、`tick_callback` 或持续 CSS 动画（[frame-pacing](../architecture/frame-pacing.md)）。

## 验证

- `python3 scripts/dev/ui_audit.py`（9 项门禁含 `menu_button`、`INTERACT_BTN` 与 `pc-desktop-design`，末行 `RESULT ui-audit PASS errors=0 warnings=0`）与 `python3 scripts/dev/test_ui_audit.py`。
- `cargo test -p bilinux -- theme icons stat_icon`；Xvfb 跑 `palette_layers_parse_install_and_follow_dark` 与 `icon_theme_resolves_all_bundled_icons_and_recolors`；上屏核对三档配色×深浅且静止 `paints = 0`。

## 相关

- [设计 token](./design-tokens.md)、[配色模式](./palette-mode.md)、视觉规范
- [内置图标体系](./icons.md)、卡片统计项、导航轨
- 筛选条与状态页、页面外壳
- [主题 class](./theme-classes.md)、评论 class、[出帧硬规定](../architecture/frame-pacing.md)、[PC 桌面设计](./pc-desktop-design.md)
