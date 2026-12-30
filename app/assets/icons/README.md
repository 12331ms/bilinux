# Bundled UI Icons

Application-bundled symbolic icons for `bilinux`, compiled into the binary via
`glib-compile-resources` (`app/build.rs`) and registered on the GTK4
`IconTheme` under the private namespace `bilinux-*-symbolic` (`app/src/icons.rs`).

## Source & License

- **Icon set**: [Material Symbols](https://fonts.google.com/icons) (Rounded)
- **Packages**:
  - `@material-symbols/svg-500@0.51.0` (`rounded/<slug>.svg`, `wght=500`, `opsz=24`)
  - `@material-symbols/svg-700@0.51.0` (`rounded/search.svg`, used for `bilinux-search-fill-symbolic.svg`)
- **License**: Apache License 2.0 (see [`LICENSE`](./LICENSE))
- **Count**: 78 symbolic SVGs
- 铺满窗口与退出铺满窗口分别使用 Rounded 的 `open_in_full` 和 `close_fullscreen`。

## Normalization Rules

Every file under `scalable/actions/bilinux-*-symbolic.svg` is normalized for
GTK4 symbolic recoloring:

1. Logical size set to `width="24" height="24"`.
2. Single monochrome `<path fill="#222222" d="..."/>` (GTK4 replaces the path
   color with the current CSS `color` for `-symbolic` icons).
3. No `<style>`, `<script>`, `<image>`, or external `http(s)://` references.
4. File naming strictly matches `bilinux-<slug>-symbolic.svg` and has a 1:1
   mapping with `icons.gresource.xml` and `app/src/icons.rs::ALL`.
5. Upstream `@material-symbols/svg-500@0.51.0/rounded/dynamic_feed-fill.svg`
   is identical to `dynamic_feed.svg` (front card stays hollow); for
   `bilinux-dynamics-fill-symbolic.svg`, the inner rectangular cutout subpath
   of the front card is removed so the active variant is solid-filled like
   Material Symbols' `filter_none-fill` and the other `*-fill` navigation icons.
