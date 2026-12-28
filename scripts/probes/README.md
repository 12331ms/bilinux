# 协议与机制探针（Python，2026-10-20 已实测通过）

一次性调研脚本，作为 Rust 实现的参考，不属于产品代码。只依赖标准库和 `requests`。

| 脚本 | 验证了什么 | 用法 |
|---|---|---|
| `live_danmaku_probe.py` | WBI 签名 → getDanmuInfo → 手写 websocket → protover 2 (zlib) → DANMU_MSG 解析；未登录可用、用户名打码 | `python3 -I live_danmaku_probe.py <房间号> <秒数>` |
| `mpv_sub_reload_test.py` | mpv 播直播流时每 0.5 秒重写 ASS 并 `sub-reload`：字幕文本不中断、time-pos 从 0 开始且没有跳变（只验证了文本层面，没验证画面） | `python3 -I mpv_sub_reload_test.py`（无画面、无声音） |
| `dm_overlay_trace.py` | 弹幕 overlay 原型（`11-01-danmaku-overlay-spike`）的 `BILINUX_DM_TRACE` 分析：P1 步长误差（整像素 / 子像素相位有效位置 / 未取整 / 时钟）、相位分布、重复与跳帧计数，P2 漂移，P3 暂停期间快照数 | `python3 -I dm_overlay_trace.py <trace> --fps 30` |
| `perf_frame_split.py` | `profile.sh` 一轮的主线程 CPU 按阶段归桶（帧时钟 / 布局 / snapshot / 弹幕层 snapshot / GSK 渲染 / 呈现 / 主循环 / 其他），换算成每帧 µs，`--compare` 对比两轮 | `python3 -I perf_frame_split.py /tmp/bilinux-profile/default-dm --compare /tmp/bilinux-profile/default-nodm` |
