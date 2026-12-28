## 变更摘要

<!-- 简述本次改动内容、动机及涉及模块 -->

## 关联 Issue

<!-- 例如 Closes #12 -->

## 自检清单

- [ ] `cargo fmt --all --check` 通过
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` 通过
- [ ] `cargo test --workspace` 通过
- [ ] `python3 scripts/dev/ui_audit.py` 通过（如涉及 UI / CSS / 图标）
- [ ] 遵守出帧硬规定（视频仅随 libmpv 新帧重绘、弹幕仅按视频时钟推进、静止零出帧）
- [ ] 无凭据、Token 或完整取流 URL 进入日志 / 配置 / 测试 fixture
- [ ] 如涉及性能敏感路径，已按 `docs/architecture/perf-measurement.md` 附带对照数据
