# 界面风格与配色模式

> `app/src/theme.rs`、`app/src/appearance.rs`：三档界面风格 / 配色、颜色模式（跟随系统 / 浅色 / 深色）、provider 优先级、各层职责、`appearance.json` 与设置页「外观」组。重述清单见 palette-restate。

## 适用场景

- 改 `theme.rs` 装卸、优先级、新增 `CssProvider` 或 `DESIGN_PALETTE`。
- 改 `appearance.json` 或「外观」组；gtk.css / libadwaita 变更见 palette-restate。

## 必须

### 三档

| `appearance.json` | 控件样式层 | 设计稿颜色层 | 效果 |
|---|---|---|---|
| `style=bilinux`, `palette=design`（默认） | 装 | 装 | 控件 libadwaita 原样，颜色为设计稿取值 |
| `style=bilinux`, `palette=system` | 装 | 卸 | 控件 libadwaita 原样，强调色与底色取自用户 gtk.css |
| `style=system`（`palette` 保留不起作用） | 卸 | 卸 | 完全使用用户 gtk.css，与其它 GTK4 应用一致 |

- 用户 gtk.css（`~/.config/gtk-4.0/gtk.css`）由 GTK 自动加载，应用无法卸载，只能在更高优先级覆盖。
- 卡片结构、圆角、阴影、字体、动效（视觉规范）三档相同。颜色模式三档均生效：`color_scheme`（`system`/`light`/`dark`，默认 `system`）经 `theme::apply_color_scheme` 映射到 `adw::StyleManager::default().set_color_scheme(Default/ForceLight/ForceDark)`（「系统主题」档若外部 `gtk.css` 无 `@media (prefers-color-scheme)`，其硬编码底色受自身约束）。
- 切换即时生效（`add/remove_provider_for_display` 与 `set_color_scheme`），一次性重算、不留持续帧；保存失败 toast，界面状态仍生效。
- 切换出帧时长取决于用户 gtk.css（Noctalia `* { transition: all 0.25s }` 级联 4–5s，无 gtk.css <0.35s）；保留主窗过渡，验收等 ≥8s。`overlays_css()` 设 `popover, popover *:not(spinner) { transition: none; }`，防关闭的 `GtkPopover` 冻结帧时钟导致重开文字滞留旧色约 2s。
- 启动时先于 `theme::install()` 与建窗应用：`theme::apply_saved_appearance()` 先 `apply_color_scheme` 再 `apply_appearance`，在 `AppCoordinator::new` 及 CLI 播放/直播窗 `connect_activate` 里紧跟 `icons::install()` 调用。

### provider 优先级

GTK 级联中 provider 优先级高于选择器特异性：

| 优先级 | 来源 |
|---|---|
| THEME (200) | libadwaita |
| USER (800) | 用户 gtk.css |
| USER + 1 | 控件样式层、设计稿颜色层（`theme::PALETTE_STYLE_PRIORITY`） |
| USER + 2 | bilinux 自有层：`theme.rs` token、`home.rs`、`player.rs`、`rail.rs`（`theme::APP_STYLE_PRIORITY`） |

- 新增 provider 只能用上述两常量，确保自有层盖过配色层。

### 各层能写什么

- **设计稿颜色层**：仅写 `@define-color <name>` 与 `:root` / `window` 上的 `--<name>` 变量，不写控件属性；唯一配色取值源（`theme.rs` `DESIGN_PALETTE`，`design_palette_css(dark)`）。覆盖 accent、window/view/headerbar/sidebar/secondary-sidebar/card/dialog/popover/thumbnail、destructive/success/warning/error（含 `error_color`）、`shade_color`、`scrollbar_outline_color`（dialog `#28282c`/`#f4f4f6`，popover = card，thumbnail = window）。订阅 `StyleManager::dark`，已装时重载、未装时下次装上按当时深浅加载。
- **控件样式层**：仅重述 libadwaita 规则并引用颜色，**不定义颜色**、不含配色 `@media`。文件 `app/src/theme/widget-style.css`（`include_str!`，由 `scripts/dev/palette_audit.py restate` 生成，见 重述清单）。

### 装卸

- `theme::layers_for(style, palette)` 为纯函数；`apply_appearance` 仅按差值 add/remove，幂等；两 provider 只创建一次。
- 所有 bilinux provider 经 `theme::new_provider` 创建，`parsing-error` 打 warn 日志。

### appearance.json

- `config::config_dir().join("appearance.json")`：`{"version":1,"color_scheme":"system"|"light"|"dark","style":"bilinux"|"system","palette":"design"|"system",…}`。缺文件/损坏取默认 `system`/`bilinux`/`design`；逐字段宽松读、未知忽略、不升版本；原子写（0700/0600）。卡片统计见 card-stats。
- 「外观」组：`adw::ComboRow`「颜色模式」（跟随系统 / 浅色 / 深色，三档常驻）、`adw::ComboRow`「界面风格」（bilinux / 系统主题（gtk.css））、`adw::SwitchRow`「使用系统主题色」（仅 bilinux 下可见）。改动先应用再读改写对应字段；保存失败 toast「无法保存外观设置：…」，界面状态仍生效。

## 禁止

- 在控件样式层定义颜色，或在设计稿颜色层写控件属性。
- 新 provider 用 `APPLICATION` / 其它自定优先级，或把 bilinux 自己的层放回 USER + 1（会被配色层盖掉）。
- 用启动时屏蔽 gtk.css、改 `settings.ini` 或要求重启来实现切换。
- 禁用 popover 过渡之外，为切换或深浅变化加定时器 / tick callback。

## 验证

- `cargo test -p bilinux -- theme appearance`：`three_modes_map_to_layers`、`transitions_are_idempotent_and_exact`、`design_palette_defines_colours_only`、`color_scheme_maps_to_adw_and_back` 及 `appearance`（含 `color_scheme_defaults_lenient_and_saves_only_its_field`）。
- Xvfb：`palette_layers_parse_install_and_follow_dark`（含 `color_scheme_applies_and_reloads_layers`、`popover_reopen_after_color_scheme_switch_has_no_stale_text_color`）。
- `rg -n 'STYLE_PROVIDER_PRIORITY' app/src` 只出现在 `theme.rs` 的两个常量定义。
- 上屏：深浅 × 三档六种组合下卡片、文字、设置页控件、OSD 正常；「系统主题」与其它 GTK4 应用一致；切换后静止 `paints` 归零；重启后档位保持。

## 相关

- palette-restate、[design-tokens](./design-tokens.md)、visual-system、widgets-and-pages、[frame-pacing](../architecture/frame-pacing.md)
