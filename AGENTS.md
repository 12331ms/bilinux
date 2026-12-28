# AGENTS.md

`bilinux` is a third-party Bilibili desktop client for Linux (Wayland / niri), built with Rust, GTK4, libadwaita, and `libmpv`.

## Core Goal & Stack

Performance is the sole top priority: video and danmaku playback overhead should stay close to standalone `mpv`, well below browsers and web-wrapper clients.

- **Workspace**: `app/` (GTK4/libadwaita UI binary), `crates/player` (`libmpv` render API + EGL/dmabuf + `dm-compose`), `crates/bili-api` (HTTP/auth/WBI/API client), `crates/bili-live` (live danmaku WebSocket), `crates/danmaku` (protobuf/layout/filter).
- **Video**: `libmpv` renders on a dedicated thread into dmabuf slots. Default (`--video-path surface`) attaches to a self-managed `wl_subsurface` so GTK does not repaint every frame; switches to GTK presentation (`GtkGraphicsOffload`) when OSD or toasts overlap; `GtkGLArea` is the fallback path.
- **Danmaku**: rasterized once into a GPU glyph/SDF atlas and translated by the video clock at monitor refresh (`dm-compose` thread with its own EGL context and fence fd in self-managed mode, GTK bitmap layer in fallback mode). `libass` is kept as an explicit fallback (`BILINUX_DM_RENDER=ass`).
- **Networking & Credentials**: `reqwest` + `tokio`; credentials stored in Secret Service (`oo7` / `gnome-keyring` / `kwallet6`).

## Hard Engineering Constraints

1. **Frame pacing** (`docs/architecture/frame-pacing.md`): the video region redraws **only** when `libmpv` signals a new frame — never driven by frame clock, tick callbacks, or timers. The danmaku layer may follow monitor refresh only while danmaku is enabled, playback is active (not stalled on cache), the window is mapped, and items are visible or imminent; danmaku redraws must not re-render video.
2. **Video-clock driven danmaku**: compute positions from the `mpv` playback-time anchor smoothed against `time-pos`. Never accumulate frame-clock deltas or drive danmaku solely from wall clock.
3. **No idle churn**: ordinary UI animations may run at monitor refresh, must emit zero frames when idle, and must not trigger video redraws.
4. **No display mode / FPS tampering**: never change display mode or refresh rate, and never cap FPS.
5. **Credential & URL privacy** (`docs/architecture/log-redaction.md`): never write `SESSDATA`, `bili_jct`, `refresh_token`, `qrcode_key`, signed stream URLs, or full image/avatar URLs into logs, config files, tests, or fixtures.
6. **PC desktop UI consistency**: UI, layout, and interaction changes must follow `docs/ui/pc-desktop-design.md` (large hit targets, no redundancy, deduplicated info, clear units, alignment & symmetry, clean breathing room) and pass `python3 scripts/dev/ui_audit.py`.

## Verification Commands

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
python3 scripts/dev/ui_audit.py
python3 -B -m unittest scripts/dev/test_ui_audit.py
```

- For performance claims, follow `docs/architecture/perf-measurement.md` (sequential, single window, 12–20 s per-second sampling against standalone `mpv`).
- Avoid launching GUI windows in unattended automation; prefer headless probes and unit tests (`--vo=null --ao=null`).

## Conventions & Documentation

- Write code, identifiers, comments, and commit messages in **English**. Write docs and UI copy in **Chinese** (matching existing files).
- See [CONTRIBUTING.md](./CONTRIBUTING.md) for contribution workflow and [docs/README.md](./docs/README.md) for architecture and UI specifications.
