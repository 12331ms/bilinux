//! `open timing:` info lines from a click on a video to its first frames
//! (`BILINUX_STATS=1` only; otherwise every call returns at once).
//!
//! [`begin`] (the click) starts a new open; each later point is logged at
//! most once per open, with the time since the click and since the previous
//! logged point:
//!
//! ```text
//! open timing: click
//! open timing: playurl done +412.3ms (+201.0ms)
//! open timing: video subsurface created +731.9ms (+0.9ms) new=0.8ms
//! ```
//!
//! Callable from any thread (network phases run on tokio, the danmaku
//! subsurface's first frame on `dm-compose`). Measurement only: nothing
//! here changes behaviour.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

struct Open {
    click: Instant,
    last: Instant,
    logged: HashSet<&'static str>,
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("BILINUX_STATS").is_some_and(|v| v == "1"))
}

fn state() -> &'static Mutex<Option<Open>> {
    static STATE: Mutex<Option<Open>> = Mutex::new(None);
    &STATE
}

/// A click that opens a video: starts a new timeline.
pub fn begin() {
    if !enabled() {
        return;
    }
    let now = Instant::now();
    *state().lock().unwrap_or_else(|p| p.into_inner()) = Some(Open {
        click: now,
        last: now,
        logged: HashSet::new(),
    });
    tracing::info!("open timing: click");
}

/// Logs `point` once per open (no-op before the first [`begin`]).
pub fn mark(point: &'static str) {
    mark_with(point, "");
}

/// [`mark`] with a trailing detail (e.g. separately timed sub-steps).
pub fn mark_with(point: &'static str, detail: &str) {
    if !enabled() {
        return;
    }
    let now = Instant::now();
    let (total, step) = {
        let mut guard = state().lock().unwrap_or_else(|p| p.into_inner());
        let Some(open) = guard.as_mut() else {
            return;
        };
        if !open.logged.insert(point) {
            return;
        }
        let step = now.duration_since(open.last);
        open.last = now;
        (now.duration_since(open.click), step)
    };
    if detail.is_empty() {
        tracing::info!("open timing: {point} +{} (+{})", ms(total), ms(step));
    } else {
        tracing::info!(
            "open timing: {point} +{} (+{}) {detail}",
            ms(total),
            ms(step)
        );
    }
}

/// `1.2ms`, for durations in a detail string.
pub fn ms(d: Duration) -> String {
    format!("{:.1}ms", d.as_secs_f64() * 1e3)
}
