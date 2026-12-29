# UI 规范索引

本目录由 `python3 scripts/dev/ui_audit.py` 校验，确保普通界面视觉与交互行为一致。

## 规范文档

- [UI 设计系统总纲](./design-system.md) — 圆角、图标、间距、共享控件与 `theme.rs` 基础区块
- [PC 桌面端设计原则](./pc-desktop-design.md) — PC 大屏布局与交互 6 条原则及统一弹出菜单 / popover 列表规范（`ui_audit.py` Check 9 守卫）
- [语义设计 token](./design-tokens.md) — CSS 自定义属性与样式层优先级
- [配色模式](./palette-mode.md) — 三档风格 / 配色与深浅色模式
- [内置图标体系](./icons.md) — 内置 `bilinux-*-symbolic` 图标与 4 向一致性规则
- [主题 CSS class 清单](./theme-classes.md) — 各页面 `bilinux-*` class 与写死颜色例外

## 渲染与出帧契约

- [出帧硬规定](../architecture/frame-pacing.md)
- [自管视频子 surface](../architecture/video-surface.md)
- [弹幕渲染](../architecture/danmaku-render.md)
