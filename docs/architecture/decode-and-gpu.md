# 解码、mpv 共同选项与双显卡

> `crates/player` 的 mpv 选项与 EGL device 选择（`egl.rs`），以及在本机（RTX 4060 + AMD 核显，niri）上测量时的显卡 / 合成器设置。

## 适用场景

- 改 mpv 选项（同步、硬解、脚本）或 EGL device 选择逻辑。
- 排查硬解拷回内存、帧在两块显卡之间拷贝。
- 做性能测量前确认 niri 窗口规则。

## 必须

### mpv 共同规则（两条视频路径都适用）

- 保持 `video-sync=audio`，并固定 `audio-buffer=0.08`、`autosync=60`（保持片源帧率驱动不额外出帧，同时消除倍速起停时的音频时钟跳变丢帧与同步停顿）。
- 硬解默认 `hwdec=nvdec,vaapi`（非 CUDA EGL 设备启动前切为 `vaapi,nvdec`）：NVIDIA 上 CUDA–GL 互通在桌面 GL 4.6 和 GLES 3.2 下都是零拷贝（`hwdec-current == "nvdec"`）；非 NVIDIA / 双卡优先按合成器 `preferred_render_node` 选 EGL device。vulkan 硬解与 OpenGL 渲染不互通。
- 嵌入式 libmpv 关闭 `ytdl` 和 `load-scripts`；其余 `load-*` 经 `optional_extra` 设置以兼容 `libmpv 0.37`。

### 双显卡

eDP-1 由 RTX 4060（`renderD128`）直接驱动。解码、GTK 渲染、mpv 渲染都必须在 NVIDIA 上，避免帧在两块显卡之间拷贝。

- 双卡环境优先选合成器 `preferred_render_node`（同节点 NVIDIA 用 `EGL_NV_device_cuda` 决胜）；无匹配节点时再退回 `EGL_NV_device_cuda` → 其余节点。
- 没有 NVIDIA EGL 设备时渲染线程会落到 Mesa（AMD 核显）上，nvdec 失去零拷贝，日志会告警 `video frames are not zero-copy`。

### niri 窗口规则（测量时）

全局 `opacity 0.9` + 背景模糊会让合成成本算到被测程序头上；bilinux 需要与 mpv 同样的 `opacity 1.0` 规则。

## 禁止

- 使用 `display-resample`、`interpolation`。
- 用 vulkan 硬解配 OpenGL 渲染。
- 只按节点名（`renderD128`）选 EGL device。

## 验证

- 播放时 `hwdec-current == "nvdec"`，日志里有 `VO: [libmpv] … cuda[nv12]`，没有 `video frames are not zero-copy` 告警。
- 测量前检查 niri 配置里 bilinux 与 mpv 都命中 `opacity 1.0` 规则。

## 相关

- [默认视频路径（自管子 surface）](./video-surface.md)、offload 路径、GLArea 兜底路径
- libass 兜底路径（帧率滤镜下仍须 `nvdec`）
- [性能测量](./perf-measurement.md)、性能剖析
