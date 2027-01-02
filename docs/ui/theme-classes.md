# 主题 class 清单

> 范围：`app/src/pages/home.rs` CSS 里推荐卡片的名次角标与不感兴趣变暗，`app/src/theme.rs` 里动态信息流卡片、详情页互动按钮行、看图层、专栏正文现有的 class，以及其中写死颜色的例外。上色规则和 token 在 [设计 token](./design-tokens.md)；评论区的 class 在 评论区 class。

## 适用场景

- 给推荐卡片、动态信息流卡片、详情页互动按钮行、看图层或专栏正文新增、修改 class。
- 新功能要加 class，先查这里有没有能复用的。

## 必须

- `.bilinux-osd-heatmap` 用于原生进度条下方的静态高能曲线层：颜色继承 `--osd-accent`，以 0.32 透明度填充槽道上方；不接收事件或焦点。有效数据和当前文件时长同时就绪时，小窗增加 12px、全屏增加 18px 空间，原进度条热区不变；无数据时不占额外高度，无动画。
- `.bilinux-osd-seek-preview` 用于进度条上方的独立预览浮窗，复用 `--osd-popover-bg` 和 `--osd-fg`。外框使用 `--bilinux-radius-xl`（12px），内边距 6px，画面按 `--bilinux-radius-sm`（6px）裁剪，使上方内外圆角同心。浮窗不接收事件或焦点，不改变视频和进度条布局。悬停跟随指针，拖动跟随滑块。图片来自当前分 P 的真实快照拼图，没有图片时仅显示目标时间，无动画。
- 播放器（`pages/player.rs`）的 `.bilinux-osd-bottom.bilinux-osd-portrait` 只在视频格小于 380px 时生效，左右内边距为 4px，沿用原渐变与无动画规则。

- 封面与无框卡（`home.rs`）：`.bilinux-media-card`（透明无盒）、`.bilinux-rank[-top]`、`.bilinux-feed-dimmed`（首页、不感兴趣）。
- 动态与详情（`dynamics_css()`）：`DYN_MASONRY*`、`DYN_UP_TITLE`、`UP_STRIP`/`UP_STRIP_SCROLL`/`UP_SLOT*`/`UP_ALL_AVATAR`/`UP_AVATAR_RING`/`UP_DOT`、`DYN_LIVE_*`（复用 `LIVE_RING`）、`button.bilinux-dyn-new-banner`、`DYN_CARD_BODY`/`DYN_AUTHOR_NAME`/`DYN_AUTHOR_TIME`/`DYN_CARD_NARROW`/`DYN_TOPIC`/`DYN_TITLE`/`DYN_BODY`/`DYN_MORE`/`DYN_ACCENT`/`DYN_PINNED`/`DYN_NESTED`/`.bilinux-dyn-video-cover`、`DYN_FORWARD*`、`DYN_COMPACT*`、`DYN_ACTION_BAR`/`DYN_ACTION*`（已赞复用 `INTERACT_DONE`）、`DYN_DETAIL*`/`DYN_PICS_GRID`/`DYN_PIC*`/`DYN_PANED`。
- `UP_STRIP_SCROLL`（`bilinux-up-strip-scroll`）：横滚使用常驻、非覆盖式滚动条，固定留出轨道以免遮住昵称；左右原生 undershoot 32px 渐隐到 `--window-bg-color`，透明底、无 border / box-shadow；`UP_ALL_AVATAR`（`bilinux-up-all-avatar`）清「全部」格默认渐变改 `--bilinux-fill-select` 纯色底 + `--window-fg-color` 图标；见 UP 头像栏。
- `PAGE_SURFACE` / `PLAYER_SURFACE` 在左/右停靠时绘制连续 L 形 1px `--bilinux-line` 边界（`PAGE_SURFACE` 带 14px `--bilinux-shell-radius` 内圆角、`PLAYER_SURFACE` 保持直角零圆角，全屏经 `PLAYER_SURFACE_FULLSCREEN` 清零），对接侧 `.bilinux-rail-left/right` 隐藏自身边线，顶/底停靠由 `.bilinux-rail-top/bottom` 与表面顶线分隔。
- `PLAYER_TABS_HEADER`（`.bilinux-player-tabs-header`，高 52px、四边 8px 内边距）与 `PLAYER_TABS_BOTTOM`（`.bilinux-player-tabs-bottom`，四边 8px 内边距）分别承载共用 `PLAYER_TABS_ACTION`（`.bilinux-player-tabs-action`）的顶部「收起标签栏」与底部「返回主窗口」紧凑按钮：高 36px、水平内边距 8px、`--bilinux-radius-md` 圆角、`20px` 图标，角落距窗口左右/上下边界均为 8px（图标位置固定 `16px`），收起态均为 36×36 图标热区、展开态同步紧凑包裹图标与 5 字文案，不随侧栏拉宽伸展。
- `REPLY_COMPOSER` 和 `WHISPER_COMPOSER` 共用窗口底色。输入框 `REPLY_INPUT` 和 `WHISPER_COMPOSER_INPUT` 使用 `--bilinux-fill-hover`。
- `PLAYER_TABS_SPLITTER`（`.bilinux-player-tabs-splitter`）专用于独立播放窗标签栏右缘的 7px 透明拖动手柄，紧贴 `PLAYER_SURFACE` 1px 左边线，不画双线、不设边框与动画。
- `DETAIL_NOTICE_ICON`（`.bilinux-detail-notice-icon`）用于统计行的禁止转载与平台声明图标。18px 居中，使用 `--bilinux-destructive-color`。统计行容器保持完全不透明，仅普通图标与文字应用 `--dim-opacity`。
- 简介 UP 组复用直播的 `AVATAR_RING` 与 `LIVE_META`，48px 头像，粉丝数使用 12/400、16px 行高。播放统计和下方的 BV 号共用 `DETAIL_STATS` 与 `dim-label`，14/400、20px 行高、等宽数字。
- 详情互动行：保留 `INTERACT_BTN`、`INTERACT_DONE`；`DETAIL_INTERACT_BTN` 在常态、悬停、按下与完成态均透明无底框，以 `--accent-color` 与完成态实心图标反馈，热区高 ≥48px。28px 图标与 16/500 计数相隔 8px，三项间距 24px。首项以 CSS 左移 4px 抵消图标环内缩，与上方播放图标左对齐。子节点 `transition: none`。三连用 36px 的 `ChargeRing`（`DETAIL_CHARGE_RING`），描边 2.5px。稍后再看与分享用 `DETAIL_INTERACT_CIRCLE`，48×48px 热区、24px 图标。
- 详情与直播（`detail_live_css()`，零写死色）：`PANEL_PANED`/`SURFACE`/`HEADER*`/`TITLE`/`COUNT`/`TABS`/`IN_TABS`/`SEGMENTED*`；`AVATAR_RING`；`DETAIL_*`/`PARTS_*`/`RELATED_*`；`LIVE_INFO`/`TITLE`/`BADGE*`/`META`/`RETRY`/`STREAMER_*`/`CHAT_*`/`JUMP_BTN`；`SC_STRIP`/`BODY`/`PAGER`/`NAV`。
- 专栏（`article_css()`，零写死色与 `box-shadow`/`transition`）：`ARTICLE_*`（含 `LIST_*`、`FORMULA_INVERT/COLORED` 随深浅重载；见 article-page）。
- 搜索页（`search_css()`，零写死色）：`SEARCH_WORD*`（单列记录行高 40px、`md` 圆角、透明底与悬停反馈）、`SEARCH_HOT_*`、`USER_CARD` / `USER_LEVEL`、`UP_CARD` / `UP_VIDEO`；搜索与 `@` 联想共用 `MENTION_POPUP` / `MENTION_ROW` 及 `.bilinux-mention-row.bilinux-reply-highlight`。
- 直播 tab（`theme.rs`）：`LIVE_RING`、`LIVE_FOLLOW*`、`LIVE_SLOT*`、`LIVE_MORE_DOT`（见 live-discover、live-follow-strip）。
- 筛选条、页脚与状态页：`FILTER_BAR*`、`FILTER_DROP`、`FILTER_SET`、`WEEKLY_DROP`、`LIST_END`、`LIST_END_RESERVE`、`STATUS_PAGE`、`STATUS_PILL`（见 filter-bar）。
- 未读计数（`common_buttons_css()`）：`RAIL_BADGE`、`CHIP_BADGE`、`WHISPER_UNREAD_BADGE` 使用主题语义红底和对应前景色，单个数字 18×18 正圆，`UNREAD_MULTI` 两位数左右各留 5px，`UNREAD_WIDE` 的 `99+` 各留 4px。红点 `MSG_UNREAD_DOT`、`WHISPER_BIZ_DOT`、`UP_DOT` 使用同一底色。
- 通用顶栏与芯片：`ICON_BTN`（32×32 flat）、`CHIP_BTN`（32 高选中 `--bilinux-fill-select`）、`CHIP_BADGE`；导航轨 `RAIL_*` 见 rail；外壳 `SHELL_*` / `PAGE_*` 见 page-chrome。
- 空间 `SPACE_*` / `CHIP_COUNT`（space-page）；合集 `COLLECTION_TAG*`（space-seasons）；资料库 `LIBRARY_*` / `FAV_*`（fav-page、library-pages）；账户 `QR_*` / `ACCOUNT_*` / `ERROR_*` / `OVERVIEW_TILE`（mine-overview）。
- 关注与合集（`follow_season_css()`）：`FOLLOW_CHIP_SCROLL`、`USER_ROW*`、`FOLLOW_DIALOG_*`、`CREATOR_BTN`（follow-manage、follow-dialogs）。
- 关于页（`settings_css()`，零写死色）：`ABOUT_HERO`（`bilinux-about-hero`，居中标识区留白）、`ABOUT_ICON`（`bilinux-about-icon`，96px 全彩应用图标）、`ABOUT_NAME`（`bilinux-about-name`，应用名称）、`ABOUT_VERSION`（`bilinux-about-version`，可复制版本号的胶囊按钮）。颜色引用主题变量，圆角使用 `--bilinux-radius-pill`。
- 设置页（`settings_css()`）：`SETTINGS_*`（settings-page）、`SHORTCUT_*`（shortcuts）；消息页（`messages_css()`）：`MSG_*`/`WHISPER_*`（messages-page）。
- 次级浮层与对话框（`overlays_css()`，零写死色）：`NEUTRAL_PILL`、`COIN_OPTION*`、`DIALOG_ERROR_ROW`、`DIALOG_SINGLE_LIST`、`DIALOG_CHECK`、`FAV_SKELETON_CHECK`、`FAV_SKELETON_BAR`、`FAV_SKELETON_SUB`、`CONFIRM_WARN`、`DESTRUCTIVE_TEXT`、`REPOST_INPUT`、`MENTION_GROUP`、`EMOTE_SEP` / `EMOTE_TABS*` 及原生 `popover.menu` 几何；`POPUP_MENU`（`bilinux-popup-menu`）、`MENU_BODY`（6px 外层列表留白）、`MENU_ROW`（与原生 modelbutton 共用行几何和 hover / active）、`MENU_AVATAR_ROW`（头像行 content box 最小高 32px、padding `6px 12px 6px 6px`，外高 44px）、`MENU_AVATAR_ACTION_ROW`（配对图标动作行 content box 最小高 44px，继承对称 `0 12px` padding，外高 44px；不改普通行基准）由 `widgets::popup_menu` 统一使用，见 [弹出菜单规范](./pc-desktop-design.md#弹出菜单--popover-列表)。
- 例外：二维码 `--bilinux-qr-bg` / `--bilinux-qr-fg`（白底黑码）；动态视频块 `.bilinux-dyn-video-bar`（`--bilinux-scrim-bar` = `rgb(0 0 0 / 0.65)` 渐变遮罩 + 白字）与「长图」角标（`.bilinux-duration`）属封面叠层写死色；看图层 `.bilinux-image-viewer` 写死 `#000`；直播 SC `.bilinux-sc-card` / `.bilinux-sc-price` / `.bilinux-sc-tier-1…-6` 写死 B 站档色（见 live-sc-style）。均不可用于普通界面。

## 禁止

- 把盖在图片上的叠层 class 或看图层的写死颜色拿到普通界面复用。
- 新增 class 时自己定义颜色取值（只引用主题色和 token，见 [设计 token](./design-tokens.md)）。

## 验证

- 代码审查：`theme.rs` 里这几类 class 的选择器、取值和上面一致；新增的 class 已经记在这里。
- 切换深浅色：除列出的例外，这些 class 的颜色都跟随主题。

## 相关

- [设计 token](./design-tokens.md)
- 评论区 class
- 动态信息流卡片、视频互动、图文动态详情页
- 视觉规范（时长角标）
