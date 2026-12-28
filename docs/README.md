# bilinux 文档索引

本目录收录项目的核心架构契约、性能测量口径和 UI 设计规范。

## 架构与性能

- [出帧硬规定](./architecture/frame-pacing.md) — 视频 / 弹幕 / 普通界面的出帧条件与时钟规则
- [自管视频子 surface](./architecture/video-surface.md) — Wayland `wl_subsurface`、`dmabuf` 异步协商与回退策略
- [硬解与 GPU](./architecture/decode-and-gpu.md) — `nvdec` / `vaapi` 自动选择、EGL 设备匹配与零拷贝要求
- [弹幕渲染](./architecture/danmaku-render.md) — `dm-compose` SDF 距离场与 GTK 位图兜底路径
- [日志脱敏](./architecture/log-redaction.md) — 凭据、URL、依赖库日志与 `Debug`/`Display` 脱敏规范
- [性能测量方法](./architecture/perf-measurement.md) — 单窗口、逐秒采样、与独立 `mpv` 对照的复现规范

## UI 设计规范

- [UI 规范索引](./ui/index.md) — 界面视觉系统与 `scripts/dev/ui_audit.py` 门禁入口
- [UI 设计系统总纲](./ui/design-system.md) — 圆角、图标、间距与共享控件形态
- [PC 桌面端设计原则](./ui/pc-desktop-design.md) — 大热区、去冗余、信息去重、带单位、对齐与对称、简约与呼吸感
- [语义设计 token](./ui/design-tokens.md) — `app/src/theme.rs` 中的语义色与样式层规则
- [配色模式](./ui/palette-mode.md) — 三档风格 / 配色、颜色模式与 provider 优先级
- [内置图标体系](./ui/icons.md) — Material Symbols Rounded 图标资源与归一化规范
- [主题 CSS class 清单](./ui/theme-classes.md) — 各页面 CSS class 登记与颜色例外
