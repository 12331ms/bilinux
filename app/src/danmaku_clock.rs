//! Danmaku overlay clock (default overlay render; unused with the
//! `BILINUX_DM_RENDER=ass` fallback).
//!
//! Playback position extrapolated from an anchor read from mpv `time-pos`.
//! Times are `glib::monotonic_time()` microseconds, the same time base as
//! `GdkFrameClock::frame_time()`. Pure logic: no GTK, no mpv.
//!
//! Drift: `time-pos` is the pts of the last displayed video frame, so each
//! sample lags the true position by 0..1 video frame. The estimate is the
//! maximum over the last [`WINDOW`] samples (each advanced to the latest
//! sample time at the current rate) minus the prediction. Small drift is
//! corrected by a bounded extra rate (`slew`), never by a position jump;
//! only a large error re-anchors.
//!
//! Cache stalls: mpv reports `paused-for-cache` some time after the video
//! froze, so `time-pos` at that point is behind the extrapolated position.
//! [`DmClock::freeze`] stops at the extrapolated position instead, and
//! [`DmClock::resume_from_freeze`] holds there until the video catches up.
//! A user pause freezes the same way (`time-pos` lags the extrapolated
//! position by up to a frame).

use std::collections::VecDeque;

/// Samples kept for the drift estimate.
pub const WINDOW: usize = 8;
/// Largest extra rate used to pull the clock back.
pub const MAX_SLEW: f64 = 0.02;
/// Seconds over which a drift is corrected (`slew = drift / SLEW_SPAN_S`).
pub const SLEW_SPAN_S: f64 = 2.0;
/// Drift above this many seconds re-anchors instead of slewing.
pub const HARD_RESET_S: f64 = 0.5;
/// Window after a speed change during which `autosync` finishes converging
/// A/V offset, so `HARD_RESET_S` stays scaled by the higher of old/new rates.
const RATE_SETTLE_US: i64 = 1_500_000;
/// Frame interval used before the container fps is known (30 fps).
const DEFAULT_FRAME_S: f64 = 1.0 / 30.0;

/// What [`DmClock::sample`] did.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SampleOutcome {
    /// Ignored (paused) or drift within the dead band.
    Hold,
    /// Slew set to the contained value (may be 0 when correction ended).
    Slew(f64),
    /// Drift too large: re-anchored at the sample.
    Reset,
}

#[derive(Debug, Clone)]
pub struct DmClock {
    anchor_pos: f64,
    anchor_us: i64,
    rate: f64,
    slew: f64,
    paused: bool,
    frame_s: f64,
    settle_until_us: i64,
    settle_rate: f64,
    /// `(t_us, time_pos)` since the last hard anchor, newest last.
    samples: VecDeque<(i64, f64)>,
}

impl Default for DmClock {
    fn default() -> Self {
        Self::new()
    }
}

impl DmClock {
    /// Paused at position 0, rate 1.
    pub fn new() -> Self {
        Self {
            anchor_pos: 0.0,
            anchor_us: 0,
            rate: 1.0,
            slew: 0.0,
            paused: true,
            frame_s: DEFAULT_FRAME_S,
            settle_until_us: 0,
            settle_rate: 1.0,
            samples: VecDeque::with_capacity(WINDOW),
        }
    }

    /// Video frame rate; sets the drift dead band to one frame.
    pub fn set_fps(&mut self, fps: f64) {
        self.frame_s = if fps.is_finite() && fps > 0.0 {
            1.0 / fps
        } else {
            DEFAULT_FRAME_S
        };
    }

    pub fn frame_s(&self) -> f64 {
        self.frame_s
    }

    pub fn rate(&self) -> f64 {
        self.rate
    }

    pub fn slew(&self) -> f64 {
        self.slew
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Current anchor `(anchor_us, anchor_pos)`. While a resume holds, the
    /// anchor time is in the future.
    pub fn anchor(&self) -> (i64, f64) {
        (self.anchor_us, self.anchor_pos)
    }

    /// Hard reset: load, seek, pause / resume, enable.
    pub fn reanchor(&mut self, pos: f64, t_us: i64, rate: f64, paused: bool) {
        self.anchor_pos = if pos.is_finite() { pos } else { 0.0 };
        self.anchor_us = t_us;
        self.rate = if rate.is_finite() && rate > 0.0 {
            rate
        } else {
            1.0
        };
        self.slew = 0.0;
        self.paused = paused;
        self.settle_until_us = 0;
        self.settle_rate = 1.0;
        self.samples.clear();
        if !paused {
            self.samples.push_back((t_us, self.anchor_pos));
        }
    }

    /// Changes playback rate at `t_us` while keeping the extrapolated position
    /// continuous (no step backward or forward) and holding a brief settle
    /// margin while mpv's `autosync` converges A/V offset.
    pub fn change_rate(&mut self, t_us: i64, rate: f64) {
        let pos = self.pos_at(t_us);
        let rate = if rate.is_finite() && rate > 0.0 {
            rate
        } else {
            1.0
        };
        self.settle_rate = self.rate.max(rate).max(1.0);
        self.settle_until_us = t_us.saturating_add(RATE_SETTLE_US);
        self.anchor_pos = pos;
        self.anchor_us = t_us;
        self.rate = rate;
        self.slew = 0.0;
        self.samples.clear();
    }

    /// Stops at the extrapolated position at `t_us` (cache stall), so the
    /// stall itself never moves the danmaku. Returns that position.
    pub fn freeze(&mut self, t_us: i64) -> f64 {
        let pos = self.pos_at(t_us);
        let rate = self.rate;
        self.reanchor(pos, t_us, rate, true);
        pos
    }

    /// Runs again after [`freeze`](Self::freeze), given `time_pos` read at
    /// `t_us`. If the video is behind the frozen position by at most
    /// [`HARD_RESET_S`], the clock holds at the frozen position until the
    /// video reaches it (`anchor_us` in the future) and advances from there,
    /// so it never steps back. Otherwise (video ahead, too far behind, or no
    /// reading) it re-anchors at `time_pos` like [`reanchor`](Self::reanchor).
    pub fn resume_from_freeze(&mut self, time_pos: f64, t_us: i64, rate: f64) {
        let frozen = self.pos_at(t_us);
        let rate = if rate.is_finite() && rate > 0.0 {
            rate
        } else {
            1.0
        };
        if !time_pos.is_finite() {
            self.reanchor(frozen, t_us, rate, false);
            return;
        }
        let lead = frozen - time_pos;
        let hold_limit = HARD_RESET_S * rate.max(1.0);
        if lead > 0.0 && lead <= hold_limit {
            let hold_us = (lead / rate * 1e6).round() as i64;
            self.reanchor(frozen, t_us + hold_us, rate, false);
        } else {
            self.reanchor(time_pos, t_us, rate, false);
        }
    }

    /// Predicted position (seconds) at `t_us`. Never before the anchor:
    /// times before `anchor_us` (a holding resume) return `anchor_pos`.
    pub fn pos_at(&self, t_us: i64) -> f64 {
        if self.paused || t_us <= self.anchor_us {
            return self.anchor_pos;
        }
        self.anchor_pos + (t_us - self.anchor_us) as f64 / 1e6 * (self.rate + self.slew)
    }

    /// Feed one `time-pos` reading taken at `t_us`.
    /// Ignored while paused and while a resume holds (before `anchor_us`):
    /// the video is known to be behind then.
    pub fn sample(&mut self, time_pos: f64, t_us: i64) -> SampleOutcome {
        if self.paused || t_us < self.anchor_us || !time_pos.is_finite() {
            return SampleOutcome::Hold;
        }
        if self.samples.len() == WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back((t_us, time_pos));
        let drift = self.drift_at(t_us);
        let scale = if t_us <= self.settle_until_us {
            self.settle_rate
        } else {
            self.rate.max(1.0)
        };
        let hard_reset = HARD_RESET_S * scale;
        if drift.abs() > hard_reset {
            let (rate, paused) = (self.rate, self.paused);
            self.reanchor(time_pos, t_us, rate, paused);
            return SampleOutcome::Reset;
        }
        // Hysteresis: start above one frame, stop below half a frame, so
        // the residual drift ends well inside the dead band.
        let target = if drift.abs() > self.frame_s
            || (self.slew != 0.0 && drift.abs() > self.frame_s / 2.0)
        {
            (drift / SLEW_SPAN_S).clamp(-MAX_SLEW, MAX_SLEW)
        } else {
            0.0
        };
        if target == self.slew {
            return SampleOutcome::Hold;
        }
        self.set_slew(target, t_us);
        SampleOutcome::Slew(target)
    }

    /// Estimated `true − predicted` position at `t_us` from the sample window.
    pub fn drift_at(&self, t_us: i64) -> f64 {
        let best = self
            .samples
            .iter()
            .map(|&(t, p)| p + (t_us - t) as f64 / 1e6 * self.rate)
            .fold(f64::NEG_INFINITY, f64::max);
        if best.is_finite() {
            best - self.pos_at(t_us)
        } else {
            0.0
        }
    }

    /// Changes the extra rate without moving the position at `t_us`.
    fn set_slew(&mut self, slew: f64, t_us: i64) {
        self.anchor_pos = self.pos_at(t_us);
        self.anchor_us = t_us;
        self.slew = slew;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: i64 = 1_000_000;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn extrapolates_from_anchor() {
        let mut c = DmClock::new();
        c.reanchor(10.0, 5 * S, 1.0, false);
        assert!(close(c.pos_at(5 * S), 10.0));
        assert!(close(c.pos_at(6 * S), 11.0));
        assert!(close(c.pos_at(5 * S + 250_000), 10.25));
    }

    #[test]
    fn paused_clock_is_frozen() {
        let mut c = DmClock::new();
        assert!(close(c.pos_at(100 * S), 0.0));
        c.reanchor(42.0, S, 1.0, true);
        assert!(close(c.pos_at(S), 42.0));
        assert!(close(c.pos_at(99 * S), 42.0));
        assert_eq!(c.sample(50.0, 2 * S), SampleOutcome::Hold);
        assert!(close(c.pos_at(3 * S), 42.0));
    }

    const MS: i64 = 1_000;

    /// Clock running from 10.0 at t=0 (30 fps), frozen by a stall at 2 s.
    fn stalled_clock() -> (DmClock, f64) {
        let mut c = DmClock::new();
        c.set_fps(30.0);
        c.reanchor(10.0, 0, 1.0, false);
        let frozen = c.freeze(2 * S);
        (c, frozen)
    }

    #[test]
    fn stall_freezes_at_extrapolated_position() {
        let mut c = DmClock::new();
        c.set_fps(30.0);
        c.reanchor(10.0, 0, 1.0, false);
        let before = c.pos_at(2 * S);
        let frozen = c.freeze(2 * S);
        assert!(close(frozen, before), "stall step {}", frozen - before);
        assert!(c.paused());
        assert!(close(c.pos_at(2 * S), frozen));
        assert!(close(c.pos_at(9 * S), frozen));
        // time-pos read late (117 ms behind) is ignored while frozen.
        assert_eq!(c.sample(frozen - 0.117, 3 * S), SampleOutcome::Hold);
        assert!(close(c.pos_at(3 * S), frozen));
        // Freezing an already frozen clock does not move it.
        assert!(close(c.freeze(5 * S), frozen));
    }

    #[test]
    fn resume_behind_holds_until_video_catches_up() {
        let (mut c, frozen) = stalled_clock();
        let t = 6 * S;
        c.resume_from_freeze(frozen - 0.117, t, 1.0);
        assert!(!c.paused());
        assert_eq!(c.anchor(), (t + 117 * MS, frozen));
        // Holds exactly at the frozen position until t + 117 ms.
        for dt in [0, MS, 50 * MS, 116 * MS, 117 * MS] {
            assert!(close(c.pos_at(t + dt), frozen), "dt={dt}");
        }
        // Samples during the hold are ignored and do not end it.
        assert_eq!(c.sample(frozen - 0.05, t + 67 * MS), SampleOutcome::Hold);
        assert_eq!(c.anchor(), (t + 117 * MS, frozen));
        // Then advances at rate, never decreasing.
        assert!(close(c.pos_at(t + 617 * MS), frozen + 0.5));
        let mut last = f64::NEG_INFINITY;
        for i in 0..2_000 {
            let p = c.pos_at(t - 100 * MS + i * MS);
            assert!(p >= last, "i={i}");
            last = p;
        }
        // After the hold the drift estimate sees the video in step.
        let t2 = t + 117 * MS + S;
        assert_eq!(c.sample(frozen + 1.0, t2), SampleOutcome::Hold);
        assert!(close(c.drift_at(t2), 0.0));
    }

    #[test]
    fn resume_hold_scales_with_rate() {
        let (mut c, frozen) = stalled_clock();
        c.resume_from_freeze(frozen - 0.2, 6 * S, 2.0);
        assert_eq!(c.anchor(), (6 * S + 100 * MS, frozen));
        assert!(close(c.pos_at(6 * S + 600 * MS), frozen + 1.0));
    }

    #[test]
    fn resume_ahead_reanchors_at_time_pos() {
        let (mut c, frozen) = stalled_clock();
        let t = 6 * S;
        c.resume_from_freeze(frozen + 0.03, t, 1.0);
        assert_eq!(c.anchor(), (t, frozen + 0.03));
        assert!(close(c.pos_at(t + S), frozen + 1.03));
        // Equal position: plain re-anchor too.
        let (mut c, frozen) = stalled_clock();
        c.resume_from_freeze(frozen, t, 1.0);
        assert_eq!(c.anchor(), (t, frozen));
    }

    #[test]
    fn resume_far_behind_hard_reanchors() {
        let (mut c, frozen) = stalled_clock();
        let t = 6 * S;
        let tp = frozen - HARD_RESET_S - 0.1;
        c.resume_from_freeze(tp, t, 1.0);
        assert_eq!(c.anchor(), (t, tp));
        assert!(close(c.pos_at(t + S), tp + 1.0));
        // Exactly at the limit still holds.
        let (mut c, frozen) = stalled_clock();
        c.resume_from_freeze(frozen - HARD_RESET_S, t, 1.0);
        assert_eq!(c.anchor(), (t + 500 * MS, frozen));
    }

    #[test]
    fn resume_clears_drift_window() {
        let (mut c, frozen) = stalled_clock();
        c.resume_from_freeze(frozen + 0.01, 6 * S, 1.0);
        // Only the anchor itself is in the window.
        assert!(close(c.drift_at(6 * S), 0.0));
        assert!(close(c.drift_at(7 * S), 0.0));
        // No reading: continue from the frozen position.
        let (mut c, frozen) = stalled_clock();
        c.resume_from_freeze(f64::NAN, 6 * S, 1.0);
        assert_eq!(c.anchor(), (6 * S, frozen));
        assert!(!c.paused());
    }

    #[test]
    fn pos_before_anchor_is_clamped() {
        let mut c = DmClock::new();
        c.reanchor(10.0, 5 * S, 1.0, false);
        assert!(close(c.pos_at(4 * S), 10.0));
        assert!(close(c.pos_at(5 * S), 10.0));
    }

    #[test]
    fn rate_scales_extrapolation() {
        let mut c = DmClock::new();
        c.reanchor(0.0, 0, 2.0, false);
        assert!(close(c.pos_at(S), 2.0));
        c.reanchor(2.0, S, 0.5, false);
        assert!(close(c.pos_at(3 * S), 3.0));
        // Invalid rates fall back to 1.
        c.reanchor(0.0, 0, f64::NAN, false);
        assert!(close(c.rate(), 1.0));
        c.reanchor(0.0, 0, -1.0, false);
        assert!(close(c.rate(), 1.0));
    }

    #[test]
    fn reanchor_resets_slew_and_samples() {
        let mut c = DmClock::new();
        c.set_fps(30.0);
        c.reanchor(0.0, 0, 1.0, false);
        // 0.2 s ahead of the prediction: slews.
        assert!(matches!(c.sample(1.2, S), SampleOutcome::Slew(_)));
        assert!(c.slew() > 0.0);
        c.reanchor(5.0, 2 * S, 1.0, false);
        assert_eq!(c.slew(), 0.0);
        assert!(close(c.pos_at(3 * S), 6.0));
        assert!(close(c.drift_at(2 * S), 0.0));
    }

    #[test]
    fn quantized_samples_within_one_frame_do_not_slew() {
        // time-pos lags the true position by 0..1 frame (30 fps).
        let fps = 30.0;
        let mut c = DmClock::new();
        c.set_fps(fps);
        c.reanchor(0.0, 0, 1.0, false);
        for i in 1..=200 {
            let t = i * 250_000;
            let true_pos = t as f64 / 1e6;
            let lag = ((i * 7) % 10) as f64 / 10.0 / fps;
            assert_eq!(c.sample(true_pos - lag, t), SampleOutcome::Hold, "i={i}");
        }
        assert_eq!(c.slew(), 0.0);
    }

    #[test]
    fn max_of_window_estimates_true_drift() {
        let fps = 30.0;
        let mut c = DmClock::new();
        c.set_fps(fps);
        // Clock started 0.1 s behind the true position.
        c.reanchor(0.0, 0, 1.0, false);
        let offset = 0.1;
        let mut t = 0;
        // Lags cycle so the window always holds one near-zero-lag sample.
        for i in 1..=WINDOW as i64 {
            t = i * 250_000;
            let lag = (i % 4) as f64 / 4.0 / fps;
            c.sample(t as f64 / 1e6 + offset - lag, t);
        }
        // The first sample slewed, so drift is a bit below `offset` now, but
        // the estimate is not dragged down by the up-to-one-frame lag.
        let drift = c.drift_at(t);
        assert!(drift > offset - 2.0 * MAX_SLEW - 1e-9, "drift={drift}");
        assert!(drift <= offset + 1e-9, "drift={drift}");
    }

    #[test]
    fn slew_converges_and_position_stays_continuous() {
        let fps = 30.0;
        let mut c = DmClock::new();
        c.set_fps(fps);
        // Clock is 0.3 s behind: slew, not reset.
        c.reanchor(0.0, 0, 1.0, false);
        let offset = 0.3;
        let frame_us = 1_000_000 / 240;
        let mut last = c.pos_at(0);
        let mut slewed = false;
        let mut t = 0;
        let mut next_sample = 250_000;
        while t < 60 * S {
            t += frame_us;
            if t >= next_sample {
                let true_pos = next_sample as f64 / 1e6 + offset;
                let lag = ((next_sample / 250_000) % 3) as f64 / 3.0 / fps;
                match c.sample(true_pos - lag, next_sample) {
                    SampleOutcome::Reset => panic!("0.3 s drift must not hard reset"),
                    SampleOutcome::Slew(s) => {
                        assert!(s.abs() <= MAX_SLEW + 1e-12);
                        slewed |= s != 0.0;
                    }
                    SampleOutcome::Hold => {}
                }
                next_sample += 250_000;
            }
            let pos = c.pos_at(t);
            let step = pos - last;
            let nominal = frame_us as f64 / 1e6;
            // Never a repeat or a jump: each step is within ±MAX_SLEW of nominal.
            assert!(
                step > nominal * (1.0 - MAX_SLEW) - 1e-9
                    && step < nominal * (1.0 + MAX_SLEW) + 1e-9,
                "t={t} step={step}"
            );
            last = pos;
        }
        assert!(slewed);
        assert_eq!(c.slew(), 0.0, "correction ends");
        let err = (t as f64 / 1e6 + offset) - c.pos_at(t);
        assert!(err.abs() < 1.0 / fps, "residual drift {err}");
    }

    #[test]
    fn slew_change_keeps_position() {
        let mut c = DmClock::new();
        c.set_fps(30.0);
        c.reanchor(0.0, 0, 1.0, false);
        let before = c.pos_at(S);
        assert!(matches!(c.sample(1.2, S), SampleOutcome::Slew(_)));
        assert!(close(c.pos_at(S), before));
    }

    #[test]
    fn negative_drift_slows_down() {
        let mut c = DmClock::new();
        c.set_fps(30.0);
        c.reanchor(0.0, 0, 1.0, false);
        // The max-of-window estimate only sees a clock running ahead once
        // the anchor sample has left the window.
        for i in 1..=WINDOW as i64 {
            let t = i * 250_000;
            c.sample(t as f64 / 1e6 - 0.2, t);
        }
        assert!(c.slew() < 0.0 && c.slew() >= -MAX_SLEW, "{}", c.slew());
    }

    #[test]
    fn large_drift_hard_resets() {
        let mut c = DmClock::new();
        c.set_fps(30.0);
        c.reanchor(0.0, 0, 1.0, false);
        assert_eq!(c.sample(31.0, S), SampleOutcome::Reset);
        assert!(close(c.pos_at(S), 31.0));
        assert_eq!(c.slew(), 0.0);
        assert!(close(c.pos_at(2 * S), 32.0));
    }

    #[test]
    fn unknown_fps_uses_default_band() {
        let mut c = DmClock::new();
        c.set_fps(0.0);
        assert!(close(c.frame_s(), DEFAULT_FRAME_S));
        c.set_fps(f64::NAN);
        assert!(close(c.frame_s(), DEFAULT_FRAME_S));
        c.set_fps(60.0);
        assert!(close(c.frame_s(), 1.0 / 60.0));
    }

    #[test]
    fn change_rate_keeps_position_continuous() {
        let mut c = DmClock::new();
        c.set_fps(30.0);
        c.reanchor(10.0, 0, 3.0, false);
        assert!(matches!(c.sample(13.2, S), SampleOutcome::Slew(_)));
        let before = c.pos_at(2 * S);
        c.change_rate(2 * S, 1.0);
        assert!(close(c.pos_at(2 * S), before));
        assert!(close(c.rate(), 1.0));
        assert_eq!(c.slew(), 0.0);
        assert!(close(c.pos_at(3 * S), before + 1.0));
        // During the 1.5 s settle window after 3x -> 1x, a 0.7 s autosync
        // catch-up slews smoothly instead of hard-resetting.
        assert!(matches!(
            c.sample(before + 1.7, 3 * S),
            SampleOutcome::Slew(_)
        ));
        // After the settle window ends, > 0.5 s drift at 1x hard-resets again.
        assert_eq!(c.sample(before + 4.0, 5 * S), SampleOutcome::Reset);
    }

    #[test]
    fn high_rate_scales_hard_reset_and_resume_hold() {
        let mut c = DmClock::new();
        c.set_fps(30.0);
        c.reanchor(10.0, 0, 3.0, false);
        // +0.8 s media drift at 3x is 267 ms wall time: slew, do not hard reset.
        assert!(matches!(c.sample(13.8, S), SampleOutcome::Slew(_)));
        // -0.8 s media drift after the anchor leaves the window also slews.
        c.reanchor(10.0, 0, 3.0, false);
        for i in 1..=WINDOW as i64 {
            let t = i * 250_000;
            let outcome = c.sample(10.0 + t as f64 / 1e6 * 3.0 - 0.8, t);
            assert_ne!(outcome, SampleOutcome::Reset);
        }
        assert!(c.slew() < 0.0);
        // > 1.5 s media drift (> 500 ms wall time at 3x) still hard resets.
        assert_eq!(c.sample(30.0, 3 * S), SampleOutcome::Reset);

        let (mut frozen_c, frozen) = stalled_clock();
        frozen_c.resume_from_freeze(frozen - 0.9, 6 * S, 3.0);
        assert_eq!(frozen_c.anchor(), (6 * S + 300 * MS, frozen));
    }
}
