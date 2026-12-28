//! `BILINUX_STATS=1` per-second counters (M0 requirement R4).
//!
//! One line per second on stderr, parsed by `scripts/accept/m0-onscreen.sh`:
//!
//! ```text
//! stats t=12 mpv_updates=60 renders=60 paints=60 hwdec=nvdec drops=0 delayed=0 fps=60.000 fb=2526x1496 offload=? dm=on reloads=0 gaps=0 maxgap=0.0 restarts=0
//! ```
//!
//! - `mpv_updates`: wakeups from mpv's update callback for which
//!   `mpv_render_context_update` reported a new frame (GLArea path: on the
//!   main thread; offload path: on the render thread)
//! - `renders`: GLArea `render` invocations, or frames the offload render
//!   thread rendered and delivered
//! - `paints`: `after-paint` emissions of the window's frame clock, i.e.
//!   frames the whole window actually produced
//! - `drops` / `delayed`: per-second increase of mpv's `frame-drop-count` /
//!   `vo-delayed-frame-count`
//! - `fps`: `estimated-vf-fps`; `fb`: size of the last rendered framebuffer
//! - `offload`: `0` for the GLArea path (never offloaded). For the offload
//!   path GTK has no API that tells whether the subsurface was actually used
//!   (GdkSubsurface is private), so it prints `?`; check with
//!   `GDK_DEBUG=offload` (`Attaching GdkDmabufTexture ...` vs `🗙 ...`).
//! - `gaps`: adjacent renders more than 1.5 output-frame periods apart
//! - `maxgap`: largest adjacent-render interval this second, milliseconds
//! - `restarts`: `playback-restart` events this second
//! - `dmp`: danmaku frames this second: danmaku subsurface commits while
//!   it exists (own and GTK presentation alike), overlay bitmap snapshots
//!   on the fallback paths (`offload` / `glarea`, after a failure); only
//!   printed in overlay mode, the default danmaku render (`paints` stays the
//!   window count; not printed with the `BILINUX_DM_RENDER=ass` fallback)
//! - `ldm`: live danmaku this second, `<received>/<placed>`: events drained
//!   from the queue (including ones dropped while the clock stopped) and
//!   comments the layout gave a lane; only printed on live pages
//!
//! Cadence fields are appended so parsers of the older fields are unaffected.
//!
//! Nothing here can cause a redraw: the paint counter only connects to
//! `after-paint` (it never calls `begin_updating`), and the 1 Hz reporter
//! only reads counters and mpv properties.

use std::fmt::Write as _;
use std::io::Write as _;
use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::time::Instant;

use gtk4::{glib, prelude::*};
use player::Player;

#[derive(Debug, Default)]
pub struct Stats {
    enabled: bool,
    mpv_updates: AtomicU64,
    renders: AtomicU64,
    paints: AtomicU64,
    fb_w: AtomicU32,
    fb_h: AtomicU32,
    offload: AtomicU8,
    dm: AtomicBool,
    reloads: AtomicU64,
    period_ns: AtomicU64,
    last_render_ns: AtomicU64,
    gaps: AtomicU64,
    max_gap_ns: AtomicU64,
    restarts: AtomicU64,
    dm_overlay: AtomicBool,
    dm_paints: AtomicU64,
    live_dm: AtomicBool,
    live_dm_received: AtomicU64,
    live_dm_placed: AtomicU64,
}

/// What `offload=` reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OffloadState {
    /// Video is composited by GSK (GLArea path).
    No,
    /// Offload requested; whether GTK used a subsurface is unknown.
    Unknown,
}

impl OffloadState {
    fn as_str(self) -> &'static str {
        match self {
            OffloadState::No => "0",
            OffloadState::Unknown => "?",
        }
    }
}

impl Stats {
    /// Enabled iff the environment variable `BILINUX_STATS` is `1`.
    pub fn from_env() -> Self {
        Self {
            enabled: std::env::var_os("BILINUX_STATS").is_some_and(|v| v == "1"),
            ..Default::default()
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_offload(&self, state: OffloadState) {
        self.offload.store(state as u8, Ordering::Relaxed);
    }

    fn offload(&self) -> OffloadState {
        if self.offload.load(Ordering::Relaxed) == OffloadState::Unknown as u8 {
            OffloadState::Unknown
        } else {
            OffloadState::No
        }
    }

    pub fn count_mpv_update(&self) {
        self.mpv_updates.fetch_add(1, Ordering::Relaxed);
    }

    pub fn set_dm(&self, on: bool) {
        self.dm.store(on, Ordering::Relaxed);
    }

    pub fn count_reload(&self) {
        self.reloads.fetch_add(1, Ordering::Relaxed);
    }

    /// Overlay mode: append `dmp=` to the stats line.
    pub fn set_dm_overlay(&self, on: bool) {
        self.dm_overlay.store(on, Ordering::Relaxed);
    }

    pub fn count_dm_paint(&self) {
        self.dm_paints.fetch_add(1, Ordering::Relaxed);
    }

    /// A live danmaku layer exists: append `ldm=` to the stats line.
    pub fn set_live_dm(&self, on: bool) {
        self.live_dm.store(on, Ordering::Relaxed);
    }

    pub fn count_live_dm_received(&self, n: u64) {
        self.live_dm_received.fetch_add(n, Ordering::Relaxed);
    }

    pub fn count_live_dm_placed(&self, n: u64) {
        self.live_dm_placed.fetch_add(n, Ordering::Relaxed);
    }

    pub fn count_restart(&self) {
        self.restarts.fetch_add(1, Ordering::Relaxed);
    }

    pub fn count_render(&self, width: i32, height: i32) {
        self.renders.fetch_add(1, Ordering::Relaxed);
        self.fb_w
            .store(u32::try_from(width).unwrap_or(0), Ordering::Relaxed);
        self.fb_h
            .store(u32::try_from(height).unwrap_or(0), Ordering::Relaxed);
        let now = render_clock_ns();
        let prev = self.last_render_ns.swap(now, Ordering::Relaxed);
        if prev == 0 {
            return;
        }
        let interval = now.saturating_sub(prev);
        self.max_gap_ns.fetch_max(interval, Ordering::Relaxed);
        if is_gap(interval, self.period_ns.load(Ordering::Relaxed)) {
            self.gaps.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// 1 Hz paints-only reporter for player-less pages (home, account). The
    /// full reporter needs an mpv handle; this variant prints just the paint
    /// count so an idle home page can be checked for `paints=0`. While
    /// `suppressed` returns true no line is printed and the counter is left
    /// alone: the visible player page runs the full reporter against it.
    pub fn start_paint_reporter(
        self: &Arc<Self>,
        mut suppressed: impl FnMut() -> bool + 'static,
    ) -> Option<glib::SourceId> {
        if !self.enabled {
            return None;
        }
        let stats = Arc::clone(self);
        let mut t = 0u64;
        Some(glib::timeout_add_seconds_local(1, move || {
            t += 1;
            if !suppressed() {
                let paints = stats.paints.swap(0, Ordering::Relaxed);
                // Same write discipline as the full reporter.
                let _ = writeln!(std::io::stderr(), "stats t={t} paints={paints}");
            }
            glib::ControlFlow::Continue
        }))
    }

    /// Counts frames of `widget`'s frame clock. Call once the widget is
    /// realized (the frame clock exists from then on).
    pub fn attach_paint_counter(self: &Arc<Self>, widget: &impl IsA<gtk4::Widget>) {
        if !self.enabled {
            return;
        }
        let Some(clock) = widget.frame_clock() else {
            tracing::warn!("no frame clock; paints will stay 0");
            return;
        };
        let stats = Arc::clone(self);
        // Only listens: connecting a handler does not make the clock tick.
        clock.connect_after_paint(move |_| {
            stats.paints.fetch_add(1, Ordering::Relaxed);
        });
    }

    /// Starts the 1 Hz reporter on the GTK main thread. The returned source
    /// holds a reference to `player`; remove it to let the player go.
    pub fn start_reporter(self: &Arc<Self>, player: &Arc<Player>) -> Option<glib::SourceId> {
        if !self.enabled {
            return None;
        }
        let stats = Arc::clone(self);
        let player = Arc::clone(player);
        let mut t = 0u64;
        let mut last_drops = read_count(&player, "frame-drop-count", 0);
        let mut last_delayed = read_count(&player, "vo-delayed-frame-count", 0);
        let mut line = String::with_capacity(220);
        Some(glib::timeout_add_seconds_local(1, move || {
            t += 1;
            let drops = read_count(&player, "frame-drop-count", last_drops);
            let delayed = read_count(&player, "vo-delayed-frame-count", last_delayed);
            // "no" when unavailable (no video decoder yet): that reads as
            // "not hardware decoded", the conservative answer.
            let hwdec = player
                .get::<String>("hwdec-current")
                .ok()
                .filter(|s| !s.is_empty() && !s.contains(char::is_whitespace))
                .unwrap_or_else(|| "no".to_owned());
            let fps = player.get::<f64>("estimated-vf-fps").unwrap_or(0.0);
            let period_ns = if fps.is_finite() && fps > 0.0 {
                (1_000_000_000.0 / fps) as u64
            } else {
                0
            };
            stats.period_ns.store(period_ns, Ordering::Relaxed);

            let sample = Sample {
                t,
                mpv_updates: stats.mpv_updates.swap(0, Ordering::Relaxed),
                renders: stats.renders.swap(0, Ordering::Relaxed),
                paints: stats.paints.swap(0, Ordering::Relaxed),
                hwdec: &hwdec,
                drops: drops.saturating_sub(last_drops).max(0),
                delayed: delayed.saturating_sub(last_delayed).max(0),
                fps,
                fb: (
                    stats.fb_w.load(Ordering::Relaxed),
                    stats.fb_h.load(Ordering::Relaxed),
                ),
                offload: stats.offload().as_str(),
                dm: if stats.dm.load(Ordering::Relaxed) {
                    "on"
                } else {
                    "off"
                },
                reloads: stats.reloads.swap(0, Ordering::Relaxed),
                gaps: stats.gaps.swap(0, Ordering::Relaxed),
                maxgap_ms: stats.max_gap_ns.swap(0, Ordering::Relaxed) as f64 / 1e6,
                restarts: stats.restarts.swap(0, Ordering::Relaxed),
                dm_paints: stats
                    .dm_overlay
                    .load(Ordering::Relaxed)
                    .then(|| stats.dm_paints.swap(0, Ordering::Relaxed)),
                live_dm: stats.live_dm.load(Ordering::Relaxed).then(|| {
                    (
                        stats.live_dm_received.swap(0, Ordering::Relaxed),
                        stats.live_dm_placed.swap(0, Ordering::Relaxed),
                    )
                }),
            };
            line.clear();
            sample.write_line(&mut line);
            last_drops = drops;
            last_delayed = delayed;
            // One write per line so it never interleaves with log output.
            // Best effort: a closed stderr must not stop playback.
            let _ = std::io::stderr().lock().write_all(line.as_bytes());
            glib::ControlFlow::Continue
        }))
    }
}

/// One second of statistics.
struct Sample<'a> {
    t: u64,
    mpv_updates: u64,
    renders: u64,
    paints: u64,
    hwdec: &'a str,
    drops: i64,
    delayed: i64,
    fps: f64,
    fb: (u32, u32),
    offload: &'a str,
    dm: &'a str,
    reloads: u64,
    gaps: u64,
    maxgap_ms: f64,
    restarts: u64,
    /// `Some` only in overlay mode; `None` keeps the line unchanged.
    dm_paints: Option<u64>,
    /// `Some((received, placed))` only on live pages.
    live_dm: Option<(u64, u64)>,
}

impl Sample<'_> {
    /// Appends the `stats ...` line (with trailing newline) to `out`. The
    /// format is fixed: `scripts/accept/m0-onscreen.sh` parses it.
    fn write_line(&self, out: &mut String) {
        // Writing into a String cannot fail.
        let _ = write!(
            out,
            "stats t={} mpv_updates={} renders={} paints={} hwdec={} drops={} delayed={} fps={:.3} fb={}x{} offload={} dm={} reloads={} gaps={} maxgap={:.1} restarts={}",
            self.t,
            self.mpv_updates,
            self.renders,
            self.paints,
            self.hwdec,
            self.drops,
            self.delayed,
            self.fps,
            self.fb.0,
            self.fb.1,
            self.offload,
            self.dm,
            self.reloads,
            self.gaps,
            self.maxgap_ms,
            self.restarts,
        );
        if let Some(n) = self.dm_paints {
            let _ = write!(out, " dmp={n}");
        }
        if let Some((received, placed)) = self.live_dm {
            let _ = write!(out, " ldm={received}/{placed}");
        }
        out.push('\n');
    }
}

fn render_clock_ns() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let origin = ORIGIN.get_or_init(Instant::now);
    u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// Adjacent renders more than 1.5 output-frame periods apart. Unknown
/// `period_ns` (0) never counts as a gap.
fn is_gap(interval_ns: u64, period_ns: u64) -> bool {
    period_ns > 0 && u128::from(interval_ns) * 2 > u128::from(period_ns) * 3
}

/// Reads an integer counter property, keeping `fallback` while it is
/// unavailable (before playback starts, between files).
fn read_count(player: &Player, prop: &str, fallback: i64) -> i64 {
    player.get::<i64>(prop).unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::Sample;

    #[test]
    fn line_format_is_stable() {
        let mut out = String::new();
        Sample {
            t: 12,
            mpv_updates: 60,
            renders: 60,
            paints: 60,
            hwdec: "nvdec",
            drops: 0,
            delayed: 0,
            fps: 60.0,
            fb: (2526, 1496),
            offload: "?",
            dm: "on",
            reloads: 0,
            gaps: 0,
            maxgap_ms: 0.0,
            restarts: 0,
            dm_paints: None,
            live_dm: None,
        }
        .write_line(&mut out);
        assert_eq!(
            out,
            "stats t=12 mpv_updates=60 renders=60 paints=60 hwdec=nvdec drops=0 delayed=0 fps=60.000 fb=2526x1496 offload=? dm=on reloads=0 gaps=0 maxgap=0.0 restarts=0\n"
        );
    }

    #[test]
    fn overlay_mode_appends_dmp() {
        let mut out = String::new();
        Sample {
            t: 3,
            mpv_updates: 30,
            renders: 30,
            paints: 240,
            hwdec: "nvdec",
            drops: 0,
            delayed: 0,
            fps: 30.0,
            fb: (1920, 1080),
            offload: "?",
            dm: "on",
            reloads: 0,
            gaps: 0,
            maxgap_ms: 33.4,
            restarts: 0,
            dm_paints: Some(239),
            live_dm: None,
        }
        .write_line(&mut out);
        assert_eq!(
            out,
            "stats t=3 mpv_updates=30 renders=30 paints=240 hwdec=nvdec drops=0 delayed=0 fps=30.000 fb=1920x1080 offload=? dm=on reloads=0 gaps=0 maxgap=33.4 restarts=0 dmp=239\n"
        );
    }

    #[test]
    fn live_page_appends_ldm_after_dmp() {
        let mut out = String::new();
        Sample {
            t: 7,
            mpv_updates: 60,
            renders: 60,
            paints: 0,
            hwdec: "vaapi",
            drops: 0,
            delayed: 0,
            fps: 60.0,
            fb: (1920, 1080),
            offload: "?",
            dm: "on",
            reloads: 0,
            gaps: 0,
            maxgap_ms: 16.7,
            restarts: 0,
            dm_paints: Some(240),
            live_dm: Some((2000, 412)),
        }
        .write_line(&mut out);
        assert_eq!(
            out,
            "stats t=7 mpv_updates=60 renders=60 paints=0 hwdec=vaapi drops=0 delayed=0 fps=60.000 fb=1920x1080 offload=? dm=on reloads=0 gaps=0 maxgap=16.7 restarts=0 dmp=240 ldm=2000/412\n"
        );
    }

    #[test]
    fn gap_at_1_5_period_boundary() {
        assert!(!super::is_gap(15, 10));
        assert!(super::is_gap(16, 10));
        assert!(!super::is_gap(14, 10));
        let period: u64 = 16_666_667;
        assert!(!super::is_gap(period.saturating_mul(3) / 2, period));
        assert!(super::is_gap(period.saturating_mul(3) / 2 + 1, period));
    }

    #[test]
    fn gap_unknown_period_is_never_gap() {
        assert!(!super::is_gap(0, 0));
        assert!(!super::is_gap(1_000_000_000, 0));
        assert!(!super::is_gap(u64::MAX, 0));
    }
}
