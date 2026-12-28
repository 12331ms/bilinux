//! Greedy layout in a configurable virtual picture coordinate system.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::{Danmaku, DanmakuRich, DanmakuSegment, Kind};

/// Height multiplier for inline small emotes relative to font size (`fs`).
pub const INLINE_EMOTE_SCALE: f64 = 1.1;
/// Height multiplier for standalone big/room emotes relative to font size (`fs`).
pub const BIG_EMOTE_SCALE: f64 = 1.8;

/// Clamped aspect ratio `(width / height)` for an emote, defaulting to `1.0`
/// when dimensions are unknown.
pub fn emote_aspect(width: Option<u32>, height: Option<u32>, max_aspect: f64) -> f64 {
    match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => {
            (f64::from(w) / f64::from(h)).clamp(0.5, max_aspect)
        }
        _ => 1.0,
    }
}

/// Visual box height (PlayRes px) for a placed comment (`Big` uses `1.8 * fs`).
pub fn placed_box_height(fs: f64, rich: Option<&DanmakuRich>) -> f64 {
    match rich {
        Some(DanmakuRich::Big { .. }) => fs * BIG_EMOTE_SCALE,
        _ => fs,
    }
}

/// Lane height (PlayRes rows) reserved for a comment (`Big` occupies 2 lanes).
pub fn placed_lane_height(fs: f64, rich: Option<&DanmakuRich>, cfg: &LayoutConfig) -> usize {
    match rich {
        Some(DanmakuRich::Big { .. }) => 2 * line_height(fs, cfg),
        _ => line_height(fs, cfg),
    }
}

/// Measures text width in the same coordinate system as [`LayoutConfig::play_w`].
pub trait TextMeasure {
    fn width(&self, text: &str, size_px: f64, bold: bool) -> f64;

    /// Width of a rich comment containing inline or big emotes.
    fn width_rich(&self, rich: &DanmakuRich, size_px: f64, bold: bool) -> f64 {
        match rich {
            DanmakuRich::Big { emote, .. } => {
                size_px * BIG_EMOTE_SCALE * emote_aspect(emote.width, emote.height, 3.0)
            }
            DanmakuRich::Inline(segs) => segs
                .iter()
                .map(|seg| match seg {
                    DanmakuSegment::Text(t) => self.width(t, size_px, bold),
                    DanmakuSegment::Emote { emote, .. } => {
                        size_px * INLINE_EMOTE_SCALE * emote_aspect(emote.width, emote.height, 2.5)
                    }
                })
                .sum(),
        }
    }
}

/// Outline / heavy outline / 45° shadow written into the ASS Style line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderStyle {
    Outline,
    Heavy,
    Shadow,
}

/// Widths keyed by `(font-size bits, bold)` then text, shared across layout passes.
#[derive(Debug, Default)]
pub struct WidthCache {
    inner: Mutex<HashMap<(u64, bool), HashMap<String, f64>>>,
}

impl WidthCache {
    fn get_or_insert(
        &self,
        text: &str,
        size_px: f64,
        bold: bool,
        measure: &dyn TextMeasure,
    ) -> f64 {
        let key = (size_px.to_bits(), bold);
        {
            let g = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(&w) = g.get(&key).and_then(|m| m.get(text)) {
                return w;
            }
        }
        let w = measure.width(text, size_px, bold).max(1.0);
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.entry(key).or_default().insert(text.to_owned(), w);
        w
    }
}

/// [`TextMeasure`] that memoizes [`WidthCache`] hits.
pub struct CachedMeasure<'a> {
    inner: &'a dyn TextMeasure,
    cache: &'a WidthCache,
}

impl<'a> CachedMeasure<'a> {
    pub fn new(inner: &'a dyn TextMeasure, cache: &'a WidthCache) -> Self {
        Self { inner, cache }
    }
}

impl TextMeasure for CachedMeasure<'_> {
    fn width(&self, text: &str, size_px: f64, bold: bool) -> f64 {
        self.cache.get_or_insert(text, size_px, bold, self.inner)
    }
}

/// Appearance and collision knobs. Defaults match Bilibili's web player
/// (see `research/mature-solutions.md` §4) at PlayRes 1920×1080.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutConfig {
    pub play_w: f64,
    pub play_h: f64,
    pub base_fs: f64,
    pub scroll_ms: u32,
    pub fixed_ms: u32,
    pub opacity: f64,
    pub line_factor: f64,
    pub gap_px: f64,
    /// Fraction of [`Self::play_h`] used by scrolling and top comments (1.0 = full).
    /// Values below 1.0 drop every bottom comment.
    pub display_area: f64,
    /// Fraction of [`Self::play_h`] at the bottom kept clear of every
    /// comment (0.0 = none): the subtitle band while a CC / AI subtitle
    /// track is shown. Scroll and top lanes end above it (on top of the
    /// [`Self::display_area`] limit); bottom comments stack up from its top
    /// edge.
    pub bottom_reserve: f64,
    pub bold: bool,
    pub border: BorderStyle,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            play_w: 1920.0,
            play_h: 1080.0,
            base_fs: 36.0,
            scroll_ms: 6000,
            fixed_ms: 4000,
            opacity: 0.75,
            line_factor: 1.15,
            gap_px: 8.0,
            display_area: 1.0,
            bottom_reserve: 0.0,
            bold: false,
            border: BorderStyle::Outline,
        }
    }
}

/// One comment that got a lane. Dropped comments are omitted.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub id: u64,
    pub time_ms: u32,
    pub kind: Kind,
    pub color: u32,
    pub fs: f64,
    pub text: String,
    /// ASS `\move`/`\pos` y: top of the glyph box for scroll/top, bottom for bottom.
    pub y: f64,
    pub width: f64,
    pub duration_ms: u32,
    /// The viewer's own comment ([`Danmaku::own`]): drawn with a frame.
    pub own: bool,
    /// Optional inline/big emote content (live only).
    pub rich: Option<Arc<DanmakuRich>>,
}

#[derive(Debug, Clone, Copy)]
struct Occ {
    t: f64,
    w: f64,
}

/// Assigns lanes for `items` (any order; sorted by `(time_ms, id)` first).
///
/// Scroll collision is the two-condition test used by danmaku2ass
/// `TestFreeRows` and uosc_danmaku `rolling_danmaku_collides`: the previous
/// tail must have entered plus `gap_px`, and a faster new comment must not
/// catch it before it leaves. No lane → drop (no overlap, no delay), except
/// the viewer's own comments, which then overlap in the lane that frees
/// earliest without occupying it (see [`Layouter::place`]).
pub fn layout(items: &[Danmaku], measure: &dyn TextMeasure, cfg: &LayoutConfig) -> Vec<Placed> {
    layout_ex(items, measure, cfg, true)
}

/// Relayout at a new virtual width without moving, removing or introducing
/// comments that are already on screen. Past comments use the new layout
/// for backwards seeks; future comments avoid the preserved live lanes.
pub fn layout_preserving_live(
    items: &[Danmaku],
    measure: &dyn TextMeasure,
    cfg: &LayoutConfig,
    live_at_ms: f64,
    prev_live: &[Placed],
) -> Vec<Placed> {
    if prev_live.is_empty() || !live_at_ms.is_finite() {
        return layout(items, measure, cfg);
    }
    let live_map: HashMap<u64, &Placed> = prev_live
        .iter()
        .filter(|p| {
            f64::from(p.time_ms) <= live_at_ms
                && live_at_ms < f64::from(p.time_ms) + f64::from(p.duration_ms)
        })
        .map(|p| (p.id, p))
        .collect();
    if live_map.is_empty() {
        return layout(items, measure, cfg);
    }
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| (items[i].time_ms, items[i].id));
    let mut past_lanes = Layouter::new(cfg.clone());
    let mut past_placed = Vec::new();
    let mut kept_live = Vec::new();
    let mut future = Vec::new();
    for i in order {
        let d = &items[i];
        if let Some(p) = live_map.get(&d.id) {
            kept_live.push((**p).clone());
        } else if f64::from(d.time_ms) + f64::from(duration_of(d, cfg)) <= live_at_ms {
            if let Some(p) = past_lanes.place(d, measure) {
                past_placed.push(p);
            }
        } else if f64::from(d.time_ms) > live_at_ms {
            future.push(d);
        }
        // Started comments absent from the previous layout stay dropped:
        // assigning them a lane now would pop them into mid-screen.
    }
    kept_live.sort_by_key(|p| (p.time_ms, p.id));
    let mut future_lanes = Layouter::new(cfg.clone());
    for p in &kept_live {
        future_lanes.seed(p);
    }
    past_placed.extend(kept_live);
    past_placed.extend(
        future
            .into_iter()
            .filter_map(|d| future_lanes.place(d, measure)),
    );
    past_placed.sort_by_key(|p| (p.time_ms, p.id));
    past_placed
}

fn duration_of(d: &Danmaku, cfg: &LayoutConfig) -> u32 {
    match d.kind {
        Kind::Scroll => cfg.scroll_ms,
        Kind::Top | Kind::Bottom => cfg.fixed_ms,
    }
}

fn layout_ex(
    items: &[Danmaku],
    measure: &dyn TextMeasure,
    cfg: &LayoutConfig,
    skip_ahead: bool,
) -> Vec<Placed> {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_key(|&i| (items[i].time_ms, items[i].id));

    let mut lanes = Layouter::with_skip_ahead(cfg.clone(), skip_ahead);
    order
        .into_iter()
        .filter_map(|i| lanes.place(&items[i], measure))
        .collect()
}

/// Incremental lane assigner: the lane state of [`layout`] kept across calls,
/// so a live source can place comments as they arrive.
///
/// Feeding [`layout`]'s `(time_ms, id)` order through [`Self::place`] gives
/// the same output as [`layout`].
#[derive(Debug, Clone)]
pub struct Layouter {
    cfg: LayoutConfig,
    skip_ahead: bool,
    scroll_rows: Vec<Option<Occ>>,
    top_rows: Vec<Option<Occ>>,
    bottom_rows: Vec<Option<Occ>>,
    last_time_ms: u32,
}

impl Layouter {
    pub fn new(cfg: LayoutConfig) -> Self {
        Self::with_skip_ahead(cfg, true)
    }

    /// `skip_ahead = false` is the naive lane scan, kept for comparison tests.
    pub(crate) fn with_skip_ahead(cfg: LayoutConfig, skip_ahead: bool) -> Self {
        let h = cfg.play_h.max(1.0).round() as usize;
        let reserve = (cfg.play_h * cfg.bottom_reserve.clamp(0.0, 1.0)).ceil() as usize;
        // Rows above the reserved band; at least one so lanes stay valid.
        let free_h = h.saturating_sub(reserve).max(1);
        let area_h = ((cfg.play_h * cfg.display_area.clamp(0.0, 1.0)).round() as usize).clamp(1, h);
        let area_h = area_h.min(free_h);
        Self {
            scroll_rows: vec![None; area_h],
            top_rows: vec![None; area_h],
            bottom_rows: vec![None; free_h],
            cfg,
            skip_ahead,
            last_time_ms: 0,
        }
    }

    pub fn config(&self) -> &LayoutConfig {
        &self.cfg
    }

    /// Reserve the exact lane of an existing comment before placing newer
    /// comments. Seeding out of order never overwrites a newer occupant.
    pub fn seed(&mut self, placed: &Placed) {
        let height = placed_lane_height(placed.fs, placed.rich.as_deref(), &self.cfg);
        let t = f64::from(placed.time_ms) / 1000.0;
        let edge = placed.y.round().max(0.0) as usize;
        let (rows, top, width) = match placed.kind {
            Kind::Scroll => (&mut self.scroll_rows, edge, placed.width),
            Kind::Top => (&mut self.top_rows, edge, 0.0),
            Kind::Bottom => (&mut self.bottom_rows, edge.saturating_sub(height), 0.0),
        };
        for slot in rows.iter_mut().skip(top).take(height) {
            if slot.is_none_or(|old| old.t <= t) {
                *slot = Some(Occ { t, w: width });
            }
        }
        self.last_time_ms = self.last_time_ms.max(placed.time_ms);
    }

    /// Assigns a lane for `d`, or `None` if it is empty or no lane is free.
    ///
    /// `d.time_ms` must be non-decreasing across calls (equal times are fine);
    /// collisions are only tested against comments placed earlier.
    ///
    /// The viewer's own comments ([`Danmaku::own`]) are never dropped: with
    /// a free lane they take it like any other comment; without one (or
    /// for a bottom comment while [`LayoutConfig::display_area`] < 1) they
    /// overlap in the band whose latest occupant started earliest, **without
    /// occupying it**, so every other comment's placement is the same as if
    /// that own comment were absent.
    pub fn place(&mut self, d: &Danmaku, measure: &dyn TextMeasure) -> Option<Placed> {
        debug_assert!(
            d.time_ms >= self.last_time_ms,
            "Layouter::place: time went backwards ({} < {})",
            d.time_ms,
            self.last_time_ms
        );
        self.last_time_ms = d.time_ms;
        if d.text.is_empty() {
            return None;
        }
        let cfg = &self.cfg;
        let skip_ahead = self.skip_ahead;
        let fs = font_size(d.size, cfg);
        let height = placed_lane_height(fs, d.rich.as_deref(), cfg);
        let width = match d.rich.as_deref() {
            Some(rich) => measure.width_rich(rich, fs, cfg.bold).max(1.0),
            None => measure.width(&d.text, fs, cfg.bold).max(1.0),
        };
        let t = f64::from(d.time_ms) / 1000.0;
        let placed = match d.kind {
            Kind::Scroll => place_scroll(&mut self.scroll_rows, t, width, height, cfg, skip_ahead),
            Kind::Top => place_top(&mut self.top_rows, t, height, cfg, skip_ahead),
            Kind::Bottom if cfg.display_area < 1.0 => None,
            Kind::Bottom => place_bottom(&mut self.bottom_rows, t, height, cfg, skip_ahead),
        };
        let y = match placed {
            Some(y) => y,
            None if d.own => match d.kind {
                Kind::Scroll => overlap_y(&self.scroll_rows, height) as f64,
                Kind::Top => overlap_y(&self.top_rows, height) as f64,
                Kind::Bottom => (overlap_y_from_bottom(&self.bottom_rows, height) + height) as f64,
            },
            None => return None,
        };
        Some(Placed {
            id: d.id,
            time_ms: d.time_ms,
            kind: d.kind,
            color: d.color,
            fs,
            text: d.text.clone(),
            y,
            width,
            duration_ms: duration_of(d, cfg),
            own: d.own,
            rich: d.rich.clone(),
        })
    }
}

pub(crate) fn font_size(size: u8, cfg: &LayoutConfig) -> f64 {
    (f64::from(size) / 25.0 * cfg.base_fs).max(1.0)
}

pub(crate) fn line_height(fs: f64, cfg: &LayoutConfig) -> usize {
    (fs * cfg.line_factor).ceil().max(1.0) as usize
}

fn place_scroll(
    rows: &mut [Option<Occ>],
    t: f64,
    width: f64,
    height: usize,
    cfg: &LayoutConfig,
    skip_ahead: bool,
) -> Option<f64> {
    let y = find_y(rows, height, skip_ahead, |occ| {
        scroll_collides(occ, t, width, cfg)
    })?;
    occupy(rows, y, height, Occ { t, w: width });
    Some(y as f64)
}

fn place_top(
    rows: &mut [Option<Occ>],
    t: f64,
    height: usize,
    cfg: &LayoutConfig,
    skip_ahead: bool,
) -> Option<f64> {
    let dur = f64::from(cfg.fixed_ms) / 1000.0;
    let y = find_y(rows, height, skip_ahead, |occ| fixed_collides(occ, t, dur))?;
    occupy(rows, y, height, Occ { t, w: 0.0 });
    Some(y as f64)
}

fn place_bottom(
    rows: &mut [Option<Occ>],
    t: f64,
    height: usize,
    cfg: &LayoutConfig,
    skip_ahead: bool,
) -> Option<f64> {
    let dur = f64::from(cfg.fixed_ms) / 1000.0;
    let y = find_y_from_bottom(rows, height, skip_ahead, |occ| fixed_collides(occ, t, dur))?;
    occupy(rows, y, height, Occ { t, w: 0.0 });
    Some((y + height) as f64)
}

fn find_y(
    rows: &[Option<Occ>],
    height: usize,
    skip_ahead: bool,
    mut hits: impl FnMut(&Occ) -> bool,
) -> Option<usize> {
    if height == 0 || height > rows.len() {
        return None;
    }
    let last = rows.len() - height;
    if !skip_ahead {
        return (0..=last).find(|&y| band_free(rows, y, height, &mut hits));
    }
    let mut y = 0;
    while y <= last {
        match first_hit(rows, y, height, &mut hits) {
            None => return Some(y),
            Some(r) => y = r + 1,
        }
    }
    None
}

fn find_y_from_bottom(
    rows: &[Option<Occ>],
    height: usize,
    skip_ahead: bool,
    mut hits: impl FnMut(&Occ) -> bool,
) -> Option<usize> {
    if height == 0 || height > rows.len() {
        return None;
    }
    let last = rows.len() - height;
    if !skip_ahead {
        return (0..=last)
            .rev()
            .find(|&y| band_free(rows, y, height, &mut hits));
    }
    let mut y = last;
    loop {
        match first_hit(rows, y, height, &mut hits) {
            None => return Some(y),
            Some(r) => {
                if r < height {
                    return None;
                }
                let next = r - height;
                if next >= y {
                    return None;
                }
                y = next;
            }
        }
    }
}

/// Start time of the latest occupant in rows `y..y + height` (`-inf` when
/// all are empty): the band whose value is smallest frees earliest.
fn band_latest(rows: &[Option<Occ>], y: usize, height: usize) -> f64 {
    rows[y..y + height]
        .iter()
        .flatten()
        .map(|occ| occ.t)
        .fold(f64::NEG_INFINITY, f64::max)
}

/// Top of the band (scanning down) that frees earliest; 0 when `height`
/// does not fit. Only for own comments that found no free lane.
fn overlap_y(rows: &[Option<Occ>], height: usize) -> usize {
    if height == 0 || height > rows.len() {
        return 0;
    }
    let mut best = (f64::INFINITY, 0);
    for y in 0..=rows.len() - height {
        let t = band_latest(rows, y, height);
        if t < best.0 {
            best = (t, y);
        }
    }
    best.1
}

/// [`overlap_y`] scanning up from the bottom (ties go to the lowest band).
fn overlap_y_from_bottom(rows: &[Option<Occ>], height: usize) -> usize {
    if height == 0 || height > rows.len() {
        return 0;
    }
    let mut best = (f64::INFINITY, 0);
    for y in (0..=rows.len() - height).rev() {
        let t = band_latest(rows, y, height);
        if t < best.0 {
            best = (t, y);
        }
    }
    best.1
}

fn first_hit(
    rows: &[Option<Occ>],
    y: usize,
    height: usize,
    hits: &mut impl FnMut(&Occ) -> bool,
) -> Option<usize> {
    rows[y..y + height]
        .iter()
        .enumerate()
        .find_map(|(i, slot)| slot.as_ref().and_then(|occ| hits(occ).then_some(y + i)))
}

fn band_free(
    rows: &[Option<Occ>],
    y: usize,
    height: usize,
    hits: &mut impl FnMut(&Occ) -> bool,
) -> bool {
    rows[y..y + height]
        .iter()
        .all(|slot| slot.as_ref().is_none_or(|occ| !hits(occ)))
}

fn occupy(rows: &mut [Option<Occ>], y: usize, height: usize, occ: Occ) {
    for slot in &mut rows[y..y + height] {
        *slot = Some(occ);
    }
}

/// Entry gap + exit catch-up. Longer comments are faster (`duration` is fixed).
fn scroll_collides(prev: &Occ, now_t: f64, now_w: f64, cfg: &LayoutConfig) -> bool {
    let play_w = cfg.play_w;
    let dur = f64::from(cfg.scroll_ms) / 1000.0;
    if dur <= 0.0 {
        return true;
    }
    let dt = now_t - prev.t;
    if dt < 0.0 {
        return true;
    }
    let v1 = (play_w + prev.w) / dur;
    let v2 = (play_w + now_w) / dur;
    let gap = cfg.gap_px.max(0.0);
    // Space between the previous right edge and the screen right at `now_t`.
    let delta_x = dt * v1 - prev.w;
    if delta_x < gap {
        return true;
    }
    let dv = v2 - v1;
    if dv <= 0.0 {
        return false;
    }
    let tau = (delta_x - gap) / dv;
    tau < (dur - dt)
}

fn fixed_collides(prev: &Occ, now_t: f64, duration: f64) -> bool {
    now_t < prev.t + duration
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Danmaku;

    struct CharWidth;

    impl TextMeasure for CharWidth {
        fn width(&self, text: &str, size_px: f64, _bold: bool) -> f64 {
            text.chars().count() as f64 * size_px
        }
    }

    fn cfg_small() -> LayoutConfig {
        LayoutConfig {
            play_w: 200.0,
            play_h: 50.0,
            base_fs: 25.0,
            scroll_ms: 1000,
            fixed_ms: 1000,
            opacity: 0.75,
            line_factor: 1.0,
            gap_px: 0.0,
            display_area: 1.0,
            bottom_reserve: 0.0,
            bold: false,
            border: BorderStyle::Outline,
        }
    }

    fn item(id: u64, time_ms: u32, kind: Kind, text: &str) -> Danmaku {
        Danmaku {
            id,
            time_ms,
            kind,
            color: 0x00ff_ffff,
            size: 25,
            text: text.to_owned(),
            weight: 0,
            mid_hash: String::new(),
            own: false,
            rich: None,
        }
    }

    fn rows_for(layouter: &Layouter, kind: Kind) -> &[Option<Occ>] {
        match kind {
            Kind::Scroll => &layouter.scroll_rows,
            Kind::Top => &layouter.top_rows,
            Kind::Bottom => &layouter.bottom_rows,
        }
    }

    #[test]
    fn aspect_relayout_keeps_live_comments_exact_and_dropped_comments_absent() {
        let old = cfg_small();
        let next = LayoutConfig {
            play_w: 50.0,
            ..old.clone()
        };
        let mut items = vec![
            item(1, 0, Kind::Scroll, "xxxx"),
            item(2, 0, Kind::Scroll, "xxxx"),
            item(3, 0, Kind::Scroll, "dropped"),
            item(4, 0, Kind::Top, "top"),
            item(5, 0, Kind::Bottom, "bottom"),
            item(6, 500, Kind::Scroll, "also dropped"),
        ];
        let mut previous = layout(&items[..5], &CharWidth, &old);
        assert_eq!(previous.len(), 4);
        // Preserve every field, not just the lane and start time.
        previous[0].duration_ms = 1300;
        previous[0].width = 107.5;
        previous[0].fs = 26.0;
        previous[0].color = 0x123456;
        previous[0].text = "original rendering".to_owned();
        previous[0].own = true;
        let got = layout_preserving_live(&items, &CharWidth, &next, 500.0, &previous);
        assert_eq!(got, previous);
        assert!(!got.iter().any(|p| p.id == 3 || p.id == 6));
        items.reverse();
        previous.reverse();
        assert_eq!(
            layout_preserving_live(&items, &CharWidth, &next, 500.0, &previous),
            got
        );
    }

    #[test]
    fn aspect_relayout_future_comments_avoid_seeded_lanes_at_the_new_width() {
        let old = LayoutConfig {
            play_h: 25.0,
            ..cfg_small()
        };
        let next = LayoutConfig {
            play_w: 50.0,
            ..old.clone()
        };
        let items = vec![
            item(1, 0, Kind::Scroll, "xxxx"),
            item(2, 600, Kind::Scroll, "xxxx"),
            item(3, 800, Kind::Scroll, "xxxx"),
        ];
        let previous = layout(&items[..1], &CharWidth, &old);
        let got = layout_preserving_live(&items, &CharWidth, &next, 500.0, &previous);
        assert_eq!(got.iter().map(|p| p.id).collect::<Vec<_>>(), [1, 3]);
        assert_eq!(got[0], previous[0]);
        assert_eq!(got[1].y, previous[0].y);
        assert_scroll_clear(&got, &next);
        // At the old width the 600 ms comment would fit.
        assert!(
            layout(&items[..2], &CharWidth, &old)
                .iter()
                .any(|p| p.id == 2)
        );
    }

    #[test]
    fn aspect_relayout_seeds_fixed_live_comments_before_future_entries() {
        let cfg = LayoutConfig {
            play_h: 25.0,
            ..cfg_small()
        };
        for kind in [Kind::Top, Kind::Bottom] {
            let items = vec![
                item(1, 0, kind, "fixed"),
                item(2, 501, kind, "blocked"),
                item(3, 1000, kind, "free"),
            ];
            let previous = layout(&items[..1], &CharWidth, &cfg);
            let got = layout_preserving_live(&items, &CharWidth, &cfg, 500.0, &previous);
            assert_eq!(got.iter().map(|p| p.id).collect::<Vec<_>>(), [1, 3]);
            assert_eq!(got[0], previous[0]);
            assert_eq!(got[1].y, got[0].y);
        }
    }

    #[test]
    fn aspect_relayout_past_comments_use_the_new_width_for_backwards_seeks() {
        let old = cfg_small();
        let next = LayoutConfig {
            play_w: 50.0,
            ..old.clone()
        };
        let items = vec![
            item(1, 0, Kind::Scroll, "xxxx"),
            item(2, 500, Kind::Scroll, "xxxx"),
            item(3, 1500, Kind::Scroll, "live"),
        ];
        let previous = layout(&items, &CharWidth, &old);
        let prev_live = vec![previous.iter().find(|p| p.id == 3).unwrap().clone()];
        // The second comment ends exactly at the preservation boundary.
        let got = layout_preserving_live(&items, &CharWidth, &next, 1500.0, &prev_live);
        let past = layout(&items[..2], &CharWidth, &next);
        assert_eq!(&got[..2], past.as_slice());
        assert_ne!(past, layout(&items[..2], &CharWidth, &old));
        assert_eq!(got[2], prev_live[0]);
    }

    #[test]
    fn preserving_without_a_live_snapshot_matches_full_layout() {
        let cfg = cfg_small();
        let items = vec![
            item(2, 600, Kind::Scroll, "xxxx"),
            item(1, 0, Kind::Scroll, "xxxx"),
            item(3, 1000, Kind::Top, "top"),
        ];
        let expected = layout(&items, &CharWidth, &cfg);
        assert_eq!(
            layout_preserving_live(&items, &CharWidth, &cfg, 500.0, &[]),
            expected
        );
        for time in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(
                layout_preserving_live(&items, &CharWidth, &cfg, time, &expected),
                expected
            );
        }
        let expired = vec![expected.iter().find(|p| p.id == 1).unwrap().clone()];
        assert_eq!(
            layout_preserving_live(&items, &CharWidth, &cfg, 1000.0, &expired),
            expected
        );
        let not_started = vec![expected.iter().find(|p| p.id == 3).unwrap().clone()];
        assert_eq!(
            layout_preserving_live(&items, &CharWidth, &cfg, 500.0, &not_started),
            expected
        );
    }

    #[test]
    fn seed_reserves_scroll_top_and_bottom_rows_without_moving_the_comment() {
        let cfg = cfg_small();
        for kind in [Kind::Scroll, Kind::Top, Kind::Bottom] {
            let mut old = Layouter::new(cfg.clone());
            let mut p = old.place(&item(1, 100, kind, "xx"), &CharWidth).unwrap();
            p.y = if kind == Kind::Bottom { 50.0 } else { 25.0 };
            let mut seeded = Layouter::new(cfg.clone());
            seeded.seed(&p);
            let rows = rows_for(&seeded, kind);
            assert!(rows[..25].iter().all(Option::is_none));
            for slot in &rows[25..50] {
                let occ = slot.unwrap();
                assert_eq!(occ.t, 0.1);
                assert_eq!(occ.w, if kind == Kind::Scroll { p.width } else { 0.0 });
            }
            let next = seeded.place(&item(2, 200, kind, "xx"), &CharWidth).unwrap();
            assert_eq!(next.y, if kind == Kind::Bottom { 25.0 } else { 0.0 });
            assert_eq!(seeded.last_time_ms, 200);
        }
    }

    #[test]
    fn seed_keeps_newer_timestamps_and_allows_equal_time_replacement() {
        let cfg = cfg_small();
        for kind in [Kind::Scroll, Kind::Top, Kind::Bottom] {
            let mut old = Layouter::new(cfg.clone());
            let p = old.place(&item(1, 1000, kind, "xxxx"), &CharWidth).unwrap();
            let mut seeded = Layouter::new(cfg.clone());
            seeded.seed(&p);
            seeded.seed(&Placed {
                time_ms: 500,
                width: 200.0,
                ..p.clone()
            });
            assert_eq!(seeded.last_time_ms, 1000);
            for occ in rows_for(&seeded, kind).iter().flatten() {
                assert_eq!(occ.t, 1.0);
                assert_eq!(occ.w, if kind == Kind::Scroll { p.width } else { 0.0 });
            }
            seeded.seed(&Placed {
                width: 75.0,
                ..p.clone()
            });
            for occ in rows_for(&seeded, kind).iter().flatten() {
                assert_eq!(occ.t, 1.0);
                assert_eq!(occ.w, if kind == Kind::Scroll { 75.0 } else { 0.0 });
            }
            seeded.seed(&Placed {
                time_ms: 1500,
                width: 125.0,
                ..p
            });
            assert_eq!(seeded.last_time_ms, 1500);
            assert!(
                rows_for(&seeded, kind)
                    .iter()
                    .flatten()
                    .all(|occ| occ.t == 1.5)
            );
        }
    }

    #[test]
    fn seed_clips_rows_and_converts_the_bottom_edge_safely() {
        let cfg = cfg_small();
        let p = layout(&[item(1, 100, Kind::Top, "x")], &CharWidth, &cfg).remove(0);
        for (kind, y, top, end) in [
            (Kind::Scroll, -10.0, 0, 25),
            (Kind::Top, 40.0, 40, 50),
            (Kind::Bottom, 10.0, 0, 25),
            (Kind::Bottom, 60.0, 35, 50),
        ] {
            let mut seeded = Layouter::new(cfg.clone());
            seeded.seed(&Placed {
                kind,
                y,
                ..p.clone()
            });
            let rows = rows_for(&seeded, kind);
            for (i, slot) in rows.iter().enumerate() {
                assert_eq!(slot.is_some(), (top..end).contains(&i));
            }
        }
        let mut seeded = Layouter::new(cfg);
        seeded.seed(&Placed { y: f64::MAX, ..p });
        assert!(seeded.top_rows.iter().all(Option::is_none));
        assert_eq!(seeded.last_time_ms, 100);
    }

    #[test]
    fn same_input_twice_is_identical() {
        let items = vec![
            item(2, 100, Kind::Scroll, "ab"),
            item(1, 0, Kind::Scroll, "a"),
            item(3, 50, Kind::Top, "top"),
        ];
        let cfg = LayoutConfig::default();
        let a = layout(&items, &CharWidth, &cfg);
        let b = layout(&items, &CharWidth, &cfg);
        assert_eq!(a, b);
    }

    #[test]
    fn input_order_does_not_matter() {
        let mut items = vec![
            item(1, 300, Kind::Scroll, "c"),
            item(2, 0, Kind::Scroll, "a"),
            item(3, 150, Kind::Scroll, "b"),
        ];
        let cfg = LayoutConfig::default();
        let first = layout(&items, &CharWidth, &cfg);
        items.reverse();
        let second = layout(&items, &CharWidth, &cfg);
        assert_eq!(first, second);
    }

    #[test]
    fn crowded_scroll_is_dropped() {
        let cfg = cfg_small();
        // line height 25 → two lanes in 50px.
        let items: Vec<_> = (0..6).map(|i| item(i, 0, Kind::Scroll, "xxxx")).collect();
        let placed = layout(&items, &CharWidth, &cfg);
        assert_eq!(placed.len(), 2, "only two lanes fit, got {}", placed.len());
        let ids: Vec<u64> = placed.iter().map(|p| p.id).collect();
        assert_eq!(ids, [0, 1]);
    }

    #[test]
    fn crowded_top_and_bottom_are_dropped() {
        let cfg = cfg_small();
        let tops: Vec<_> = (0..6).map(|i| item(i, 0, Kind::Top, "t")).collect();
        let bottoms: Vec<_> = (10..16).map(|i| item(i, 0, Kind::Bottom, "b")).collect();
        assert_eq!(layout(&tops, &CharWidth, &cfg).len(), 2);
        assert_eq!(layout(&bottoms, &CharWidth, &cfg).len(), 2);
    }

    #[test]
    fn scroll_lanes_do_not_overlap() {
        let cfg = LayoutConfig {
            play_w: 400.0,
            play_h: 100.0,
            base_fs: 25.0,
            scroll_ms: 2000,
            gap_px: 4.0,
            line_factor: 1.0,
            ..LayoutConfig::default()
        };
        let items: Vec<_> = (0..20)
            .map(|i| {
                item(
                    i,
                    i as u32 * 80,
                    Kind::Scroll,
                    if i % 2 == 0 { "ab" } else { "abcdef" },
                )
            })
            .collect();
        let placed = layout(&items, &CharWidth, &cfg);
        assert!(placed.len() >= 8, "too many drops: {}", placed.len());
        assert_scroll_clear(&placed, &cfg);
    }

    #[test]
    fn fixed_lanes_do_not_overlap_in_time() {
        let cfg = LayoutConfig {
            play_h: 100.0,
            base_fs: 25.0,
            fixed_ms: 400,
            line_factor: 1.0,
            ..LayoutConfig::default()
        };
        let items: Vec<_> = (0..12)
            .map(|i| {
                item(
                    i,
                    i as u32 * 50,
                    if i % 2 == 0 { Kind::Top } else { Kind::Bottom },
                    "hi",
                )
            })
            .collect();
        let placed = layout(&items, &CharWidth, &cfg);
        for kind in [Kind::Top, Kind::Bottom] {
            let mut on_lane: Vec<&Placed> = placed.iter().filter(|p| p.kind == kind).collect();
            on_lane.sort_by(|a, b| {
                a.y.partial_cmp(&b.y)
                    .unwrap()
                    .then(a.time_ms.cmp(&b.time_ms))
            });
            for w in on_lane.windows(2) {
                if (w[0].y - w[1].y).abs() < 0.5 {
                    assert!(
                        w[0].time_ms + w[0].duration_ms <= w[1].time_ms,
                        "fixed overlap y={} {} then {}",
                        w[0].y,
                        w[0].time_ms,
                        w[1].time_ms
                    );
                }
            }
        }
    }

    fn assert_scroll_clear(placed: &[Placed], cfg: &LayoutConfig) {
        let dur = f64::from(cfg.scroll_ms) / 1000.0;
        let mut times = Vec::new();
        for p in placed {
            times.push(f64::from(p.time_ms) / 1000.0);
            times.push(f64::from(p.time_ms) / 1000.0 + dur / 2.0);
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        times.dedup_by(|a, b| (*a - *b).abs() < 1e-9);
        for t in times {
            let mut xs: Vec<(f64, f64, f64)> = Vec::new(); // y, left, right
            for p in placed {
                if p.kind != Kind::Scroll {
                    continue;
                }
                let t0 = f64::from(p.time_ms) / 1000.0;
                if t < t0 || t >= t0 + dur {
                    continue;
                }
                let x = cfg.play_w - (cfg.play_w + p.width) * (t - t0) / dur;
                xs.push((p.y, x, x + p.width));
            }
            xs.sort_by(|a, b| {
                a.0.partial_cmp(&b.0)
                    .unwrap()
                    .then(a.1.partial_cmp(&b.1).unwrap())
            });
            for w in xs.windows(2) {
                if (w[0].0 - w[1].0).abs() < 0.5 {
                    assert!(
                        w[0].2 <= w[1].1 + 1e-6,
                        "scroll overlap at t={t} y={} [{},{}] vs [{},{}]",
                        w[0].0,
                        w[0].1,
                        w[0].2,
                        w[1].1,
                        w[1].2
                    );
                }
            }
        }
    }

    #[test]
    fn layout_has_no_window_size_argument() {
        // Coordinate system is PlayRes, not the GTK window.
        let cfg = LayoutConfig::default();
        assert_eq!(cfg.play_w, 1920.0);
        assert_eq!(cfg.play_h, 1080.0);
        let placed = layout(&[item(1, 0, Kind::Scroll, "x")], &CharWidth, &cfg);
        assert_eq!(placed.len(), 1);
    }

    #[test]
    fn font_size_maps_18_25_36() {
        let cfg = LayoutConfig::default();
        assert!((font_size(18, &cfg) - 36.0 * 0.72).abs() < 1e-9);
        assert!((font_size(25, &cfg) - 36.0).abs() < 1e-9);
        assert!((font_size(36, &cfg) - 36.0 * 1.44).abs() < 1e-9);
    }

    #[test]
    fn skip_ahead_matches_naive_on_crowded_input() {
        let cfg = LayoutConfig {
            play_w: 400.0,
            play_h: 216.0,
            base_fs: 25.0,
            scroll_ms: 2000,
            fixed_ms: 400,
            line_factor: 1.0,
            gap_px: 2.0,
            ..LayoutConfig::default()
        };
        let items: Vec<_> = (0..120)
            .map(|i| {
                let kind = match i % 5 {
                    0..=2 => Kind::Scroll,
                    3 => Kind::Top,
                    _ => Kind::Bottom,
                };
                item(
                    i,
                    i as u32 * 40,
                    kind,
                    if i % 2 == 0 { "xxxx" } else { "xxxxxxxxxxxx" },
                )
            })
            .collect();
        let skip = layout_ex(&items, &CharWidth, &cfg, true);
        let naive = layout_ex(&items, &CharWidth, &cfg, false);
        assert_eq!(skip, naive);
        assert!(skip.len() > 8, "too many drops: {}", skip.len());
    }

    #[test]
    fn display_area_half_keeps_scroll_and_top_in_upper_half() {
        let cfg = LayoutConfig {
            display_area: 0.5,
            line_factor: 1.0,
            ..LayoutConfig::default()
        };
        let items = vec![
            item(1, 0, Kind::Scroll, "scroll"),
            item(2, 0, Kind::Top, "top"),
            item(3, 0, Kind::Bottom, "bottom"),
        ];
        let placed = layout(&items, &CharWidth, &cfg);
        assert!(
            placed.iter().all(|p| p.kind != Kind::Bottom),
            "bottom comments must be dropped: {placed:?}"
        );
        assert!(placed.iter().any(|p| p.kind == Kind::Scroll));
        assert!(placed.iter().any(|p| p.kind == Kind::Top));
        let mid = (cfg.play_h * 0.5).round();
        for p in &placed {
            assert!(
                p.y <= mid,
                "kind={:?} y={} exceeds half-screen {mid}",
                p.kind,
                p.y
            );
        }
    }

    fn sorted(items: &[Danmaku]) -> Vec<Danmaku> {
        let mut v = items.to_vec();
        v.sort_by_key(|d| (d.time_ms, d.id));
        v
    }

    fn crowded_mix(n: u64) -> Vec<Danmaku> {
        (0..n)
            .map(|i| {
                let kind = match i % 5 {
                    0..=2 => Kind::Scroll,
                    3 => Kind::Top,
                    _ => Kind::Bottom,
                };
                item(
                    i,
                    i as u32 * 40,
                    kind,
                    if i % 2 == 0 { "xxxx" } else { "xxxxxxxxxxxx" },
                )
            })
            .collect()
    }

    #[test]
    fn layouter_place_matches_layout() {
        let crowded_cfg = LayoutConfig {
            play_w: 400.0,
            play_h: 216.0,
            base_fs: 25.0,
            scroll_ms: 2000,
            fixed_ms: 400,
            line_factor: 1.0,
            gap_px: 2.0,
            ..LayoutConfig::default()
        };
        let mut cases: Vec<(LayoutConfig, Vec<Danmaku>)> = vec![
            (
                cfg_small(),
                (0..6).map(|i| item(i, 0, Kind::Scroll, "xxxx")).collect(),
            ),
            (
                cfg_small(),
                (0..12)
                    .map(|i| {
                        let kind = if i < 6 { Kind::Top } else { Kind::Bottom };
                        item(i, 0, kind, "t")
                    })
                    .collect(),
            ),
            (crowded_cfg.clone(), crowded_mix(120)),
            (
                LayoutConfig {
                    display_area: 0.5,
                    ..crowded_cfg
                },
                crowded_mix(120),
            ),
        ];
        // Unsorted input with an empty text and equal times.
        let mut shuffled = crowded_mix(40);
        shuffled.reverse();
        shuffled.push(item(999, 400, Kind::Scroll, ""));
        cases.push((LayoutConfig::default(), shuffled));

        for (cfg, items) in cases {
            let expected = layout(&items, &CharWidth, &cfg);
            let mut lanes = Layouter::new(cfg.clone());
            assert_eq!(lanes.config(), &cfg);
            let got: Vec<Placed> = sorted(&items)
                .iter()
                .filter_map(|d| lanes.place(d, &CharWidth))
                .collect();
            assert_eq!(got, expected);
            assert!(!got.is_empty());
        }
    }

    #[test]
    fn layouter_chunked_input_matches_one_shot() {
        let cfg = LayoutConfig {
            play_w: 400.0,
            play_h: 216.0,
            base_fs: 25.0,
            scroll_ms: 2000,
            fixed_ms: 400,
            line_factor: 1.0,
            gap_px: 2.0,
            ..LayoutConfig::default()
        };
        let items = sorted(&crowded_mix(200));
        let expected = layout(&items, &CharWidth, &cfg);
        for chunk in [1, 7, 33, 200] {
            let mut lanes = Layouter::new(cfg.clone());
            let mut got = Vec::new();
            for batch in items.chunks(chunk) {
                got.extend(batch.iter().filter_map(|d| lanes.place(d, &CharWidth)));
            }
            assert_eq!(got, expected, "chunk size {chunk}");
        }
    }

    #[test]
    fn layouter_drops_bottom_when_display_area_is_partial() {
        let mut lanes = Layouter::new(LayoutConfig {
            display_area: 0.75,
            ..LayoutConfig::default()
        });
        assert!(
            lanes
                .place(&item(1, 0, Kind::Bottom, "bottom"), &CharWidth)
                .is_none()
        );
        assert!(
            lanes
                .place(&item(2, 0, Kind::Scroll, "scroll"), &CharWidth)
                .is_some()
        );
        assert!(
            lanes
                .place(&item(3, 10, Kind::Top, "top"), &CharWidth)
                .is_some()
        );
        assert!(
            lanes
                .place(&item(4, 10, Kind::Bottom, "bottom"), &CharWidth)
                .is_none()
        );
    }

    #[test]
    fn zero_bottom_reserve_keeps_the_layout() {
        let cfg = LayoutConfig {
            play_w: 400.0,
            play_h: 216.0,
            base_fs: 25.0,
            scroll_ms: 2000,
            fixed_ms: 400,
            line_factor: 1.0,
            gap_px: 2.0,
            ..LayoutConfig::default()
        };
        let items = crowded_mix(200);
        let base = layout(&items, &CharWidth, &cfg);
        // Explicit 0.0 and a band too thin to cover a row change nothing.
        for reserve in [0.0, -0.5] {
            let got = layout(
                &items,
                &CharWidth,
                &LayoutConfig {
                    bottom_reserve: reserve,
                    ..cfg.clone()
                },
            );
            assert_eq!(got, base, "reserve {reserve}");
        }
    }

    #[test]
    fn bottom_reserve_keeps_every_comment_above_the_band() {
        let base = LayoutConfig {
            play_w: 400.0,
            play_h: 216.0,
            base_fs: 25.0,
            scroll_ms: 2000,
            fixed_ms: 400,
            line_factor: 1.0,
            gap_px: 2.0,
            ..LayoutConfig::default()
        };
        let items = crowded_mix(200);
        for area in [1.0, 0.75] {
            let cfg = LayoutConfig {
                bottom_reserve: 0.25,
                display_area: area,
                ..base.clone()
            };
            let band_top = cfg.play_h * (1.0 - cfg.bottom_reserve);
            let placed = layout(&items, &CharWidth, &cfg);
            assert!(placed.iter().any(|p| p.kind == Kind::Scroll));
            for p in &placed {
                let h = p.fs * cfg.line_factor;
                // Scroll / top: `y` is the box top; bottom: its bottom edge.
                let bottom = match p.kind {
                    Kind::Scroll | Kind::Top => p.y + h,
                    Kind::Bottom => p.y,
                };
                assert!(
                    bottom <= band_top + 1e-9,
                    "area {area} kind={:?} bottom {bottom} enters band at {band_top}",
                    p.kind
                );
            }
            assert_scroll_clear(&placed, &cfg);
        }
        // Full area: bottom comments still show, stacked from the band top.
        let cfg = LayoutConfig {
            bottom_reserve: 0.25,
            ..base.clone()
        };
        let band_top = (cfg.play_h * 0.75).floor();
        let placed = layout(&[item(1, 0, Kind::Bottom, "b")], &CharWidth, &cfg);
        assert_eq!(placed.len(), 1);
        assert_eq!(placed[0].y, band_top);
        // A band covering the whole (tiny) picture leaves one row: nothing
        // fits, nothing panics.
        for (play_h, reserve) in [(216.0, 1.0), (3.0, 0.9), (0.0, 0.5)] {
            let cfg = LayoutConfig {
                play_h,
                bottom_reserve: reserve,
                ..base.clone()
            };
            assert!(layout(&items, &CharWidth, &cfg).is_empty(), "{play_h}");
        }
    }

    #[test]
    fn width_cache_bold_stores_regular_and_bold_separately() {
        struct ByWeight;
        impl TextMeasure for ByWeight {
            fn width(&self, text: &str, size_px: f64, bold: bool) -> f64 {
                let n = text.chars().count() as f64 * size_px;
                if bold { n * 2.0 } else { n }
            }
        }
        let cache = WidthCache::default();
        let measure = CachedMeasure::new(&ByWeight, &cache);
        assert_eq!(measure.width("ab", 10.0, false), 20.0);
        assert_eq!(measure.width("ab", 10.0, true), 40.0);
        assert_eq!(measure.width("ab", 10.0, false), 20.0);
        assert_eq!(measure.width("ab", 10.0, true), 40.0);
        let g = cache
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(
            g.get(&(10.0f64.to_bits(), false)).unwrap().get("ab"),
            Some(&20.0)
        );
        assert_eq!(
            g.get(&(10.0f64.to_bits(), true)).unwrap().get("ab"),
            Some(&40.0)
        );
    }

    fn crowded_cfg() -> LayoutConfig {
        LayoutConfig {
            play_w: 400.0,
            play_h: 216.0,
            base_fs: 25.0,
            scroll_ms: 2000,
            fixed_ms: 400,
            line_factor: 1.0,
            gap_px: 2.0,
            ..LayoutConfig::default()
        }
    }

    #[test]
    fn own_is_placed_when_lanes_are_full() {
        let cfg = cfg_small();
        // Two scroll lanes, two top lanes, two bottom lanes, all taken at t=0.
        let mut items: Vec<_> = (0..6)
            .map(|i| {
                let kind = [Kind::Scroll, Kind::Top, Kind::Bottom][i as usize / 2];
                item(i, 0, kind, "xxxx")
            })
            .collect();
        for (id, kind) in [(10, Kind::Scroll), (11, Kind::Top), (12, Kind::Bottom)] {
            items.push(Danmaku {
                own: true,
                ..item(id, 0, kind, "mine")
            });
        }
        // A non-own comment after them still finds every lane taken.
        items.push(item(20, 0, Kind::Scroll, "late"));
        let placed = layout(&items, &CharWidth, &cfg);
        let ids: Vec<(u64, bool)> = placed.iter().map(|p| (p.id, p.own)).collect();
        assert_eq!(
            ids,
            [
                (0, false),
                (1, false),
                (2, false),
                (3, false),
                (4, false),
                (5, false),
                (10, true),
                (11, true),
                (12, true),
            ]
        );
        let own_y: Vec<f64> = placed.iter().filter(|p| p.own).map(|p| p.y).collect();
        // Ties go to the first band scanned: top lane, top lane, bottom lane.
        assert_eq!(own_y, [0.0, 0.0, 50.0]);
    }

    #[test]
    fn own_overlaps_the_lane_that_frees_first() {
        let cfg = cfg_small();
        let items = vec![
            item(1, 0, Kind::Scroll, "xxxx"),
            item(2, 100, Kind::Scroll, "xxxx"),
            Danmaku {
                own: true,
                ..item(3, 150, Kind::Scroll, "mine")
            },
        ];
        let placed = layout(&items, &CharWidth, &cfg);
        assert_eq!(placed.len(), 3);
        assert_eq!(placed[0].y, 0.0);
        assert_eq!(placed[1].y, 25.0);
        // Lane 0's occupant started earlier, so it leaves first.
        assert_eq!(placed[2].y, 0.0);
        assert!(placed[2].own);
    }

    #[test]
    fn own_bottom_survives_partial_display_area() {
        let cfg = LayoutConfig {
            display_area: 0.5,
            ..cfg_small()
        };
        let items = vec![
            item(1, 0, Kind::Bottom, "x"),
            Danmaku {
                own: true,
                ..item(2, 0, Kind::Bottom, "mine")
            },
        ];
        let placed = layout(&items, &CharWidth, &cfg);
        assert_eq!(placed.len(), 1);
        assert_eq!((placed[0].id, placed[0].y), (2, 50.0));
    }

    /// The other comments' placements do not depend on whether a comment is
    /// own: an own comment with a free lane takes it exactly as before; one
    /// without a lane is added on top without occupying anything.
    #[test]
    fn own_flags_leave_other_placements_unchanged() {
        let cfg = crowded_cfg();
        let plain = crowded_mix(400);
        let flagged: Vec<Danmaku> = plain
            .iter()
            .map(|d| Danmaku {
                own: d.id % 7 == 3,
                ..d.clone()
            })
            .collect();
        let before = layout(&plain, &CharWidth, &cfg);
        let after = layout(&flagged, &CharWidth, &cfg);
        let key = |p: &Placed| (p.id, p.kind, p.y.to_bits(), p.width.to_bits());
        let before_keys: Vec<_> = before.iter().map(key).collect();
        let others = |v: &[Placed]| -> Vec<_> {
            v.iter()
                .filter(|p| p.id % 7 != 3)
                .map(key)
                .collect::<Vec<_>>()
        };
        assert_eq!(others(&after), others(&before));
        // Own comments that had a lane keep it; the rest are added.
        let own_ids: Vec<u64> = flagged.iter().filter(|d| d.own).map(|d| d.id).collect();
        let placed_own: Vec<u64> = after.iter().filter(|p| p.own).map(|p| p.id).collect();
        assert_eq!(placed_own, own_ids, "every own comment is placed");
        for p in after.iter().filter(|p| p.own) {
            if let Some(b) = before_keys.iter().find(|k| k.0 == p.id) {
                assert_eq!(*b, key(p), "own with a free lane keeps it");
            }
        }
        let dropped_own = own_ids.len() - before.iter().filter(|p| p.id % 7 == 3).count();
        assert!(
            dropped_own > 0,
            "test must exercise the full-lanes fallback"
        );
        assert_eq!(after.len(), before.len() + dropped_own);
        // Non-own comments carry `own: false`.
        assert!(before.iter().all(|p| !p.own));
    }

    #[test]
    fn rich_inline_width_and_big_two_lane_place_and_seed() {
        use crate::DanmakuEmote;

        let cfg = LayoutConfig {
            play_w: 1920.0,
            play_h: 100.0,
            base_fs: 20.0,
            line_factor: 1.25, // line_height = 25 px (4 lanes)
            ..LayoutConfig::default()
        };
        let inline = Danmaku {
            rich: Some(Arc::new(DanmakuRich::Inline(vec![
                DanmakuSegment::Text("ab".into()),
                DanmakuSegment::Emote {
                    text: "[e]".into(),
                    emote: DanmakuEmote {
                        url: "https://i0.hdslb.com/e.png".into(),
                        width: Some(80),
                        height: Some(40),
                    },
                },
            ]))),
            ..item(1, 0, Kind::Scroll, "ab[e]")
        };
        let mut l = Layouter::new(cfg.clone());
        let p_inline = l.place(&inline, &CharWidth).expect("inline placed");
        let want_w = CharWidth.width("ab", 20.0, false) + 20.0 * INLINE_EMOTE_SCALE * 2.0;
        assert!((p_inline.width - want_w).abs() < 1e-6);
        assert_eq!(
            placed_lane_height(p_inline.fs, p_inline.rich.as_deref(), &cfg),
            25
        );
        assert_eq!(
            placed_box_height(p_inline.fs, p_inline.rich.as_deref()),
            20.0
        );

        let big = Danmaku {
            rich: Some(Arc::new(DanmakuRich::Big {
                emote: DanmakuEmote {
                    url: "https://i0.hdslb.com/big.png".into(),
                    width: Some(320),
                    height: Some(160),
                },
                fallback: "[big]".into(),
            })),
            ..item(2, 0, Kind::Scroll, "[big]")
        };
        let mut l2 = Layouter::new(cfg.clone());
        let p_big = l2.place(&big, &CharWidth).expect("big placed");
        assert_eq!(p_big.y, 0.0);
        assert_eq!(
            placed_lane_height(p_big.fs, p_big.rich.as_deref(), &cfg),
            50
        );
        assert_eq!(placed_box_height(p_big.fs, p_big.rich.as_deref()), 36.0);
        assert!((p_big.width - 20.0 * BIG_EMOTE_SCALE * 2.0).abs() < 1e-6);

        // Next comment skips BOTH occupied lanes (0..25 and 25..50) and lands at y=50.
        let after_big = l2
            .place(&item(3, 100, Kind::Scroll, "hi"), &CharWidth)
            .unwrap();
        assert_eq!(after_big.y, 50.0);

        // Seed reserves both lanes identically.
        let mut seeded = Layouter::new(cfg);
        seeded.seed(&p_big);
        let after_seed = seeded
            .place(&item(4, 100, Kind::Scroll, "hi"), &CharWidth)
            .unwrap();
        assert_eq!(after_seed.y, 50.0);
    }
}
