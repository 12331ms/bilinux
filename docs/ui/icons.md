# 内置图标体系

> 范围：`app/assets/icons/`、`app/build.rs`、`app/src/icons.rs` 的图标资源规范、GResource 编译内嵌、GTK4 `IconTheme` 注册、私有命名空间与新增图标约束。自绘图形另见统计字形与等级和认证徽章。

## 适用场景

- 在 `app/src/` 任何页面、面板或自定义控件中使用图标（`Image`、`Button`、`MenuButton`、`StatusPage`、`ActionRow` 等）。
- 新增或替换内置图标 SVG 资源。
- 调整 `app/build.rs`、`icons.gresource.xml` 或 deb 打包工具链依赖。

## 必须

### 架构与命名空间

- 全应用普通界面与 OSD 图标一律走内置 **Material Symbols Rounded**（Apache 2.0，常规字重 `wght=500`、搜索加粗选中态 `wght=700`，逻辑尺寸 `24×24`），静态编译进二进制（GResource），彻底不依赖系统图标主题（如 `breeze` / `Adwaita`）。
- 资产目录：`app/assets/icons/scalable/actions/bilinux-<slug>-symbolic.svg`（成对实心变体命名 `bilinux-<slug>-fill-symbolic.svg`），由 `app/assets/icons/icons.gresource.xml`（前缀 `/io/github/_12331ms/Bilinux/icons`）声明，经 `app/build.rs` 调用 `glib-compile-resources` 生成 `$OUT_DIR/icons.gresource`。
- **私有前缀强制**：所有图标名必须使用 `bilinux-<slug>-symbolic` 命名空间，防止被任何系统图标主题的同名细线图标遮蔽；后缀 `-symbolic` 使 GTK4 自动按控件当前 CSS `color`（深浅色、强调色、`:disabled`、三档配色）重新着色。
- `app/src/icons.rs` 集中导出全部 `pub const` 图标常量及全量数组 `ALL`；应用代码只能引用 `crate::icons::*`。
- 初始化：`icons::install()` 幂等执行 `gio::resources_register_include!("icons.gresource")`（`Once`）与 `IconTheme::for_display(&display).add_resource_path(RESOURCE_PREFIX)`（`thread_local!`）。在 `main.rs` 两条窗口启动路径、`app_window.rs` 建窗前与 `theme::install()` 内调用，保证正式运行与独立控件 Xvfb 测试无需手工补调即可解析全部图标。

### SVG 归化与新增流程

- 源 SVG 须归化为单色纯矢量：`width="24" height="24"`、`viewBox="0 -960 960 960"`、`<path fill="#222222" .../>`，不含 `<style>`、`<script>`、`<image>`、滤镜或外部 URL。成对 `*-fill-symbolic.svg` 须核对与线框版路径确实不同（上游个别 `-fill` 文件可能与线框相同，如 `dynamic_feed-fill`，需去内镂空并记入 `app/assets/icons/README.md`）。
- 新增图标四步同步：放入 `scalable/actions/bilinux-<slug>-symbolic.svg` → 登记 `icons.gresource.xml` → 在 `app/src/icons.rs` 加常量并加入 `ALL` → 跑通 `icons` 单测与 Xvfb 解析着色测试。
- `app/build.rs` 须对 `icons.gresource.xml`、`scalable/actions` 目录及每枚 `.svg` 输出 `cargo:rerun-if-changed`；不引入额外 Rust crate 依赖，保持 `Cargo.lock` 稳定；`packaging/deb/Dockerfile` 显式安装 `libglib2.0-dev-bin`。

## 禁止

- 图标属性不得传空字符串（含 `Some("")`、`unwrap_or("")`）。可选图标用 `None` 清除。无图标按钮改用纯文字子控件。关注按钮加载及不可用态统一显示 `icons::ADD` 和「关注」，拉黑态只显示「已拉黑」。

- 在 `app/src/`（`icons.rs` 之外）裸写任何 `"-symbolic"` 字符串或依赖系统图标主题名（如 `go-home-symbolic`、`view-list-symbolic`）。
- 对绑定了 `adw::ViewSwitcher` 的 `adw::ViewStack` 调用无图标的 `add_titled`（会导致标签图标槽回退为红框叉 `image-missing`，必须用 `add_titled_with_icon` 传入 `crate::icons::*`）。
- 复用 Freedesktop / Adwaita 无前缀标准名（会被用户系统主题遮蔽）。
- 在内置 SVG 中写死多色/渐变/脚本，或在 `ALL`、磁盘 `.svg`、`icons.gresource.xml` 之间留孤儿或重复路径文件。
- 为图标加载或切换添加定时器或 `tick_callback`。

## 验证

- `cargo test -p bilinux icons`：
  - `all_icons_have_bilinux_symbolic_naming`（前缀 / 后缀 / 去重）
  - `all_icons_match_assets_and_gresource_xml`（`ALL`、磁盘 SVG、`icons.gresource.xml` 双向 1:1 匹配且无重复 SVG 内容）
  - `no_raw_system_symbolic_icons_in_app_src`（`app/src/` 除 `icons.rs` 外 0 裸 `"-symbolic"` 字符串）
  - `no_iconless_view_stack_add_titled`（禁止在 `app/src/` 中调用无图标 `add_titled(`，强制使用 `add_titled_with_icon`）
- Xvfb：`GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 1280x720x24' cargo test -p bilinux icon_theme_resolves_all_bundled_icons_and_recolors -- --ignored --test-threads=1`（全部内置图标 `IconTheme::has_icon == true` 且 symbolic 着色渲染非空像素）。
- 上屏：在非 GNOME 图标主题（如 `breeze`）下巡览各页面与播放器 OSD，0 处红框叉缺失图标、深浅色与三档配色正常随主题着色、静止 `paints = 0`。

## 相关

- [设计 token](./design-tokens.md)、[配色模式](./palette-mode.md)
- 导航轨、控件与页面写法约定
- app 模块清单、[出帧硬规定](../architecture/frame-pacing.md)
