# 普通界面设计 token

> `app/src/theme.rs` 的语义色：CSS 自定义属性、对应 class、何时新增、样式层优先级。OSD 硬编码色不在本契约；配色取值（设计稿颜色层）与三档切换见 [配色模式](./palette-mode.md)；各功能现有的 class 见 [主题 class 清单](./theme-classes.md) 和 评论区 class。

## 适用场景

- 给普通界面上色、加强调、做删除等破坏性操作。
- 新增 CSS class 或 `CssProvider` 规则。
- 改收藏夹三点菜单 / 编辑弹窗 / 确认弹窗的删除强调色。

## 必须

- **全局禁止灰线外描边**。卡片、设置组 `.boxed-list`、气泡、容器、按钮及导航边界不得使用 1px 灰线外描边，一律以底色层级、留白或柔和环境影区分。

- 动手前先读下表，能复用就不新增；新语义色先改本表与 `theme.rs`，再加 class。
- `main.rs` 两条 `connect_activate` 在 `apply_saved_appearance()` 后、建窗前调 `theme::install()`（幂等），同在 `APP_STYLE_PRIORITY` 先装 `derived-tokens`（随 `dark` 重载）再装 `tokens`；独立控件各自调 `install()`。
- 普通界面颜色走 `theme.rs`，优先级 `APP_STYLE_PRIORITY = STYLE_PROVIDER_PRIORITY_USER + 2`（高于 `gtk.css` 与配色层），`home.rs`/`player.rs`/`rail.rs` 共用；业务选择器限 `bilinux-*` 与对话框 class。全局表面和滚动反馈规则统一在 `theme.rs` 中覆盖原生节点。
- token 只用 `var(--…)` / `color-mix` / `currentColor`，配色取值只在设计稿颜色层（[配色模式](./palette-mode.md)）；卡片阴影放 `theme.rs` 常量由 `FeedCard::snapshot` 绘制（视觉规范）。

| token | 取值 | 用途 | class / 作用域 |
|---|---|---|---|
| `--bilinux-line` | `color-mix(in srgb, var(--window-fg-color) 10%/12%, transparent)`（深/浅） | 1px 融合 L 形内容边界线（`PAGE_SURFACE` 内圆角、`PLAYER_SURFACE` 直角）、横排导航单边分隔线、功能性分割条及组内/输入栏分隔线。禁止用于卡片/气泡/按钮外围描边 | `:root, window`（`derived-tokens`） |
| `--bilinux-fill-hover` | 前景 7%/6% | flat 控件悬停底 | `:root, window` |
| `--bilinux-fill-press` | 前景 13%/12% | flat 按下底、账户环悬停 | `:root, window` |
| `--bilinux-fill-select` | 前景 10%/9% | chip 选中中性底、未登录头像圆 | `:root, window` |
| `--bilinux-fill-strong` | 前景 20%/18% | 账户环按下态 | `:root, window` |
| `--bilinux-accent-tint` | `var(--accent-bg-color)` 18%/12% | 普通徽章与完成态 | `:root, window` |
| `--error-bg-color` / `--error-fg-color` | 主题语义红底及对应前景色 | 导航、消息与私信未读计数，消息、私信与动态红点仅取底色 | `RAIL_BADGE`、`CHIP_BADGE`、`WHISPER_UNREAD_BADGE`、`MSG_UNREAD_DOT`、`WHISPER_BIZ_DOT`、`UP_DOT` |
| `--bilinux-rail-active-bg` | `var(--accent-bg-color)` 24%/18% | Rail 选中胶囊 / 未登录账户底 | `:root, window` |
| `--bilinux-focus-ring` | `var(--accent-bg-color)` 70% | 键盘焦点环 | `:root, window` |
| `--bilinux-scroll-thumb` | 前景 28%/30% | 直播聊天 8px 常驻滚动条滑块 | `:root, window` |
| `--bilinux-avatar-ring-hover` / `-press` | 前景 42%/35%、55%/48% | 详情 UP / 直播主播头像环 | `:root, window` |
| `--bilinux-sc-avatar-bg` | `rgb(255 255 255 / 0.22)`（SC 例外） | SC 卡片头像底 | `.bilinux-sc-card` |
| `--bilinux-shell-radius` | `var(--bilinux-radius-2xl)` | 融合外壳非视频页内圆角（圆角见 [design-system](./design-system.md)） | `:root, window`（`tokens`） |
| `--bilinux-scrim-bar` | `rgb(0 0 0 / 0.45)`（封面叠层例外） | 封面 32px 纯色底栏 | `:root, window`（仅 `.bilinux-dyn-video-bar`） |
| `--bilinux-destructive-color` | `var(--destructive-color)` | 破坏性**文字**（「删除」） | `.bilinux-destructive-label` / `-item` |
| `--bilinux-destructive-fill` | `color-mix(..., 70%, var(--window-bg-color))` | 破坏性**按钮背景**（更淡） | `.bilinux-destructive-fill` |
| `--bilinux-mock-video-bg` | `color-mix(..., 12%, var(--window-bg-color))` | 布局编辑器模拟视频底色 | `.bilinux-mock-video` |
| `--bilinux-mock-selected` | `var(--accent-color)` | 布局编辑器选中描边 | `.bilinux-mock-selected` |
| `--bilinux-qr-bg` / `--bilinux-qr-fg` | `#ffffff` / `#000000`（扫码恒定例外） | 登录二维码白底黑码 | `:root, window`（仅 `QR_*` 规则） |

- 各功能已有的 `bilinux-*` class 与写死颜色例外见 [主题 class 清单](./theme-classes.md) 和 评论区 class，新增前先复用并同步登记。
- 两套 token 同色相深浅不同，勿改用 Adwaita `--destructive-bg-color` / `destructive-action`；总览「退出登录」用 flat `--bilinux-destructive-color`，登出确认用 `ResponseAppearance::Destructive`。

## 禁止

- 普通界面写死 `#rrggbb` / `rgb()` / `rgba()`（设计稿颜色层、`theme.rs` 阴影常量、盖在视频上的 OSD、两份 class 清单里列出的叠层 / 看图层 / 时长角标 / 缩略图叠层例外除外，见 OSD）。
- bilinux 自己的 provider 用 `APP_STYLE_PRIORITY` 以外的优先级。
- 同一语义混用 `--destructive-color` 与 `--destructive-bg-color` / `destructive-action`。
- 靠 Adwaita `.error` 给菜单或警示上色（会被用户 `label { color }` 盖掉）。
- 在页面或控件文件里另装一套 destructive CSS。
- 去掉 `main.rs` 启动时的 `theme::install()`，或让某个控件的样式依赖其他控件先调用它。

## 验证

- 三点菜单「删除」与确认弹窗警示字同一文字红；编辑/确认弹窗「删除」按钮同一填充红且更淡；深浅色跟随、同色相。
- `cargo test -p bilinux theme` 含颜色与圆角守卫单测；Xvfb `palette_layers_parse_install_and_follow_dark` 验 0 解析错误且随深浅重载。
- `rg -n 'destructive-action|--destructive-bg-color' app/src/pages/fav.rs app/src/widgets/fav_folder_card.rs` 无命中。
- `rg -n 'bilinux-destructive' app/src` 只出现 `theme.rs` 的定义与引用处。

## 相关

- [设计系统总纲](./design-system.md)、控件与页面写法约定、我的页总览
- OSD（写死颜色例外）、[配色模式](./palette-mode.md)（provider 优先级、设计稿颜色层）、视觉规范（阴影）
- [主题 class 清单](./theme-classes.md)、评论区 class、代码放置
