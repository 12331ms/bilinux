# 贡献指南 / Contributing

感谢关注 `bilinux`！本项目把**播放与弹幕性能**放在首位，所有改动都应保持低开销、隐私安全与桌面端视觉一致性。

## 环境要求

- **Rust**：≥ 1.92（`edition = "2024"`），需包含 `rustfmt` 与 `clippy`
- **系统依赖**：`gtk4`、`libadwaita`、`libmpv`、`glib-compile-resources`、`pkg-config`（各发行版包名见 [README.md](./README.md#从源码构建)）
- **Python 3**：运行 `scripts/dev/ui_audit.py` 及其单元测试

## 代码结构

| 路径 | 职责 |
|---|---|
| `app/` | GTK4 / libadwaita 界面、`VideoView` / `DanmakuOverlay`、`wl_subsurface` 与独立播放窗口 |
| `crates/player/` | `libmpv` 封装、独立渲染线程、EGL/dmabuf 导出、`dm-compose`、URL 日志脱敏 |
| `crates/bili-api/` | 登录、Cookie 刷新、WBI 签名、Secret Service 存储与 API 请求 |
| `crates/bili-live/` | 直播弹幕 WebSocket 与有界事件队列 |
| `crates/danmaku/` | 弹幕解析、排轨与正则/关键词屏蔽 |
| `docs/` | 核心架构契约、UI 规范与性能测量方法 |

## 不可突破的工程契约

1. **出帧硬规定**（[docs/architecture/frame-pacing.md](./docs/architecture/frame-pacing.md)）：
   - 视频区只在 `libmpv` 通知有新帧时重绘，禁止用帧时钟、tick callback 或定时器驱动视频。
   - 弹幕位置仅由视频时钟锚点推进，禁止累加帧间隔或单独依赖墙钟。
   - 静止界面必须零出帧，普通动画不得连带视频区重绘；禁止修改显示器模式/刷新率或限帧。
2. **隐私与日志脱敏**（[docs/architecture/log-redaction.md](./docs/architecture/log-redaction.md)）：
   - 绝不在日志、配置、错误输出或测试 fixture 中写入 `SESSDATA`、`bili_jct`、`refresh_token`、签名取流 URL 或完整头像/图片 URL。
3. **PC 桌面端 UI 规范**（[docs/ui/pc-desktop-design.md](./docs/ui/pc-desktop-design.md)）：
   - 修改界面、CSS 或图标后须通过 `scripts/dev/ui_audit.py`，避免硬编码普通 UI 颜色、裸 `-symbolic` 图标或破坏既有热区/对齐规则。

## 提交前必跑检查

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 scripts/dev/ui_audit.py
python3 -B -m unittest scripts/dev/test_ui_audit.py
```

若改动涉及渲染路径、弹幕、帧时钟或合成器交互，请按 [docs/architecture/perf-measurement.md](./docs/architecture/perf-measurement.md) 在单窗口环境下采集 12–20 秒逐秒数据，并在 PR 中贴出与独立 `mpv` 或改动前的对照结果。

## 提交与 PR 约定

- `main` 分支已启用 GitHub Ruleset 保护，**禁止直接向 `main` 提交或推送**；所有改动（含发版与文档更新）均须按「独立分支（`feat/`、`fix/`、`docs/`、`chore/`）→ 推送远端并创建 PR → `CI / check` 绿灯 → 合并至 `main`」推进，并在合入后清理分支。
- 可选启用本地防误推钩子：`git config core.hooksPath scripts/dev/git-hooks`（拦截直接推送 `main`，放行特性分支与 `v*` 标签）。
- 发版须先合入 `chore/release-vX.Y.Z` Release PR，再在 `main` 对应提交上打附注标签 `vX.Y.Z` 推送以触发 `.github/workflows/release.yml`；发布完成后另开小 PR 锁定 `packaging/arch/PKGBUILD` 的 tarball SHA-256。
- 代码、标识符、注释、commit message 使用**英文**（建议 Conventional Commits，如 `fix(video_surface): ...`、`feat: ...`、`docs: ...`）。
- 中文文档与 UI 文案保持自然、简洁、带单位。
- 每个 PR 尽量聚焦单一问题，填写 `.github/PULL_REQUEST_TEMPLATE.md` 的验证清单。
- 提交 issue 或 PR 贴日志前请确认已脱敏（详见 [SECURITY.md](./SECURITY.md)）。
