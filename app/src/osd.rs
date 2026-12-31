//! OSD helpers that do not depend on GTK or mpv: time formatting, clamping,
//! and the auto-hide state machine driven by injected timestamps.

use std::time::{Duration, Instant};

/// Status-label text: quality when present; never repeats pause state.
pub fn playing_text(_paused: bool, quality: &str) -> String {
    quality.to_owned()
}

/// Width of the whole video cell, including letterboxing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsdWidthTier {
    Wide,
    TwoRow,
    Compact,
    Narrow,
    Portrait,
}

impl OsdWidthTier {
    pub fn from_width(width: i32) -> Self {
        match width {
            1280.. => Self::Wide,
            720..1280 => Self::TwoRow,
            560..720 => Self::Compact,
            380..560 => Self::Narrow,
            _ => Self::Portrait,
        }
    }

    pub fn compact(self) -> bool {
        self == Self::Compact || self.narrow()
    }

    pub fn narrow(self) -> bool {
        matches!(self, Self::Narrow | Self::Portrait)
    }
}

/// Both time labels keep the same width throughout one duration tier.
pub fn time_width_chars(duration: f64) -> i32 {
    if duration.is_finite() && duration >= 3600.0 {
        7
    } else {
        4
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TopStatusParts {
    pub quality: bool,
    pub group: bool,
}

pub fn top_status_parts(_paused: bool, quality: &str, narrow_hide_quality: bool) -> TopStatusParts {
    let quality = !quality.is_empty() && !narrow_hide_quality;
    TopStatusParts {
        quality,
        group: quality,
    }
}

/// Index of the active chapter at `pos_s`: the last chapter whose `from_s <= pos_s`.
/// Returns `None` when `chapters` is empty, `pos_s` is invalid, or `pos_s` is
/// before the first chapter.
pub fn active_chapter_index(chapters: &[bili_api::VideoChapter], pos_s: f64) -> Option<usize> {
    if chapters.is_empty() || !pos_s.is_finite() || pos_s < 0.0 {
        return None;
    }
    let mut active = None;
    for (i, ch) in chapters.iter().enumerate() {
        if (ch.from_s as f64) <= pos_s {
            active = Some(i);
        } else {
            break;
        }
    }
    active
}

/// Normalized `(0.0, 1.0)` tick positions for chapter boundaries strictly
/// inside `[0, duration_s]`, filtering ticks closer than `0.002` apart.
pub fn chapter_tick_fractions(chapters: &[bili_api::VideoChapter], duration_s: f64) -> Vec<f64> {
    if !duration_s.is_finite() || duration_s <= 0.0 || chapters.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for ch in chapters {
        let from = ch.from_s as f64;
        if from <= 0.0 || from >= duration_s {
            continue;
        }
        let frac = from / duration_s;
        if frac <= 0.0 || frac >= 1.0 {
            continue;
        }
        if out.last().is_some_and(|&prev: &f64| frac - prev < 0.002) {
            continue;
        }
        out.push(frac);
    }
    out
}

/// Horizontal center coordinate of a tick or slider knob inside a `GtkScale`
/// trough whose thumb radius is `slider_r`.
pub fn tick_x(frac: f64, width: f32, slider_r: f32) -> f32 {
    let f = if frac.is_finite() {
        frac.clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let span = (width - 2.0 * slider_r).max(0.0);
    slider_r + f * span
}

/// True when a tick at `x` falls under the slider knob clearance zone.
pub fn tick_overlaps_slider(x: f32, slider_x: f32, slider_r: f32) -> bool {
    (x - slider_x).abs() <= slider_r + 1.5
}

/// Whether the in-video top OSD bar should be shown. Pages wrapped in an
/// external header bar (`DetailPage` / `LivePage`) hide the in-video top bar
/// until fullscreen or window-fill hides the header. Standalone CLI windows
/// always show the title with the OSD.
pub fn top_bar_visible(osd_visible: bool, expanded: bool, has_external_header: bool) -> bool {
    osd_visible && (expanded || !has_external_header)
}

/// Formats a playback position. NaN, infinities, and negatives become `0:00`.
/// Values under one hour are `m:ss`; otherwise `h:mm:ss`. Fractional seconds
/// are truncated so the label only changes on a whole-second boundary.
pub fn format_time(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.0 {
        return "0:00".into();
    }
    let total = secs as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let seconds = total % 60;
    if hours == 0 {
        format!("{minutes}:{seconds:02}")
    } else {
        format!("{hours}:{minutes:02}:{seconds:02}")
    }
}

/// Margin from the end of a file used to decide whether a seek target has
/// clearly moved away from EOF (seconds).
pub const EOF_MARGIN_S: f64 = 0.25;

/// True when `target` is finite and strictly more than [`EOF_MARGIN_S`] before
/// a valid positive `duration`.
pub fn is_away_from_eof(target: f64, duration: Option<f64>) -> bool {
    if !target.is_finite() {
        return false;
    }
    let Some(dur) = duration.filter(|d| d.is_finite() && *d > 0.0) else {
        return false;
    };
    target < (dur - EOF_MARGIN_S).max(0.0)
}

/// Tracks an in-flight `Absolute` seek so optimistic OSD timeline updates do
/// not snap back to stale `time-pos` before mpv finishes seeking.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PendingSeek {
    target: f64,
    started_at: Instant,
}

impl PendingSeek {
    pub const SETTLE_GRACE: Duration = Duration::from_millis(200);
    pub const TIMEOUT: Duration = Duration::from_secs(3);
    pub const SETTLE_TOLERANCE_S: f64 = 2.0;

    pub fn new(target: f64, now: Instant) -> Self {
        let clamped = if target.is_finite() && target >= 0.0 {
            target
        } else {
            0.0
        };
        Self {
            target: clamped,
            started_at: now,
        }
    }

    #[cfg(test)]
    pub fn target(self) -> f64 {
        self.target
    }

    /// Returns the pending target while it has not expired.
    pub fn active_target(self, now: Instant) -> Option<f64> {
        (now.saturating_duration_since(self.started_at) < Self::TIMEOUT).then_some(self.target)
    }

    /// Chooses the timeline position to display and whether to keep holding
    /// this pending seek.
    pub fn resolve(self, live_pos: f64, seeking: bool, now: Instant) -> (f64, Option<Self>) {
        let elapsed = now.saturating_duration_since(self.started_at);
        if elapsed >= Self::TIMEOUT {
            return (live_pos, None);
        }
        if seeking || elapsed < Self::SETTLE_GRACE {
            return (self.target, Some(self));
        }
        if live_pos.is_finite() && (live_pos - self.target).abs() <= Self::SETTLE_TOLERANCE_S {
            return (live_pos, None);
        }
        (self.target, Some(self))
    }
}

/// Keeps one preview seek in flight and only the latest pending drag target.
/// Resetting during a stream change ignores the rest of that gesture.
#[derive(Debug, Default)]
pub struct DragSeekPreview {
    active: bool,
    latest_target: Option<f64>,
    last_preview: Option<f64>,
    in_flight: bool,
    seek_started: bool,
}

impl DragSeekPreview {
    pub fn begin(&mut self) {
        self.reset();
        self.active = true;
    }

    pub fn update(&mut self, target: f64) -> bool {
        if !self.active {
            return false;
        }
        self.latest_target = Some(target);
        true
    }

    pub fn target(&self) -> Option<f64> {
        self.latest_target
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn next_preview(&mut self) -> Option<f64> {
        if !self.active || self.in_flight || self.latest_target == self.last_preview {
            return None;
        }
        let target = self.latest_target?;
        self.last_preview = Some(target);
        self.in_flight = true;
        self.seek_started = false;
        Some(target)
    }

    pub fn on_seeking(&mut self) {
        if self.in_flight {
            self.seek_started = true;
        }
    }

    pub fn preview_ready(&mut self) {
        if self.seek_started {
            self.in_flight = false;
            self.seek_started = false;
        }
    }

    pub fn preview_failed(&mut self) {
        self.in_flight = false;
        self.seek_started = false;
    }

    /// Ends the drag and returns the last target seen during the drag (if any)
    /// so the caller can issue a single exact seek.
    pub fn release(&mut self) -> Option<f64> {
        let final_target = self.latest_target;
        self.reset();
        final_target
    }

    pub fn reset(&mut self) {
        self.active = false;
        self.latest_target = None;
        self.last_preview = None;
        self.in_flight = false;
        self.seek_started = false;
    }
}

/// Clamps a seek target to `[0, duration]`. Missing or non-finite duration
/// only enforces the lower bound.
pub fn clamp_target(target: f64, duration: Option<f64>) -> f64 {
    if !target.is_finite() {
        return 0.0;
    }
    let hi = duration
        .filter(|d| d.is_finite() && *d >= 0.0)
        .unwrap_or(f64::MAX);
    target.clamp(0.0, hi)
}

/// Adds `delta` to the current volume and clamps to `0..=100`.
pub fn step_volume(current: f64, delta: f64) -> f64 {
    let cur = if current.is_finite() { current } else { 0.0 };
    let d = if delta.is_finite() { delta } else { 0.0 };
    (cur + d).clamp(0.0, 100.0)
}

/// Maps vertical wheel delta (`dy`) to a volume step (`+5` up, `-5` down).
pub fn volume_wheel_delta(dy: f64) -> Option<f64> {
    if !dy.is_finite() || dy == 0.0 {
        None
    } else if dy < 0.0 {
        Some(5.0)
    } else {
        Some(-5.0)
    }
}

/// Result of [`AutoHide::poll`] when the hide timer fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Poll {
    Hide,
    Recheck(Duration),
}

/// Auto-hide state machine. One 3 s one-shot timer; activity only updates
/// `last_activity`. The timer is not recreated on every pointer move.
pub struct AutoHide {
    visible: bool,
    last_activity: Instant,
    pinned: bool,
}

impl AutoHide {
    pub const TIMEOUT: Duration = Duration::from_secs(3);

    pub fn new() -> Self {
        Self {
            visible: false,
            last_activity: Instant::now(),
            pinned: false,
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    #[cfg(test)]
    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    /// Records activity. Returns true when the OSD must switch hidden → shown.
    pub fn activity(&mut self, now: Instant) -> bool {
        self.last_activity = now;
        if self.visible {
            false
        } else {
            self.visible = true;
            true
        }
    }

    pub fn set_pinned(&mut self, pinned: bool, now: Instant) {
        self.pinned = pinned;
        self.last_activity = now;
    }

    /// Hides at once (same end state as a timeout `Hide`) unless the OSD is
    /// pinned (hovered, seek drag, popover open). Returns true when the OSD
    /// must switch shown → hidden.
    pub fn hide_now(&mut self) -> bool {
        if !self.visible || self.pinned {
            return false;
        }
        self.visible = false;
        true
    }

    /// Called when the hide timer fires. `Hide` means the OSD should disappear;
    /// `Recheck(remaining)` means reschedule the same one-shot timer.
    pub fn poll(&mut self, now: Instant) -> Poll {
        if !self.visible {
            return Poll::Hide;
        }
        if self.pinned {
            return Poll::Recheck(Self::TIMEOUT);
        }
        let elapsed = now.saturating_duration_since(self.last_activity);
        if elapsed >= Self::TIMEOUT {
            self.visible = false;
            Poll::Hide
        } else {
            Poll::Recheck(Self::TIMEOUT - elapsed)
        }
    }
}

impl Default for AutoHide {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osd_width_boundaries_and_fixed_time_widths() {
        for (width, tier) in [
            (0, OsdWidthTier::Portrait),
            (379, OsdWidthTier::Portrait),
            (380, OsdWidthTier::Narrow),
            (559, OsdWidthTier::Narrow),
            (560, OsdWidthTier::Compact),
            (719, OsdWidthTier::Compact),
            (720, OsdWidthTier::TwoRow),
            (1279, OsdWidthTier::TwoRow),
            (1280, OsdWidthTier::Wide),
            (1920, OsdWidthTier::Wide),
        ] {
            assert_eq!(OsdWidthTier::from_width(width), tier);
        }
        for duration in [f64::NAN, f64::INFINITY, -1.0, 0.0, 3599.99] {
            assert_eq!(time_width_chars(duration), 4);
        }
        assert_eq!(time_width_chars(3600.0), 7);
        assert_eq!(time_width_chars(7200.0), 7);
    }

    #[test]
    fn osd_top_status_omits_duplicate_pause_text() {
        assert_eq!(playing_text(false, ""), "");
        assert_eq!(playing_text(true, ""), "");
        assert_eq!(playing_text(false, "原画"), "原画");
        assert_eq!(playing_text(true, "试看 · 480P"), "试看 · 480P");
        for paused in [false, true] {
            for quality in ["", "原画", "试看 · 480P"] {
                for narrow in [false, true] {
                    let p = top_status_parts(paused, quality, narrow);
                    assert_eq!(p.quality, !quality.is_empty() && !narrow);
                    assert_eq!(p.group, p.quality);
                }
            }
        }
    }

    #[test]
    fn format_time_examples() {
        assert_eq!(format_time(5.0), "0:05");
        assert_eq!(format_time(5.9), "0:05");
        assert_eq!(format_time(62.0), "1:02");
        assert_eq!(format_time(3723.0), "1:02:03");
        assert_eq!(format_time(-1.0), "0:00");
        assert_eq!(format_time(f64::NAN), "0:00");
        assert_eq!(format_time(f64::INFINITY), "0:00");
        assert_eq!(format_time(0.0), "0:00");
        assert_eq!(format_time(3599.9), "59:59");
        assert_eq!(format_time(3600.0), "1:00:00");
    }

    #[test]
    fn clamp_target_stays_in_range() {
        assert_eq!(clamp_target(15.0, Some(10.0)), 10.0);
        assert_eq!(clamp_target(-3.0, Some(10.0)), 0.0);
        assert_eq!(clamp_target(5.0, Some(10.0)), 5.0);
        assert_eq!(clamp_target(-1.0, None), 0.0);
        assert_eq!(clamp_target(99.0, None), 99.0);
        assert_eq!(clamp_target(f64::NAN, Some(10.0)), 0.0);
        assert_eq!(clamp_target(5.0, Some(f64::NAN)), 5.0);
    }

    #[test]
    fn is_away_from_eof_checks_margin_and_invalid_inputs() {
        assert!(is_away_from_eof(0.0, Some(10.0)));
        assert!(is_away_from_eof(9.74, Some(10.0)));
        assert!(!is_away_from_eof(9.75, Some(10.0)));
        assert!(!is_away_from_eof(10.0, Some(10.0)));
        assert!(!is_away_from_eof(0.0, Some(0.2)));
        assert!(!is_away_from_eof(5.0, None));
        assert!(!is_away_from_eof(5.0, Some(0.0)));
        assert!(!is_away_from_eof(5.0, Some(f64::NAN)));
        assert!(!is_away_from_eof(f64::NAN, Some(10.0)));
    }

    #[test]
    fn drag_seek_preview_releases_only_the_latest_target_once() {
        let mut preview = DragSeekPreview::default();
        preview.begin();
        assert_eq!(preview.release(), None);

        preview.begin();
        for target in [10.0, 12.0, 18.0, 25.0, 32.0, 29.5] {
            assert!(preview.update(target));
            assert_eq!(preview.target(), Some(target));
        }
        assert_eq!(preview.release(), Some(29.5));
        assert_eq!(preview.target(), None);
        assert_eq!(preview.release(), None);
    }

    #[test]
    fn drag_preview_waits_for_completion_and_keeps_only_latest_move() {
        let mut preview = DragSeekPreview::default();
        preview.begin();
        preview.update(8.0);
        assert_eq!(preview.next_preview(), Some(8.0));
        for target in [15.0, 5.0, 22.0] {
            preview.update(target);
            assert_eq!(preview.next_preview(), None);
        }
        preview.preview_ready();
        assert_eq!(
            preview.next_preview(),
            None,
            "ignore a restart before seeking"
        );
        preview.on_seeking();
        preview.preview_ready();
        assert_eq!(preview.next_preview(), Some(22.0));
        preview.on_seeking();
        preview.preview_ready();
        assert_eq!(
            preview.next_preview(),
            None,
            "stationary pointer does no work"
        );
        preview.update(22.0);
        assert_eq!(preview.next_preview(), None, "same target is already shown");
        preview.update(11.0);
        assert_eq!(preview.release(), Some(11.0));
        preview.on_seeking();
        preview.preview_ready();
        assert_eq!(
            preview.next_preview(),
            None,
            "release drops queued previews"
        );
    }

    #[test]
    fn failed_and_cancelled_preview_cannot_restart_itself() {
        let mut preview = DragSeekPreview::default();
        preview.begin();
        preview.update(8.0);
        assert_eq!(preview.next_preview(), Some(8.0));
        preview.preview_failed();
        assert_eq!(preview.next_preview(), None, "no retry loop on failure");
        preview.update(12.0);
        assert_eq!(preview.next_preview(), Some(12.0));
        preview.update(19.0);
        preview.reset();
        preview.on_seeking();
        preview.preview_ready();
        assert_eq!(
            preview.next_preview(),
            None,
            "cancel discards the queued target"
        );
        assert!(!preview.update(25.0));
    }

    #[test]
    fn cancelled_drag_preview_cannot_seek_a_replaced_stream() {
        let mut preview = DragSeekPreview::default();
        assert!(!preview.update(10.0));
        preview.begin();
        assert!(preview.update(12.0));
        preview.reset();
        assert!(!preview.update(18.0));
        assert_eq!(preview.target(), None);
        assert_eq!(preview.release(), None);
        preview.begin();
        assert!(preview.update(5.0));
        assert_eq!(preview.release(), Some(5.0));
    }

    #[test]
    fn volume_steps_are_clamped() {
        assert_eq!(step_volume(80.0, 5.0), 85.0);
        assert_eq!(step_volume(98.0, 5.0), 100.0);
        assert_eq!(step_volume(2.0, -5.0), 0.0);
        assert_eq!(step_volume(f64::NAN, 5.0), 5.0);
        assert_eq!(step_volume(50.0, f64::NAN), 50.0);
    }

    #[test]
    fn volume_wheel_delta_maps_direction() {
        assert_eq!(volume_wheel_delta(-1.0), Some(5.0));
        assert_eq!(volume_wheel_delta(-0.2), Some(5.0));
        assert_eq!(volume_wheel_delta(1.0), Some(-5.0));
        assert_eq!(volume_wheel_delta(0.5), Some(-5.0));
        assert_eq!(volume_wheel_delta(0.0), None);
        assert_eq!(volume_wheel_delta(-0.0), None);
        assert_eq!(volume_wheel_delta(f64::NAN), None);
        assert_eq!(volume_wheel_delta(f64::INFINITY), None);
        assert_eq!(volume_wheel_delta(f64::NEG_INFINITY), None);
    }

    #[test]
    fn auto_hide_timeout_hover_and_reclock() {
        let t0 = Instant::now();
        let mut h = AutoHide::new();
        assert!(!h.is_visible());
        assert!(h.activity(t0));
        assert!(h.is_visible());
        assert!(!h.activity(t0));

        match h.poll(t0 + Duration::from_secs(2)) {
            Poll::Recheck(d) => assert_eq!(d, Duration::from_secs(1)),
            other => panic!("expected recheck, got {other:?}"),
        }
        assert_eq!(h.poll(t0 + Duration::from_secs(3)), Poll::Hide);
        assert!(!h.is_visible());

        let t_pin = t0 + Duration::from_secs(4);
        assert!(h.activity(t_pin));
        h.set_pinned(true, t_pin);
        assert!(h.is_pinned());
        assert!(matches!(
            h.poll(t_pin + Duration::from_secs(16)),
            Poll::Recheck(_)
        ));
        assert!(h.is_visible());

        let t_unpin = t_pin + Duration::from_secs(16);
        h.set_pinned(false, t_unpin);
        assert!(!h.is_pinned());
        match h.poll(t_unpin + Duration::from_secs(2)) {
            Poll::Recheck(d) => assert_eq!(d, Duration::from_secs(1)),
            other => panic!("expected recheck after unpin, got {other:?}"),
        }
        assert_eq!(h.poll(t_unpin + Duration::from_secs(3)), Poll::Hide);

        let t_again = t_unpin + Duration::from_secs(10);
        assert!(h.activity(t_again));
        assert!(!h.activity(t_again + Duration::from_secs(2)));
        match h.poll(t_again + Duration::from_secs(2) + Duration::from_secs(1)) {
            Poll::Recheck(d) => assert_eq!(d, Duration::from_secs(2)),
            other => panic!("expected reclocked remaining, got {other:?}"),
        }
        assert_eq!(
            h.poll(t_again + Duration::from_secs(2) + Duration::from_secs(3)),
            Poll::Hide
        );
    }

    #[test]
    fn hide_now_respects_pin_and_reshows_on_activity() {
        let t0 = Instant::now();
        let mut h = AutoHide::new();
        assert!(!h.hide_now());
        assert!(h.activity(t0));
        h.set_pinned(true, t0);
        assert!(!h.hide_now());
        assert!(h.is_visible());
        h.set_pinned(false, t0);
        assert!(h.hide_now());
        assert!(!h.is_visible());
        assert!(!h.hide_now());
        assert_eq!(h.poll(t0), Poll::Hide);
        assert!(h.activity(t0 + Duration::from_secs(1)));
        assert!(h.is_visible());
    }

    #[test]
    fn active_chapter_and_tick_helpers_handle_boundaries() {
        use bili_api::VideoChapter;
        let ch = |from_s, to_s, title: &str| VideoChapter {
            from_s,
            to_s,
            title: title.to_owned(),
            img_url: String::new(),
            kind: 2,
        };
        let list = vec![
            ch(0, 60, "Intro"),
            ch(60, 120, "Main"),
            ch(120, 180, "Outro"),
        ];
        assert_eq!(active_chapter_index(&[], 10.0), None);
        assert_eq!(active_chapter_index(&list, f64::NAN), None);
        assert_eq!(active_chapter_index(&list, -1.0), None);
        assert_eq!(active_chapter_index(&list, 0.0), Some(0));
        assert_eq!(active_chapter_index(&list, 59.9), Some(0));
        assert_eq!(active_chapter_index(&list, 60.0), Some(1));
        assert_eq!(active_chapter_index(&list, 500.0), Some(2));
        let later = vec![ch(15, 60, "Late")];
        assert_eq!(active_chapter_index(&later, 5.0), None);
        assert_eq!(active_chapter_index(&later, 15.0), Some(0));

        assert!(chapter_tick_fractions(&list, 0.0).is_empty());
        assert!(chapter_tick_fractions(&list, f64::NAN).is_empty());
        let ticks = chapter_tick_fractions(&list, 180.0);
        assert_eq!(ticks.len(), 2);
        assert!((ticks[0] - 1.0 / 3.0).abs() < 1e-9);
        assert!((ticks[1] - 2.0 / 3.0).abs() < 1e-9);

        // Near-duplicate ticks within 0.002 are collapsed; 0 and >= duration are skipped.
        let dense = vec![
            ch(0, 10, "a"),
            ch(100, 101, "b"),
            ch(101, 200, "c"), // diff = 1/1000 < 0.002
            ch(1000, 1200, "d"),
        ];
        let dense_ticks = chapter_tick_fractions(&dense, 1000.0);
        assert_eq!(dense_ticks, vec![0.1]);

        let sx = tick_x(0.5, 212.0, 6.0);
        assert!((sx - 106.0).abs() < 1e-4);
        assert!(tick_overlaps_slider(106.0, 106.0, 6.0));
        assert!(tick_overlaps_slider(113.5, 106.0, 6.0));
        assert!(!tick_overlaps_slider(113.6, 106.0, 6.0));
    }

    #[test]
    fn pending_seek_holds_until_settled_or_expired() {
        let t0 = Instant::now();
        let p = PendingSeek::new(30.0, t0);
        assert_eq!(p.target(), 30.0);
        assert_eq!(PendingSeek::new(-5.0, t0).target(), 0.0);
        assert_eq!(PendingSeek::new(f64::NAN, t0).target(), 0.0);

        // Immediate read during SETTLE_GRACE holds target even when not seeking and close.
        assert_eq!(p.resolve(29.0, false, t0), (30.0, Some(p)));
        assert_eq!(
            p.resolve(29.5, false, t0 + Duration::from_millis(199)),
            (30.0, Some(p))
        );

        // After SETTLE_GRACE, seeking=true still holds target.
        let after_grace = t0 + PendingSeek::SETTLE_GRACE;
        assert_eq!(p.resolve(30.0, true, after_grace), (30.0, Some(p)));

        // After SETTLE_GRACE, !seeking and far from target still holds target.
        assert_eq!(p.resolve(5.0, false, after_grace), (30.0, Some(p)));

        // After SETTLE_GRACE, !seeking and within tolerance settles and clears.
        assert_eq!(p.resolve(28.0, false, after_grace), (28.0, None));
        assert_eq!(p.resolve(31.5, false, after_grace), (31.5, None));

        // active_target honors TIMEOUT boundary.
        assert_eq!(
            p.active_target(t0 + PendingSeek::TIMEOUT - Duration::from_millis(1)),
            Some(30.0)
        );
        assert_eq!(p.active_target(t0 + PendingSeek::TIMEOUT), None);

        // Expiry clears regardless of seeking flag or live position.
        assert_eq!(p.resolve(5.0, true, t0 + PendingSeek::TIMEOUT), (5.0, None));
    }

    #[test]
    fn top_bar_visible_truth_table() {
        for (osd_visible, expanded, has_external_header, expected) in [
            (false, false, false, false),
            (false, false, true, false),
            (false, true, false, false),
            (false, true, true, false),
            (true, false, false, true),
            (true, false, true, false),
            (true, true, false, true),
            (true, true, true, true),
        ] {
            assert_eq!(
                top_bar_visible(osd_visible, expanded, has_external_header),
                expected,
                "osd_visible={osd_visible}, expanded={expanded}, has_external_header={has_external_header}"
            );
        }
    }
}
