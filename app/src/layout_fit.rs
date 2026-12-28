//! Fit the video cell to a display aspect ratio by moving paned handles.
//! Pure logic, no GTK types.
//!
//! [`first_fit_size`] respects the saved box and both axis limits. While locked,
//! [`follow_other_axis`] makes the other axis follow a dragged handle and
//! [`locked_limits`] turns the allowed band into min sizes so GtkPaned
//! stops the drag itself. Landscape handle positions stay inside
//! [`RATIO_MIN`]–[`RATIO_MAX`]. Portrait lock uses [`portrait_fit`] /
//! [`portrait_translate`] in absolute x, then [`portrait_positions`]
//! converts back. Callers must not write the result back to `layout.json`.

use crate::layout_config::{Node, NodePath, Orientation, PanelId, RATIO_MAX, RATIO_MIN};

/// Live paned on the video path, for converting a cell delta into a handle.
#[derive(Clone)]
pub struct Handle {
    pub path: NodePath,
    pub orientation: Orientation,
    pub video_in_start: bool,
    pub position: f64,
    pub max: f64,
    /// This paned's near edge in the layout root, along the split axis
    /// (x for horizontal, y for vertical). Portrait math uses absolute x;
    /// local `position` is `abs − origin − handle` when video is in end.
    pub origin: f64,
    /// GtkPaned handle thickness along the split axis. The end child
    /// starts at `origin + position + handle`.
    pub handle: f64,
}

/// Absolute range the left/right portrait edges can cover.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub start: f64,
    pub end: f64,
}

/// Video cell on the portrait cross-axis: left edge and width in absolute x.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PortraitFit {
    pub left_x: f64,
    pub width: f64,
    /// Picture is wider than `span` minus both sibling mins: width is
    /// capped and the cell letterboxes instead of using panscan.
    pub capped: bool,
}

/// Pixel quantum matching [`crate::widgets::video_offload::align`]: 2 at
/// scale 1.5, 1 at integer scale. Offload leftover bars appear when the
/// logical cell is not a multiple of this.
pub fn snap_quantum(scale: f64) -> f64 {
    if !(scale.is_finite() && scale > 0.0) {
        return 1.0;
    }
    let k = (scale * 120.0).round() as u64;
    if k == 0 {
        return 1.0;
    }
    (120 / gcd(k, 120)) as f64
}

/// Nearest multiple of `q`.
pub fn snap_to_q(value: f64, q: f64) -> f64 {
    let q = if q.is_finite() && q >= 1.0 { q } else { 1.0 };
    if !value.is_finite() {
        return value;
    }
    (value / q).round() * q
}

/// Grid-aligned cell inside a widget rectangle: near edges rounded up and
/// far edges rounded down to `q` in surface coordinates. Fit *input* only
/// (e.g. portrait `fit_width` from 996 instead of 997, landscape
/// keep-width refits); nothing insets the widget to it. Edges a
/// handle bounds are put on the grid by writing that handle
/// ([`grid_positions_for_size`], [`grid_position`]); edges the window
/// bounds stay where they are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GridCell {
    pub origin: (f64, f64),
    pub size: (f64, f64),
}

pub fn grid_inner_cell(origin: (f64, f64), size: (f64, f64), q: f64) -> GridCell {
    let q = q_or_one(q);
    if ![origin.0, origin.1, size.0, size.1]
        .iter()
        .all(|v| v.is_finite())
    {
        return GridCell { origin, size };
    }
    let up = |v: f64| (v / q).ceil() * q;
    let down = |v: f64| (v / q).floor() * q;
    let (x0, y0) = (up(origin.0), up(origin.1));
    let x1 = down(origin.0 + size.0).max(x0);
    let y1 = down(origin.1 + size.1).max(y0);
    GridCell {
        origin: (x0, y0),
        size: (x1 - x0, y1 - y0),
    }
}

/// Distance of a surface coordinate past the grid point below it, `0..q`.
/// 0 when the edge is on the grid. Diagnostics only.
pub fn off_grid(surface: f64, q: f64) -> f64 {
    let q = q_or_one(q);
    if !surface.is_finite() {
        return 0.0;
    }
    surface - (surface / q).floor() * q
}

/// Surface offset of the video edge `handle` moves: that edge sits at
/// `edge_offset + position` (the far edge when video is in start, the
/// near edge just past the handle otherwise). `root_surface` is the
/// layout root's surface coordinate on this handle's axis.
pub fn edge_offset(handle: &Handle, root_surface: f64) -> f64 {
    root_surface
        + handle.origin
        + if handle.video_in_start {
            0.0
        } else {
            handle.handle
        }
}

/// Paned position nearest `pos` whose video edge (`offset + position`)
/// lies on `q`, kept inside `[lo, hi]` by the inward grid points of that
/// band, so a clamp cannot push it back off the grid. An integer `pos`
/// inside the band moves by at most `q − 1` px (drag-release snap).
pub fn grid_position(offset: f64, pos: f64, lo: f64, hi: f64, q: f64) -> Option<i32> {
    if !offset.is_finite() || !pos.is_finite() {
        return None;
    }
    let v = snap_in_band(offset, pos, lo, hi, q);
    v.is_finite().then(|| v.round().max(0.0) as i32)
}

/// Handles that bound the video cell: on each axis, the deepest handle
/// with video in start (far edge) and the deepest with video in end
/// (near edge). `handles` must already be limited to the video path.
pub fn edge_handles(handles: &[Handle]) -> Vec<&Handle> {
    let mut out = Vec::new();
    for orientation in [Orientation::Horizontal, Orientation::Vertical] {
        for in_start in [true, false] {
            if let Some(h) = handles
                .iter()
                .filter(|h| h.orientation == orientation && h.video_in_start == in_start)
                .max_by_key(|h| h.path.len())
            {
                out.push(h);
            }
        }
    }
    out
}

/// Snap both edges of a span onto `q` in surface coordinates.
pub fn snap_span(surface_origin: f64, start: f64, len: f64, q: f64) -> (f64, f64) {
    let q = q_or_one(q);
    let a = snap_to_q(surface_origin + start, q);
    let mut b = snap_to_q(surface_origin + start + len, q);
    if b <= a {
        b = a + q;
    }
    (a - surface_origin, b - a)
}

/// Snap `value` onto `q` in surface coordinates, staying inside `[min_v, max_v]`.
/// The band is tightened to inwards grid points so a sibling-min clamp
/// cannot leave an odd origin (700.5-class offload fail).
fn snap_in_band(surface: f64, value: f64, min_v: f64, max_v: f64, q: f64) -> f64 {
    let q = q_or_one(q);
    let snapped = snap_to_q(surface + value, q) - surface;
    if !min_v.is_finite() || !max_v.is_finite() || max_v < min_v {
        return snapped;
    }
    let grid_min = ((surface + min_v) / q).ceil() * q - surface;
    let grid_max = ((surface + max_v) / q).floor() * q - surface;
    if grid_min > grid_max {
        return value.clamp(min_v, max_v);
    }
    snapped.clamp(grid_min, grid_max)
}

fn q_or_one(q: f64) -> f64 {
    if q.is_finite() && q >= 1.0 { q } else { 1.0 }
}

/// Absolute left edge of the video cell on a horizontal handle.
pub fn video_near(handle: &Handle) -> f64 {
    if handle.video_in_start {
        handle.origin
    } else {
        handle.origin + handle.position + handle.handle
    }
}

/// Absolute far edge of the video cell on this handle's axis.
pub fn video_far(handle: &Handle) -> f64 {
    video_near(handle) + video_extent(handle)
}

/// Largest `dar` rectangle that fits **inside** `vw`×`vh`, snapped to `q`
/// and to a reduced fraction of `dar` (16×9, 4×3, …) so mpv keepaspect
/// has no leftover bars. Never larger than the current cell.
#[cfg(test)]
pub fn shrink_to_dar(vw: f64, vh: f64, dar: f64, q: f64) -> Option<(f64, f64)> {
    if !vw.is_finite() || !vh.is_finite() || vw <= 0.0 || vh <= 0.0 {
        return None;
    }
    if !dar.is_finite() || dar <= 0.0 {
        return None;
    }
    let q = if q.is_finite() && q >= 1.0 { q } else { 1.0 };
    let (num, den) = approx_ratio(dar);
    let max_w = (vw / q).floor() * q;
    let max_h = (vh / q).floor() * q;
    if max_w < q || max_h < q {
        return None;
    }
    let mut k = (max_w / f64::from(num))
        .floor()
        .min((max_h / f64::from(den)).floor()) as i64;
    while k > 0 {
        let w = f64::from(num) * k as f64;
        let h = f64::from(den) * k as f64;
        if w <= max_w && h <= max_h && (w / q).fract().abs() < 1e-9 && (h / q).fract().abs() < 1e-9
        {
            return Some((w, h));
        }
        k -= 1;
    }
    None
}

/// The grid-aligned cell `w`×`h` already holds `dar` as closely as a
/// locked drag ([`follow_other_axis`] + grid snap) leaves it: rounding,
/// the handle-edge snap and an off-grid window edge add up to `q + 1` px
/// on either axis, which `panscan=1` crops. The first fit keeps such a cell instead of
/// dropping to the next exact-DAR lattice step (up to 16×9 ·
/// `q` px smaller), so a layout saved from a drag reopens at the same
/// size. Never grows anything.
pub fn holds_dar(w: f64, h: f64, dar: f64, q: f64) -> bool {
    if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 && dar.is_finite() && dar > 0.0) {
        return false;
    }
    let slack = q_or_one(q) + 1.0;
    (h - w / dar).abs() <= slack || (w - h * dar).abs() <= slack
}

#[cfg(test)]
fn approx_ratio(x: f64) -> (u32, u32) {
    let mut n = x;
    let mut a = n.floor().max(0.0) as u64;
    let mut num_m1 = 1u64;
    let mut den_m1 = 0u64;
    let mut num = a;
    let mut den = 1u64;
    for _ in 0..16 {
        if (num as f64 / den as f64 - x).abs() < 1e-6 {
            break;
        }
        let frac = n - n.floor();
        if frac < 1e-12 {
            break;
        }
        n = 1.0 / frac;
        if !n.is_finite() {
            break;
        }
        a = n.floor() as u64;
        let next_num = a.saturating_mul(num).saturating_add(num_m1);
        let next_den = a.saturating_mul(den).saturating_add(den_m1);
        if next_den > 64 || next_num > 10_000 {
            break;
        }
        num_m1 = num;
        den_m1 = den;
        num = next_num;
        den = next_den;
    }
    if den == 0 {
        (1, 1)
    } else {
        (num as u32, den as u32)
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Video-side pixel extent implied by a handle (`position` or `max − position`).
pub fn video_extent(handle: &Handle) -> f64 {
    if handle.video_in_start {
        handle.position
    } else {
        handle.max - handle.position
    }
}

/// Smallest video edge, so the picture stays watchable while locked.
pub const VIDEO_MIN_EDGE: f64 = 360.0;
/// Unlocked video cell floor (R10). Below this GtkPaned unmaps the
/// video child (`start_child_size == 0` / `== allocation`).
pub const VIDEO_UNLOCKED_MIN: f64 = 200.0;
/// Smallest intro / comments leftover, so those panels stay readable.
pub const SIBLING_MIN: f64 = 180.0;

/// Allowed video extent on this handle's axis: [`RATIO_MIN`]–[`RATIO_MAX`],
/// video not below `video_min`, sibling not below `sibling_min`.
pub fn extent_band(handle: &Handle, video_min: f64, sibling_min: f64) -> (f64, f64) {
    if !handle.max.is_finite() || handle.max <= 0.0 {
        return (0.0, 0.0);
    }
    let lo = (RATIO_MIN * handle.max).max(video_min);
    let hi = (RATIO_MAX * handle.max).min(handle.max - sibling_min);
    if hi < lo {
        let only = hi.max(0.0);
        (only, only)
    } else {
        (lo, hi)
    }
}

/// Landscape locked-drag band with per-axis sibling minimums (each floored at
/// [`SIBLING_MIN`]) and video ≥ [`VIDEO_MIN_EDGE`].
pub fn locked_band_with_mins(
    h: &Handle,
    v: &Handle,
    dar: f64,
    sibling_min_h: f64,
    sibling_min_v: f64,
) -> SizeBand {
    let video_min_h = if dar > 0.0 {
        (VIDEO_MIN_EDGE / dar).round().max(1.0)
    } else {
        VIDEO_MIN_EDGE
    };
    let sib_h = if sibling_min_h.is_finite() {
        sibling_min_h.max(SIBLING_MIN)
    } else {
        SIBLING_MIN
    };
    let sib_v = if sibling_min_v.is_finite() {
        sibling_min_v.max(SIBLING_MIN)
    } else {
        SIBLING_MIN
    };
    let (min_w, max_w) = extent_band(h, VIDEO_MIN_EDGE, sib_h);
    let (min_h, max_h) = extent_band(v, video_min_h, sib_v);
    SizeBand {
        min_w,
        max_w,
        min_h,
        max_h,
    }
}

/// Landscape locked-drag band: video ≥ [`VIDEO_MIN_EDGE`], sibling ≥ [`SIBLING_MIN`].
pub fn locked_band(h: &Handle, v: &Handle, dar: f64) -> SizeBand {
    locked_band_with_mins(h, v, dar, SIBLING_MIN, SIBLING_MIN)
}

/// Minimum child sizes (logical px) that make GtkPaned itself stop a
/// locked drag at the band edge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AxisLimit {
    pub video_min: i32,
    pub sibling_min: i32,
}

/// Per-axis limits for a locked fit, `[horizontal, vertical]`, using each
/// axis' actual sibling minimum (floored at [`SIBLING_MIN`]). Each axis band
/// is narrowed to what the other axis can follow at `dar`, so the handle
/// stops before the cell would have to stretch. `None` when no extent
/// satisfies both axes.
pub fn locked_limits_with_mins(
    h: &Handle,
    v: &Handle,
    dar: f64,
    sibling_min_h: f64,
    sibling_min_v: f64,
) -> Option<[AxisLimit; 2]> {
    if !dar.is_finite() || dar <= 0.0 {
        return None;
    }
    let band = locked_band_with_mins(h, v, dar, sibling_min_h, sibling_min_v);
    let w_lo = band.min_w.max(band.min_h * dar);
    let w_hi = band.max_w.min(band.max_h * dar);
    if w_hi < w_lo || w_hi <= 0.0 {
        return None;
    }
    let axis = |handle: &Handle, lo: f64, hi: f64| AxisLimit {
        video_min: lo.ceil() as i32,
        sibling_min: (handle.max - hi.floor()).max(0.0) as i32,
    };
    Some([axis(h, w_lo, w_hi), axis(v, w_lo / dar, w_hi / dar)])
}

/// Per-axis limits for a locked fit using the default [`SIBLING_MIN`] on both
/// axes.
#[cfg(test)]
pub fn locked_limits(h: &Handle, v: &Handle, dar: f64) -> Option<[AxisLimit; 2]> {
    locked_limits_with_mins(h, v, dar, SIBLING_MIN, SIBLING_MIN)
}

/// Min/max video cell on both axes ([`RATIO_MIN`]–[`RATIO_MAX`] of each handle `max`).
#[derive(Clone, Copy)]
pub struct SizeBand {
    pub min_w: f64,
    pub max_w: f64,
    pub min_h: f64,
    pub max_h: f64,
}

/// First landscape fit. Keep a saved cell within crop tolerance, otherwise
/// take the largest continuous DAR rectangle inside it. Only the minimum
/// viable DAR rectangle may exceed the user's box. Snap surface edges later.
pub fn first_fit_size((w, h): (f64, f64), band: SizeBand, dar: f64, q: f64) -> Option<(f64, f64)> {
    if ![w, h, dar].into_iter().all(|x| x.is_finite() && x > 0.0) {
        return None;
    }
    if (band.min_w..=band.max_w).contains(&w)
        && (band.min_h..=band.max_h).contains(&h)
        && holds_dar(w, h, dar, q)
    {
        return Some((w, h));
    }
    let lower = band.min_w.max(band.min_h * dar);
    let upper = band.max_w.min(band.max_h * dar);
    if lower > upper {
        // Rounded GTK minima and maxima can leave no exact intersection.
        return follow_other_axis(Orientation::Horizontal, w.min(h * dar), band, dar);
    }
    let width = w.min(h * dar).clamp(lower, upper);
    Some((width, width / dar))
}

/// Live drag: keep `dar` with a cheap multiply, no lattice search.
/// The moved axis stays at `proposed`; the other axis follows.
pub fn follow_other_axis(
    axis: Orientation,
    proposed: f64,
    band: SizeBand,
    dar: f64,
) -> Option<(f64, f64)> {
    if !proposed.is_finite() || proposed <= 0.0 {
        return None;
    }
    if !dar.is_finite() || dar <= 0.0 {
        return None;
    }
    match axis {
        Orientation::Horizontal => Some(clamp_to_dar(proposed, band, dar)),
        Orientation::Vertical => Some(clamp_to_dar(proposed * dar, band, dar)),
    }
}

/// Mid-drag locked follow: the dragged axis keeps its actual extent and
/// the other axis is `extent` × / ÷ `dar` rounded to 1 px, neither axis
/// snapped to the grid, so the cell aspect stays within 1 px of `dar`
/// every frame (grid snapping both axes made it wobble ±0.3 % and flip
/// the `panscan` crop axis). At a band wall both axes are clamped
/// ([`follow_other_axis`]). Release puts it on the grid
/// ([`release_grid_size`]).
pub fn live_follow_size(
    axis: Orientation,
    extent: f64,
    band: SizeBand,
    dar: f64,
) -> Option<(f64, f64)> {
    let (tw, th) = follow_other_axis(axis, extent, band, dar)?;
    Some((tw.round(), th.round()))
}

/// Drag release in a locked landscape fit: the dragged handle `moved` is
/// moved to the nearest position (inside [`RATIO_MIN`]–[`RATIO_MAX`] and
/// `limit`) whose video edge is on `q`, and the other axis follows that
/// snapped extent.
/// Feeding the result to [`grid_positions_for_size`] lands both handle
/// edges on the grid with the cell holding `dar` (same rule as a locked
/// refit). Idempotent: an already-snapped cell gives itself back.
pub fn release_grid_size(
    moved: &Handle,
    band: SizeBand,
    dar: f64,
    root_surface: (f64, f64),
    q: f64,
    limit: impl Fn(&Handle) -> Option<(f64, f64)>,
) -> Option<(f64, f64)> {
    if !moved.max.is_finite() || moved.max <= 0.0 {
        return None;
    }
    let root = match moved.orientation {
        Orientation::Horizontal => root_surface.0,
        Orientation::Vertical => root_surface.1,
    };
    let (lo, hi) = position_band(moved, &limit);
    let pos = f64::from(grid_position(
        edge_offset(moved, root),
        moved.position,
        lo,
        hi,
        q,
    )?);
    let extent = if moved.video_in_start {
        pos
    } else {
        moved.max - pos
    };
    follow_other_axis(moved.orientation, extent, band, dar)
}

/// What a landscape lock does when the video cell or a video handle
/// changed outside a drag (window resize / maximize, fullscreen exit, a
/// follow idle left over after release).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeRefit {
    /// The cell still holds the DAR: only put its handle edges back on
    /// the grid (each handle ≤ q − 1 px).
    Realign,
    /// Refit at the DAR from this axis' video extent: the other axis
    /// follows, and at a band wall the base axis is given back
    /// ([`follow_other_axis`]).
    FromAxis(Orientation),
}

/// A moved video handle refits from its axis (same rule as a drag
/// release). A cell that only changed size (no handle notify) keeps its
/// size while it still [`holds_dar`], otherwise it refits from its width
/// (a width-only window change leaves the height off the DAR).
pub fn resize_refit(moved: Option<Orientation>, cell: (f64, f64), dar: f64, q: f64) -> ResizeRefit {
    match moved {
        Some(axis) => ResizeRefit::FromAxis(axis),
        None if holds_dar(cell.0, cell.1, dar, q) => ResizeRefit::Realign,
        None => ResizeRefit::FromAxis(Orientation::Horizontal),
    }
}

/// GtkPaned's `min/max-position` for children whose minimum sizes along
/// the split are `start_min` / `end_min` and that share `extent`
/// (gtkpaned.c `gtk_paned_compute_position`).
pub fn paned_position_limits(
    extent: i32,
    start_min: i32,
    end_min: i32,
    shrink_start: bool,
    shrink_end: bool,
) -> (i32, i32) {
    let min = if shrink_start { 0 } else { start_min };
    let max = if shrink_end {
        extent
    } else {
        (extent - end_min).max(1)
    };
    (min, max.max(min))
}

/// Narrow `band` to the video extents the two innermost handles can reach
/// inside `limit` (GtkPaned's position range), so a refit target the
/// paned would clamp is given back on the other axis instead.
pub fn band_within_limits(
    band: SizeBand,
    h: &Handle,
    v: &Handle,
    limit: impl Fn(&Handle) -> Option<(f64, f64)>,
) -> SizeBand {
    let extents = |handle: &Handle, lo: f64, hi: f64| -> (f64, f64) {
        let Some((a, b)) = limit(handle) else {
            return (lo, hi);
        };
        let (e0, e1) = if handle.video_in_start {
            (a, b)
        } else {
            (handle.max - b, handle.max - a)
        };
        let (n0, n1) = (lo.max(e0), hi.min(e1));
        if n0 <= n1 { (n0, n1) } else { (lo, hi) }
    };
    let (min_w, max_w) = extents(h, band.min_w, band.max_w);
    let (min_h, max_h) = extents(v, band.min_h, band.max_h);
    SizeBand {
        min_w,
        max_w,
        min_h,
        max_h,
    }
}

/// [`RATIO_MIN`]–[`RATIO_MAX`] of the split, narrowed by `limit` (GtkPaned's
/// own min/max position) when the two overlap.
fn position_band(h: &Handle, limit: impl Fn(&Handle) -> Option<(f64, f64)>) -> (f64, f64) {
    let (mut lo, mut hi) = (RATIO_MIN * h.max, RATIO_MAX * h.max);
    if let Some((a, b)) = limit(h)
        && a.max(lo) <= b.min(hi)
    {
        lo = a.max(lo);
        hi = b.min(hi);
    }
    (lo, hi)
}

/// Keep `dar` when a bound is hit: the dragged axis is pushed back too,
/// so the cell does not stretch.
fn clamp_to_dar(mut tw: f64, band: SizeBand, dar: f64) -> (f64, f64) {
    tw = tw.clamp(band.min_w, band.max_w);
    let mut th = (tw / dar).round();
    if th > band.max_h {
        th = band.max_h;
        tw = (th * dar).round();
    } else if th < band.min_h {
        th = band.min_h;
        tw = (th * dar).round();
    }
    tw = tw.clamp(band.min_w, band.max_w);
    th = (tw / dar).round().clamp(band.min_h, band.max_h);
    if (tw / th - dar).abs() > 0.02 {
        tw = tw.clamp(band.min_w, band.max_w);
        th = (tw / dar).clamp(band.min_h, band.max_h);
        tw = (th * dar).clamp(band.min_w, band.max_w);
    }
    (tw, th)
}

/// Handle positions for a target video cell `tw`×`th`: the innermost
/// handle per axis, placed so the video edge it moves lands on `q` in
/// surface coordinates (`root_surface` is the layout root's surface
/// origin). Clamped to [`RATIO_MIN`]–[`RATIO_MAX`] of the split, narrowed
/// further by `limit` (GtkPaned's own min/max position) when given.
pub fn grid_positions_for_size(
    handles: &[Handle],
    tw: f64,
    th: f64,
    root_surface: (f64, f64),
    q: f64,
    limit: impl Fn(&Handle) -> Option<(f64, f64)>,
) -> Vec<(NodePath, i32)> {
    let mut out = Vec::new();
    for (orientation, extent, root) in [
        (Orientation::Horizontal, tw, root_surface.0),
        (Orientation::Vertical, th, root_surface.1),
    ] {
        let Some(h) = innermost(handles, orientation) else {
            continue;
        };
        if !extent.is_finite() || !h.max.is_finite() || h.max <= 0.0 {
            continue;
        }
        let pos = if h.video_in_start {
            extent
        } else {
            h.max - extent
        };
        let (lo, hi) = position_band(h, &limit);
        if let Some(p) = grid_position(edge_offset(h, root), pos, lo, hi, q) {
            out.push((h.path.clone(), p));
        }
    }
    out
}

/// Target video cell size and paned positions for a sibling-width-anchored
/// landscape sidebar transition step.
pub struct AnchoredLandscape {
    pub size: (f64, f64),
    pub positions: Vec<(NodePath, i32)>,
}

fn override_innermost_h_max(handles: &[Handle], target_h_max: Option<f64>) -> Vec<Handle> {
    let mut out = handles.to_vec();
    if let Some(m) = target_h_max.filter(|m| m.is_finite() && *m > 0.0)
        && let Some(idx) = out
            .iter()
            .enumerate()
            .filter(|(_, h)| h.orientation == Orientation::Horizontal)
            .max_by_key(|(_, h)| h.path.len())
            .map(|(i, _)| i)
    {
        out[idx].max = m;
    }
    out
}

/// Target `(tw, th)` and paned positions for a landscape sidebar-transition
/// frame anchored to a fixed horizontal sibling width (`h.max - video_extent(h)`).
///
/// The video + intro column absorbs sidebar expand/collapse deltas first; the
/// sibling only yields when video hits its own `[min_w, max_w]` band or vertical
/// DAR ceiling. Intermediate frames (`snap_to_grid == false`) write plain
/// rounded integer positions (`q = 1.0`); the final settled frame snaps once
/// onto `q`. When `target_h_max` is `Some`, uses that pre-layout target extent
/// (called from frame clock `UPDATE`) instead of the previous allocation.
#[allow(clippy::too_many_arguments)]
pub fn anchored_landscape_positions_for_sibling(
    handles: &[Handle],
    sibling_width: f64,
    target_h_max: Option<f64>,
    dar: f64,
    root_surface: (f64, f64),
    q: f64,
    snap_to_grid: bool,
    limit: impl Fn(&Handle) -> Option<(f64, f64)>,
) -> Option<AnchoredLandscape> {
    if !sibling_width.is_finite() || sibling_width < 0.0 || !dar.is_finite() || dar <= 0.0 {
        return None;
    }
    let eff_handles = override_innermost_h_max(handles, target_h_max);
    let h = innermost(&eff_handles, Orientation::Horizontal)?;
    let v = innermost(&eff_handles, Orientation::Vertical)?;
    if !h.max.is_finite() || h.max <= 0.0 || !v.max.is_finite() || v.max <= 0.0 {
        return None;
    }
    let band = band_within_limits(locked_band(h, v, dar), h, v, &limit);
    let desired_w = (h.max - sibling_width).max(1.0);
    let (tw, th) = follow_other_axis(Orientation::Horizontal, desired_w, band, dar)?;
    let eff_q = if snap_to_grid { q } else { 1.0 };
    let positions = grid_positions_for_size(&eff_handles, tw, th, root_surface, eff_q, &limit);
    Some(AnchoredLandscape {
        size: (tw, th),
        positions,
    })
}

/// Horizontal paned position for `FitMode::Off` anchored to a fixed horizontal
/// sibling width (`h.max - video_extent(h)`). When `target_h_max` is `Some`,
/// plans against that pre-layout target extent. Returns `(path, pos, settled_extent, max)`.
pub fn anchored_horizontal_position_for_sibling(
    handles: &[Handle],
    sibling_width: f64,
    target_h_max: Option<f64>,
    limit: impl Fn(&Handle) -> Option<(f64, f64)>,
) -> Option<(NodePath, i32, f64, f64)> {
    if !sibling_width.is_finite() || sibling_width < 0.0 {
        return None;
    }
    let eff_handles = override_innermost_h_max(handles, target_h_max);
    let h = innermost(&eff_handles, Orientation::Horizontal)?;
    if !h.max.is_finite() || h.max <= 0.0 {
        return None;
    }
    let desired_extent = (h.max - sibling_width).max(1.0);
    let raw_pos = if h.video_in_start {
        desired_extent
    } else {
        h.max - desired_extent
    };
    let (lo, hi) = position_band(h, &limit);
    let pos = raw_pos.clamp(lo, hi).round().max(0.0) as i32;
    let settled_extent = if h.video_in_start {
        f64::from(pos)
    } else {
        h.max - f64::from(pos)
    };
    Some((h.path.clone(), pos, settled_extent, h.max))
}

/// New handle positions after applying (`dw`, `dh`) to the innermost split
/// on each axis. Same-axis ancestors are left alone so the delta is not
/// applied twice.
#[cfg(test)]
pub fn fit_handle_positions(handles: &[Handle], dw: f64, dh: f64) -> Vec<(NodePath, i32)> {
    let mut out = Vec::new();
    if let Some(h) = innermost(handles, Orientation::Horizontal)
        && let Some(pos) = shifted(h, dw)
    {
        out.push((h.path.clone(), pos));
    }
    if let Some(h) = innermost(handles, Orientation::Vertical)
        && let Some(pos) = shifted(h, dh)
    {
        out.push((h.path.clone(), pos));
    }
    out
}

pub(crate) fn node_at<'a>(node: &'a Node, path: &[u8]) -> Option<&'a Node> {
    let mut cur = node;
    for &idx in path {
        match cur {
            Node::Split { start, end, .. } => {
                cur = if idx == 0 {
                    start.as_ref()
                } else {
                    end.as_ref()
                };
            }
            _ => return None,
        }
    }
    Some(cur)
}

/// Orientation and start child of the split at `path`, if that split
/// bounds the video cell (its subtree holds the video). Splits beside the
/// video (the live tree's room / streamer split) are not fit handles.
pub fn split_video_side<'a>(node: &'a Node, path: &[u8]) -> Option<(Orientation, &'a Node)> {
    match node_at(node, path)? {
        Node::Split {
            orientation,
            start,
            end,
            ..
        } if contains_video(start) || contains_video(end) => Some((*orientation, start.as_ref())),
        _ => None,
    }
}

pub fn contains_video(node: &Node) -> bool {
    match node {
        Node::Panel(PanelId::Video) => true,
        Node::Panel(_) | Node::Tabs(_) => false,
        Node::Split { start, end, .. } => contains_video(start) || contains_video(end),
    }
}

/// The video cell has a split handle on both axes: the splits on the path
/// from `root` to the video include a horizontal and a vertical one. With
/// an axis missing the cell cannot take the picture's DAR on its own, and a
/// fit lock would crop the picture to fill it.
pub fn video_has_both_axes(root: &Node) -> bool {
    let (mut horizontal, mut vertical) = (false, false);
    let mut cur = root;
    while let Node::Split {
        orientation,
        start,
        end,
        ..
    } = cur
    {
        cur = if contains_video(start) {
            start
        } else if contains_video(end) {
            end
        } else {
            return false;
        };
        match orientation {
            Orientation::Horizontal => horizontal = true,
            Orientation::Vertical => vertical = true,
        }
    }
    horizontal && vertical && contains_video(cur)
}

/// Deepest horizontal handle with video on `end` (left edge) and on
/// `start` (right edge). Vertical splits are ignored.
pub fn portrait_edges(handles: &[Handle]) -> (Option<&Handle>, Option<&Handle>) {
    let left = handles
        .iter()
        .filter(|h| h.orientation == Orientation::Horizontal && !h.video_in_start)
        .max_by_key(|h| h.path.len());
    let right = handles
        .iter()
        .filter(|h| h.orientation == Orientation::Horizontal && h.video_in_start)
        .max_by_key(|h| h.path.len());
    (left, right)
}

/// Absolute span the portrait edges can cover. A missing edge uses that
/// paned's far side, which is the video cell's pinned boundary.
pub fn portrait_span(left: Option<&Handle>, right: Option<&Handle>) -> Option<Span> {
    match (left, right) {
        (Some(l), Some(r)) => Some(Span {
            start: l.origin,
            end: r.origin + r.max + r.handle,
        }),
        (Some(l), None) => Some(Span {
            start: l.origin,
            end: l.origin + l.max + l.handle,
        }),
        (None, Some(r)) => Some(Span {
            start: r.origin,
            end: r.origin + r.max + r.handle,
        }),
        (None, None) => None,
    }
}

/// Left / right band mins for placing the portrait cell inside
/// [`portrait_span`]: each side's sibling min (floored at [`SIBLING_MIN`])
/// plus that edge's handle thickness (the span includes the handle, the
/// sibling does not), 0 for a missing edge. Without the handle a
/// grid-snapped edge sits 1 px past GtkPaned's own min/max position and
/// GTK clamps it back off the grid.
pub fn portrait_band_mins_with_siblings(
    left: Option<&Handle>,
    right: Option<&Handle>,
    left_sibling_min: f64,
    right_sibling_min: f64,
) -> (f64, f64) {
    let min = |h: Option<&Handle>, sib_min: f64| {
        h.map_or(0.0, |h| {
            let floor = if sib_min.is_finite() {
                sib_min.max(SIBLING_MIN)
            } else {
                SIBLING_MIN
            };
            floor + h.handle.max(0.0)
        })
    };
    (min(left, left_sibling_min), min(right, right_sibling_min))
}

/// Default [`portrait_band_mins_with_siblings`] using [`SIBLING_MIN`] on
/// both sides.
#[cfg(test)]
pub fn portrait_band_mins(left: Option<&Handle>, right: Option<&Handle>) -> (f64, f64) {
    portrait_band_mins_with_siblings(left, right, SIBLING_MIN, SIBLING_MIN)
}

/// Current left leftover over both leftovers, for redistributing slack
/// after a window resize. Missing edge → 0 share on that side.
pub fn leftover_share(left: Option<&Handle>, right: Option<&Handle>) -> f64 {
    let left_space = left
        .map(|h| if h.video_in_start { 0.0 } else { h.position })
        .unwrap_or(0.0);
    let right_space = right
        .map(|h| {
            if h.video_in_start {
                h.max - h.position
            } else {
                0.0
            }
        })
        .unwrap_or(0.0);
    let sum = left_space + right_space;
    if sum <= 1e-9 {
        0.5
    } else {
        (left_space / sum).clamp(0.0, 1.0)
    }
}

/// Live video cell implied by the current handle positions.
pub fn current_portrait_fit(
    left: Option<&Handle>,
    right: Option<&Handle>,
    span: Span,
) -> Option<PortraitFit> {
    let start = match left {
        Some(h) => video_near(h),
        None => span.start,
    };
    let end = match right {
        Some(h) => video_far(h),
        None => span.end,
    };
    let width = end - start;
    if !width.is_finite() || width <= 0.0 {
        return None;
    }
    Some(PortraitFit {
        left_x: start,
        width,
        capped: false,
    })
}

fn snap_down(value: f64, q: f64) -> f64 {
    let q = if q.is_finite() && q >= 1.0 { q } else { 1.0 };
    if !value.is_finite() || value <= 0.0 {
        return 0.0;
    }
    (value / q).floor() * q
}

/// Width = height × DAR, snapped to the offload grid. If that does not
/// fit between the sibling mins, cap the width and set `capped`. Leftover
/// is split by `left_share`.
pub fn portrait_fit(
    span: Span,
    cell_h: f64,
    dar: f64,
    q: f64,
    left_min: f64,
    right_min: f64,
    left_share: f64,
) -> Option<PortraitFit> {
    if !span.start.is_finite() || !span.end.is_finite() {
        return None;
    }
    let usable = span.end - span.start;
    if !usable.is_finite()
        || usable <= 0.0
        || !cell_h.is_finite()
        || cell_h <= 0.0
        || !dar.is_finite()
        || dar <= 0.0
    {
        return None;
    }
    let left_min = left_min.max(0.0);
    let right_min = right_min.max(0.0);
    let max_w = usable - left_min - right_min;
    if max_w <= 0.0 {
        return None;
    }
    let desired = snap_down(cell_h * dar, q);
    if desired < q {
        return None;
    }
    let (width, capped) = if desired > max_w {
        let capped_w = snap_down(max_w, q);
        if capped_w < q {
            return None;
        }
        (capped_w, true)
    } else {
        (desired, false)
    };
    place_width(span, width, left_min, right_min, left_share, capped)
}

/// Snap both video edges onto the offload grid in surface coordinates
/// (`surface_x` is the layout root's surface x).
pub fn snap_portrait_cell(
    fit: PortraitFit,
    span: Span,
    surface_x: f64,
    q: f64,
    left_min: f64,
    right_min: f64,
) -> PortraitFit {
    let (left_x, width) = snap_span(surface_x, fit.left_x, fit.width, q);
    let min_x = span.start + left_min.max(0.0);
    let max_x = span.end - right_min.max(0.0) - width;
    let left_x = if max_x >= min_x {
        snap_in_band(surface_x, left_x, min_x, max_x, q)
    } else {
        left_x
    };
    PortraitFit {
        left_x,
        width,
        capped: fit.capped,
    }
}

/// Keep `width` and split leftover by `left_share`. Used when the window
/// width changes but height (and therefore the locked cell) did not.
pub fn portrait_place(
    span: Span,
    width: f64,
    left_min: f64,
    right_min: f64,
    left_share: f64,
) -> Option<PortraitFit> {
    if !span.start.is_finite() || !span.end.is_finite() {
        return None;
    }
    let usable = span.end - span.start;
    if !usable.is_finite() || usable <= 0.0 || !width.is_finite() || width <= 0.0 {
        return None;
    }
    let left_min = left_min.max(0.0);
    let right_min = right_min.max(0.0);
    let max_w = usable - left_min - right_min;
    if max_w <= 0.0 {
        return None;
    }
    let (width, capped) = if width > max_w {
        (max_w, true)
    } else {
        (width, false)
    };
    place_width(span, width, left_min, right_min, left_share, capped)
}

fn place_width(
    span: Span,
    width: f64,
    left_min: f64,
    right_min: f64,
    left_share: f64,
    capped: bool,
) -> Option<PortraitFit> {
    let leftover = span.end - span.start - width;
    let mut left_space = leftover * left_share.clamp(0.0, 1.0);
    if left_space < left_min {
        left_space = left_min;
    }
    if leftover - left_space < right_min {
        left_space = leftover - right_min;
    }
    if left_space < left_min {
        left_space = left_min;
    }
    Some(PortraitFit {
        left_x: span.start + left_space,
        width,
        capped,
    })
}

/// Keep `fit.width`, snap `left_x` onto the grid, then clamp to mins.
pub fn grid_portrait_translate(
    span: Span,
    fit: PortraitFit,
    proposed_left_x: f64,
    left_min: f64,
    right_min: f64,
    surface_x: f64,
    q: f64,
) -> PortraitFit {
    let next = portrait_translate(span, fit, proposed_left_x, left_min, right_min);
    let min_x = span.start + left_min.max(0.0);
    let max_x = span.end - right_min.max(0.0) - next.width;
    let left_x = if max_x >= min_x {
        snap_in_band(surface_x, next.left_x, min_x, max_x, q)
    } else {
        snap_to_q(surface_x + next.left_x, q) - surface_x
    };
    PortraitFit {
        left_x,
        width: next.width,
        capped: next.capped,
    }
}

/// [`portrait_place`] with both edges snapped onto the grid.
pub fn grid_portrait_place(
    span: Span,
    width: f64,
    left_min: f64,
    right_min: f64,
    left_share: f64,
    surface_x: f64,
    q: f64,
) -> Option<PortraitFit> {
    let fit = portrait_place(span, width, left_min, right_min, left_share)?;
    Some(snap_portrait_cell(
        fit, span, surface_x, q, left_min, right_min,
    ))
}

/// Keep `fit.width` and slide the cell. Stops when either leftover would
/// drop below its min. A degenerate span (one edge, or already capped)
/// leaves `left_x` unchanged.
pub fn portrait_translate(
    span: Span,
    fit: PortraitFit,
    proposed_left_x: f64,
    left_min: f64,
    right_min: f64,
) -> PortraitFit {
    if !fit.width.is_finite() || fit.width <= 0.0 {
        return fit;
    }
    let min_x = span.start + left_min.max(0.0);
    let max_x = span.end - right_min.max(0.0) - fit.width;
    let left_x = if !proposed_left_x.is_finite() || max_x < min_x {
        fit.left_x
    } else {
        proposed_left_x.clamp(min_x, max_x)
    };
    PortraitFit {
        left_x,
        width: fit.width,
        capped: fit.capped,
    }
}

/// Min sizes so GtkPaned itself stops a translate when the opposite
/// sibling hits its min. Two-edge lock does **not** put a floor on the
/// video child: [`VIDEO_MIN_EDGE`] stretched short cells (height × DAR
/// < 360) and `panscan` cropped them. The cell is held by sync
/// write-back and resize flags. One edge still pins leftover so the
/// handle cannot grow the video (R7).
pub fn portrait_limits(
    left: Option<&Handle>,
    right: Option<&Handle>,
    span: Span,
    fit: PortraitFit,
    left_min: f64,
    right_min: f64,
) -> Vec<(NodePath, AxisLimit)> {
    let mut out = Vec::new();
    if let Some(h) = left {
        let (video_min, sibling_min) = if right.is_none() {
            (
                fit.width.ceil().max(1.0) as i32,
                (fit.left_x - span.start).ceil().max(0.0) as i32,
            )
        } else {
            (1, left_min.ceil().max(0.0) as i32)
        };
        out.push((
            h.path.clone(),
            AxisLimit {
                video_min,
                sibling_min,
            },
        ));
    }
    if let Some(h) = right {
        let (video_min, sibling_min) = if left.is_none() {
            (
                fit.width.ceil().max(1.0) as i32,
                (span.end - (fit.left_x + fit.width)).ceil().max(0.0) as i32,
            )
        } else {
            (1, right_min.ceil().max(0.0) as i32)
        };
        out.push((
            h.path.clone(),
            AxisLimit {
                video_min,
                sibling_min,
            },
        ));
    }
    out
}

/// Skip the coalesced portrait HIGH_IDLE only when `notify::position`
/// already queued it this frame. A drag that did not move the handle
/// (already at min) must not leave the flag set, or the next window-size
/// idle is skipped and the cell stays cropped.
pub fn portrait_skip_idle_after_drag(position_notify_queued: bool) -> bool {
    position_notify_queued
}

/// Local handle positions for `fit`. Outer paned first; inner `origin`
/// and `max` are derived from the outer write so both land in one layout.
pub fn portrait_positions(
    left: Option<&Handle>,
    right: Option<&Handle>,
    fit: PortraitFit,
) -> Vec<(NodePath, i32)> {
    let mut items: Vec<(&Handle, bool)> = Vec::new();
    if let Some(h) = left {
        items.push((h, true));
    }
    if let Some(h) = right {
        items.push((h, false));
    }
    items.sort_by_key(|(h, _)| h.path.len());
    let mut out = Vec::new();
    let mut pred_origin: Option<f64> = None;
    let mut pred_max: Option<f64> = None;
    for (i, (h, is_left)) in items.iter().enumerate() {
        let origin = pred_origin.unwrap_or(h.origin);
        let max = pred_max.unwrap_or(h.max);
        if !max.is_finite() || max <= 0.0 {
            continue;
        }
        let abs = if *is_left {
            fit.left_x
        } else {
            fit.left_x + fit.width
        };
        let pos = if *is_left {
            abs - origin - h.handle
        } else {
            abs - origin
        };
        let pos = pos.round().clamp(0.0, max) as i32;
        out.push((h.path.clone(), pos));
        if i + 1 < items.len() {
            let next_handle = items[i + 1].0.handle;
            if *is_left {
                pred_origin = Some(origin + f64::from(pos) + h.handle);
                pred_max = Some((max - f64::from(pos) - next_handle).max(0.0));
            } else {
                pred_origin = Some(origin);
                pred_max = Some((f64::from(pos) - next_handle).max(0.0));
            }
        }
    }
    out
}

fn innermost(handles: &[Handle], orientation: Orientation) -> Option<&Handle> {
    handles
        .iter()
        .filter(|h| h.orientation == orientation)
        .max_by_key(|h| h.path.len())
}

/// Config `ratio` → paned position on first allocation. `base` is the
/// split extent from `layout_build::ratio_base` (not `max-position`).
/// Non-finite ratios use 0.5; others are clamped to the config range.
pub fn position_for_ratio(ratio: f64, base: i32) -> i32 {
    let ratio = if ratio.is_finite() {
        ratio.clamp(RATIO_MIN, RATIO_MAX)
    } else {
        0.5
    };
    (f64::from(base) * ratio).round() as i32
}

/// Inverse of [`position_for_ratio`] for the user-drag write-back:
/// clamped to the config range and rounded to four decimals (≈0.26px
/// at 2560px), so reopening at the same size lands on the same pixel.
pub fn ratio_for_position(position: i32, base: i32) -> Option<f64> {
    if base <= 0 {
        return None;
    }
    let ratio = f64::from(position) / f64::from(base);
    if !ratio.is_finite() {
        return None;
    }
    Some(round_ratio(ratio))
}

/// Clamp to [`RATIO_MIN`]–[`RATIO_MAX`] and keep four decimals.
pub fn round_ratio(ratio: f64) -> f64 {
    (ratio.clamp(RATIO_MIN, RATIO_MAX) * 10_000.0).round() / 10_000.0
}

#[cfg(test)]
fn shifted(handle: &Handle, delta: f64) -> Option<i32> {
    if !delta.is_finite() || !handle.max.is_finite() || handle.max <= 0.0 {
        return None;
    }
    let signed = if handle.video_in_start { delta } else { -delta };
    let next = handle.position + signed;
    if !next.is_finite() {
        return None;
    }
    let lo = RATIO_MIN * handle.max;
    let hi = RATIO_MAX * handle.max;
    Some(next.clamp(lo, hi).round().max(0.0) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout_config::default_landscape;

    #[test]
    fn leftover_1122x637_snaps_to_exact_16_by_9() {
        let (tw, th) = shrink_to_dar(1122.0, 637.0, 16.0 / 9.0, 2.0).unwrap();
        assert_eq!((tw, th), (1120.0, 630.0));
        assert!((tw / th - 16.0 / 9.0).abs() < 1e-12);
    }

    #[test]
    fn pillarbox_fits_inside_and_matches_dar() {
        let dar = 16.0 / 9.0;
        let (tw, th) = shrink_to_dar(1362.0, 752.0, dar, 1.0).unwrap();
        assert!(tw <= 1362.0 && th <= 752.0);
        assert!((tw / th - dar).abs() < 1e-12);
    }

    #[test]
    fn letterbox_fits_inside_and_matches_dar() {
        let dar = 16.0 / 9.0;
        let (tw, th) = shrink_to_dar(1000.0, 1000.0, dar, 1.0).unwrap();
        assert!(tw <= 1000.0 && th <= 1000.0);
        assert!((tw / th - dar).abs() < 1e-12);
    }

    #[test]
    fn never_grows_either_side() {
        let (tw, th) = shrink_to_dar(800.0, 600.0, 16.0 / 9.0, 1.0).unwrap();
        assert!(tw <= 800.0 && th <= 600.0);
    }

    #[test]
    fn twenty_one_nine_is_wider_than_sixteen_nine() {
        let wide = shrink_to_dar(2000.0, 800.0, 21.0 / 9.0, 1.0).unwrap();
        let hd = shrink_to_dar(2000.0, 800.0, 16.0 / 9.0, 1.0).unwrap();
        assert!(wide.0 > hd.0);
        assert!((wide.0 / wide.1 - 21.0 / 9.0).abs() < 1e-12);
        assert!((hd.0 / hd.1 - 16.0 / 9.0).abs() < 1e-12);
    }

    #[test]
    fn invalid_inputs_yield_none() {
        assert!(shrink_to_dar(0.0, 100.0, 1.0, 1.0).is_none());
        assert!(shrink_to_dar(100.0, 0.0, 1.0, 1.0).is_none());
        assert!(shrink_to_dar(100.0, 100.0, 0.0, 1.0).is_none());
        assert!(shrink_to_dar(100.0, 100.0, f64::NAN, 1.0).is_none());
    }

    #[test]
    fn snap_quantum_is_two_at_scale_1_5() {
        assert_eq!(snap_quantum(1.5), 2.0);
        assert_eq!(snap_quantum(1.0), 1.0);
    }

    #[test]
    fn keep_width_roundtrip_16_9_4_3_16_9() {
        let band = SizeBand {
            min_w: VIDEO_MIN_EDGE,
            max_w: 1600.0,
            min_h: 200.0,
            max_h: 900.0,
        };
        let start_w = 1120.0;
        let (w16, _) =
            follow_other_axis(Orientation::Horizontal, start_w, band, 16.0 / 9.0).unwrap();
        let (w43, h43) = follow_other_axis(Orientation::Horizontal, w16, band, 4.0 / 3.0).unwrap();
        let (w16b, _) = follow_other_axis(Orientation::Horizontal, w43, band, 16.0 / 9.0).unwrap();
        assert!((w16 - start_w).abs() < 2.0);
        assert_eq!(w16, w43);
        assert!((w16b - w16).abs() < 2.0);
        assert!((h43 - w43 / (4.0 / 3.0)).abs() < 2.0);
        // shrink_to_dar on the same sequence monotonically loses width.
        let (s16, _) = shrink_to_dar(start_w, 800.0, 16.0 / 9.0, 1.0).unwrap();
        let (s43, _) = shrink_to_dar(s16, 800.0, 4.0 / 3.0, 1.0).unwrap();
        let (s16b, _) = shrink_to_dar(s43, 800.0, 16.0 / 9.0, 1.0).unwrap();
        assert!(s16b < s16);
    }

    #[test]
    fn live_follow_only_changes_the_other_axis() {
        let band = SizeBand {
            min_w: 200.0,
            max_w: 1600.0,
            min_h: 150.0,
            max_h: 900.0,
        };
        let (tw, th) =
            follow_other_axis(Orientation::Horizontal, 1122.0, band, 16.0 / 9.0).unwrap();
        assert_eq!((tw, th), (1122.0, 631.0));
    }

    #[test]
    fn height_wall_also_stops_width() {
        let dar = 16.0 / 9.0;
        let (tw, th) = follow_other_axis(
            Orientation::Horizontal,
            1920.0,
            SizeBand {
                min_w: 360.0,
                max_w: 2000.0,
                min_h: 200.0,
                max_h: 500.0,
            },
            dar,
        )
        .unwrap();
        assert!(th <= 500.0);
        assert!(tw < 1920.0);
        assert!((tw / th - dar).abs() < 0.03);
    }

    #[test]
    fn video_floor_stops_shrink() {
        let dar = 16.0 / 9.0;
        let (tw, th) = follow_other_axis(
            Orientation::Horizontal,
            80.0,
            SizeBand {
                min_w: 360.0,
                max_w: 1600.0,
                min_h: 202.0,
                max_h: 900.0,
            },
            dar,
        )
        .unwrap();
        assert!(tw >= 360.0);
        assert!(th >= 202.0);
        assert!((tw / th - dar).abs() < 0.03);
    }

    #[test]
    fn grid_positions_for_size_moves_both_axes() {
        let handles = [
            handle(&[], Orientation::Horizontal, true, 1122.0, 1600.0),
            handle(&[0], Orientation::Vertical, true, 637.0, 1000.0),
        ];
        let out = grid_positions_for_size(&handles, 1120.0, 630.0, (0.0, 0.0), 1.0, |_| None);
        assert_eq!(out.len(), 2);
        assert_eq!(out.iter().find(|(p, _)| p.is_empty()).unwrap().1, 1120);
        assert_eq!(
            out.iter().find(|(p, _)| p.as_slice() == [0]).unwrap().1,
            630
        );
    }

    #[test]
    fn video_in_end_extent_maps_back() {
        let h = handle(&[], Orientation::Horizontal, false, 400.0, 1000.0);
        assert!((video_extent(&h) - 600.0).abs() < 1e-9);
        let out = grid_positions_for_size(&[h], 500.0, 0.0, (0.0, 0.0), 1.0, |_| None);
        assert_eq!(out[0].1, 500);
    }

    fn handle(
        path: &[u8],
        orientation: Orientation,
        video_in_start: bool,
        position: f64,
        max: f64,
    ) -> Handle {
        handle_at(path, orientation, video_in_start, position, max, 0.0)
    }

    fn handle_at(
        path: &[u8],
        orientation: Orientation,
        video_in_start: bool,
        position: f64,
        max: f64,
        origin: f64,
    ) -> Handle {
        Handle {
            path: path.to_vec(),
            orientation,
            video_in_start,
            position,
            max,
            origin,
            handle: 0.0,
        }
    }

    fn handle_full(
        path: &[u8],
        orientation: Orientation,
        video_in_start: bool,
        position: f64,
        max: f64,
        origin: f64,
        handle: f64,
    ) -> Handle {
        Handle {
            path: path.to_vec(),
            orientation,
            video_in_start,
            position,
            max,
            origin,
            handle,
        }
    }

    #[test]
    fn live_follow_holds_dar_within_one_px() {
        for dar in [16.0 / 9.0, 4.0 / 3.0, 2.35, 1.0] {
            let h = handle(&[], Orientation::Horizontal, true, 1121.0, 1602.0);
            let v = handle(&[0], Orientation::Vertical, true, 631.0, 1001.0);
            let band = locked_band(&h, &v, dar);
            for w in 300..1500 {
                let w = f64::from(w);
                let (tw, th) =
                    live_follow_size(Orientation::Horizontal, w, band, dar).expect("follow");
                assert_eq!(tw.fract(), 0.0, "dar {dar} w {w}");
                assert_eq!(th.fract(), 0.0, "dar {dar} w {w}");
                assert!(
                    (th - tw / dar).abs() <= 1.0 && (tw - th * dar).abs() <= dar.max(1.0),
                    "dar {dar} w {w}: {tw}x{th}"
                );
                // Inside the band the dragged extent is kept as is.
                if tw > band.min_w + 2.0 && tw < band.max_w - 2.0 && th < band.max_h - 2.0 {
                    assert_eq!(tw, w, "dar {dar} w {w}");
                }
            }
            for hh in 200..900 {
                let hh = f64::from(hh);
                let (tw, th) =
                    live_follow_size(Orientation::Vertical, hh, band, dar).expect("follow");
                let err = (th - tw / dar).abs().min((tw - th * dar).abs());
                assert!(err <= 1.0, "dar {dar} h {hh}: {tw}x{th}");
                // Inside the band height is kept and width follows to 0.5 px.
                if tw > band.min_w + 2.0
                    && tw < band.max_w - 2.0
                    && th > band.min_h + 2.0
                    && th < band.max_h - 2.0
                {
                    assert_eq!(th, hh, "dar {dar} h {hh}");
                    assert!((tw - th * dar).abs() <= 0.5, "dar {dar} h {hh}: {tw}x{th}");
                }
            }
        }
    }

    #[test]
    fn release_snap_puts_both_axes_on_grid_at_dar() {
        let q = 2.0;
        // Odd surface origin (rail + headerbar) and 1 px handles.
        let root = (61.0, 47.0);
        for dar in [16.0 / 9.0, 4.0 / 3.0, 2.35] {
            for pos in 500..1350 {
                let mk = |hp: f64, vp: f64| {
                    [
                        handle_full(&[], Orientation::Horizontal, true, hp, 1601.0, 0.0, 1.0),
                        handle_full(&[0], Orientation::Vertical, true, vp, 999.0, 0.0, 1.0),
                    ]
                };
                let vp = (f64::from(pos) / dar).round();
                let handles = mk(f64::from(pos), vp);
                let band = locked_band(&handles[0], &handles[1], dar);
                let (tw, th) =
                    release_grid_size(&handles[0], band, dar, root, q, |_| None).expect("release");
                let out = grid_positions_for_size(&handles, tw, th, root, q, |_| None);
                let get = |p: &[u8]| f64::from(out.iter().find(|(x, _)| x == p).unwrap().1);
                let (w, h) = (get(&[]), get(&[0]));
                assert_eq!(off_grid(root.0 + w, q), 0.0, "dar {dar} pos {pos}");
                assert_eq!(off_grid(root.1 + h, q), 0.0, "dar {dar} pos {pos}");
                assert!(
                    (h - w / dar).abs() <= q,
                    "dar {dar} pos {pos}: {w}x{h} off DAR"
                );
                // Inside the band the dragged handle moves at most q − 1.
                if w > band.min_w + q && w < band.max_w - q && h < band.max_h - q {
                    assert!((w - f64::from(pos)).abs() <= q - 1.0, "dar {dar} pos {pos}");
                }
                // Idempotent: a follow idle re-running it changes nothing.
                let again = mk(w, h);
                let (tw2, th2) = release_grid_size(&again[0], band, dar, root, q, |_| None)
                    .expect("release again");
                let out2 = grid_positions_for_size(&again, tw2, th2, root, q, |_| None);
                assert_eq!(out, out2, "dar {dar} pos {pos}");
            }
            // Vertical handle dragged: height snaps, width follows.
            for vpos in 300..760 {
                let mk = |hp: f64, vp: f64| {
                    [
                        handle_full(&[], Orientation::Horizontal, true, hp, 1601.0, 0.0, 1.0),
                        handle_full(&[0], Orientation::Vertical, true, vp, 999.0, 0.0, 1.0),
                    ]
                };
                let hp = (f64::from(vpos) * dar).round();
                let handles = mk(hp, f64::from(vpos));
                let band = locked_band(&handles[0], &handles[1], dar);
                let (tw, th) =
                    release_grid_size(&handles[1], band, dar, root, q, |_| None).expect("release");
                let out = grid_positions_for_size(&handles, tw, th, root, q, |_| None);
                let get = |p: &[u8]| f64::from(out.iter().find(|(x, _)| x == p).unwrap().1);
                let (w, h) = (get(&[]), get(&[0]));
                assert_eq!(off_grid(root.0 + w, q), 0.0, "dar {dar} vpos {vpos}");
                assert_eq!(off_grid(root.1 + h, q), 0.0, "dar {dar} vpos {vpos}");
                assert!(
                    (h - w / dar).abs() <= q,
                    "dar {dar} vpos {vpos}: {w}x{h} off DAR"
                );
                if w > band.min_w + q
                    && w < band.max_w - q
                    && h > band.min_h + q
                    && h < band.max_h - q
                {
                    assert!(
                        (h - f64::from(vpos)).abs() <= q - 1.0,
                        "dar {dar} vpos {vpos}"
                    );
                }
                let again = mk(w, h);
                let (tw2, th2) = release_grid_size(&again[1], band, dar, root, q, |_| None)
                    .expect("release again");
                let out2 = grid_positions_for_size(&again, tw2, th2, root, q, |_| None);
                assert_eq!(out, out2, "dar {dar} vpos {vpos}");
            }
        }
    }

    #[test]
    fn locked_limits_stop_before_other_axis_saturates() {
        let dar = 16.0 / 9.0;
        let h = handle(&[], Orientation::Horizontal, true, 1121.0, 1500.0);
        let v = handle(&[0], Orientation::Vertical, true, 637.0, 980.0);
        let [lh, lv] = locked_limits(&h, &v, dar).unwrap();
        // Horizontal tops out at max - SIBLING_MIN (1320); vertical follows
        // to ~742 instead of saturating at 980 - 180 = 800.
        assert_eq!(
            lh,
            AxisLimit {
                video_min: 361,
                sibling_min: 180
            }
        );
        assert!((203..=204).contains(&lv.video_min));
        assert!((237..=239).contains(&lv.sibling_min));
        let tiny = handle(&[], Orientation::Horizontal, true, 200.0, 400.0);
        assert!(locked_limits(&tiny, &v, dar).is_none());
    }

    #[test]
    fn pillarbox_moves_innermost_horizontal_only() {
        let dar = 16.0 / 9.0;
        let vw = 1362.0;
        let vh = 752.0;
        let (tw, th) = shrink_to_dar(vw, vh, dar, 1.0).unwrap();
        let handles = [
            handle(&[], Orientation::Horizontal, true, vw, 1603.0),
            handle(&[0], Orientation::Vertical, true, vh, 997.0),
        ];
        let out = fit_handle_positions(&handles, tw - vw, th - vh);
        assert_eq!(out.len(), 2);
        let h = out.iter().find(|(p, _)| p.is_empty()).unwrap().1;
        let v = out.iter().find(|(p, _)| p.as_slice() == [0]).unwrap().1;
        assert!(h as f64 <= vw && v as f64 <= vh);
        assert!((f64::from(h) / f64::from(v) - dar).abs() < 0.02);
    }

    #[test]
    fn video_in_end_moves_handle_the_other_way() {
        let handles = [handle(&[], Orientation::Horizontal, false, 400.0, 1000.0)];
        let out = fit_handle_positions(&handles, -50.0, 0.0);
        assert_eq!(out[0].1, 450);
    }

    #[test]
    fn same_axis_nested_uses_innermost_only() {
        let handles = [
            handle(&[], Orientation::Horizontal, true, 1200.0, 1920.0),
            handle(&[0], Orientation::Horizontal, false, 500.0, 1200.0),
        ];
        let out = fit_handle_positions(&handles, -40.0, 0.0);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, vec![0]);
        assert_eq!(out[0].1, 540);
    }

    #[test]
    fn clamp_stays_inside_ratio_band() {
        let handles = [handle(&[], Orientation::Horizontal, true, 200.0, 1000.0)];
        let out = fit_handle_positions(&handles, -195.0, 0.0);
        assert_eq!(out[0].1, (RATIO_MIN * 1000.0).round() as i32);
    }

    #[test]
    fn landscape_tree_has_video_on_start() {
        let root = default_landscape().root;
        let (orientation, start) = split_video_side(&root, &[]).unwrap();
        assert_eq!(orientation, Orientation::Horizontal);
        assert!(contains_video(start));
        let (orientation, start) = split_video_side(&root, &[0]).unwrap();
        assert_eq!(orientation, Orientation::Vertical);
        assert!(contains_video(start));
    }

    #[test]
    fn live_tree_side_split_is_not_a_video_handle() {
        // Default live tree: H[ V[video, live_info], live_chat ].
        let root = crate::layout_config::default_live().root;
        assert!(split_video_side(&root, &[]).is_some());
        assert!(split_video_side(&root, &[0]).is_some());
        assert_eq!(split_video_side(&root, &[0, 1]), None);
        // 「右侧一栏」: H[ video, V[live_info, live_chat] ]: [1] is beside the video.
        let (_, right_col) = crate::layout_config::live_presets()
            .into_iter()
            .find(|(name, _)| *name == "右侧一栏")
            .expect("preset");
        assert!(split_video_side(&right_col.root, &[]).is_some());
        assert_eq!(split_video_side(&right_col.root, &[1]), None);
    }

    #[test]
    fn vod_side_split_is_not_a_video_handle() {
        // 「三栏」: H[ video, V[tabs, tabs] ]: [1] is beside the video.
        let (_, layout) = crate::layout_config::presets()
            .into_iter()
            .find(|(name, _)| *name == "三栏")
            .expect("preset");
        assert!(split_video_side(&layout.root, &[]).is_some());
        assert_eq!(split_video_side(&layout.root, &[1]), None);
    }

    #[test]
    fn portrait_fit_9_by_16_splits_leftover() {
        let dar = 9.0 / 16.0;
        let span = Span {
            start: 0.0,
            end: 1600.0,
        };
        let fit = portrait_fit(span, 900.0, dar, 1.0, SIBLING_MIN, SIBLING_MIN, 0.5).unwrap();
        assert!(!fit.capped);
        assert_eq!(fit.width, (900.0 * dar).floor());
        let leftover = 1600.0 - fit.width;
        assert!((fit.left_x - leftover * 0.5).abs() < 1e-9);
        assert!((span.end - (fit.left_x + fit.width) - leftover * 0.5).abs() < 1e-9);
    }

    #[test]
    fn portrait_fit_caps_wide_picture() {
        let dar = 16.0 / 9.0;
        let span = Span {
            start: 0.0,
            end: 1600.0,
        };
        let fit = portrait_fit(span, 900.0, dar, 1.0, SIBLING_MIN, SIBLING_MIN, 0.4).unwrap();
        assert!(fit.capped);
        assert_eq!(fit.width, 1600.0 - 2.0 * SIBLING_MIN);
        assert_eq!(fit.left_x, SIBLING_MIN);
        assert_eq!(span.end - (fit.left_x + fit.width), SIBLING_MIN);
    }

    #[test]
    fn portrait_translate_keeps_width_and_stops_at_mins() {
        let span = Span {
            start: 0.0,
            end: 1600.0,
        };
        let fit = PortraitFit {
            left_x: 400.0,
            width: 500.0,
            capped: false,
        };
        let left = portrait_translate(span, fit, 0.0, SIBLING_MIN, SIBLING_MIN);
        assert_eq!(left.width, 500.0);
        assert_eq!(left.left_x, SIBLING_MIN);
        let right = portrait_translate(span, fit, 2000.0, SIBLING_MIN, SIBLING_MIN);
        assert_eq!(right.width, 500.0);
        assert_eq!(right.left_x, 1600.0 - SIBLING_MIN - 500.0);
    }

    #[test]
    fn portrait_positions_nested_orders_match() {
        let fit = PortraitFit {
            left_x: 300.0,
            width: 600.0,
            capped: false,
        };
        // Default portrait: right = root, left = inner start-child.
        let left_inner = handle(&[0], Orientation::Horizontal, false, 480.0, 960.0);
        let right_outer = handle(&[], Orientation::Horizontal, true, 960.0, 1920.0);
        let inner_first = portrait_positions(Some(&left_inner), Some(&right_outer), fit);
        let right_pos = inner_first.iter().find(|(p, _)| p.is_empty()).unwrap().1;
        let left_pos = inner_first
            .iter()
            .find(|(p, _)| p.as_slice() == [0])
            .unwrap()
            .1;
        assert_eq!(right_pos, 900);
        assert_eq!(left_pos, 300);

        // Reversed nesting: left = root, right = inner end-child.
        let left_outer = handle(&[], Orientation::Horizontal, false, 480.0, 1920.0);
        let right_inner = handle_at(&[1], Orientation::Horizontal, true, 480.0, 1440.0, 480.0);
        let outer_first = portrait_positions(Some(&left_outer), Some(&right_inner), fit);
        let left_pos = outer_first.iter().find(|(p, _)| p.is_empty()).unwrap().1;
        let right_pos = outer_first
            .iter()
            .find(|(p, _)| p.as_slice() == [1])
            .unwrap()
            .1;
        assert_eq!(left_pos, 300);
        assert_eq!(right_pos, 600);
        let abs_left = f64::from(left_pos);
        let abs_right = 300.0 + f64::from(right_pos);
        assert_eq!(abs_left, 300.0);
        assert_eq!(abs_right, 900.0);
    }

    #[test]
    fn portrait_limits_two_edge_video_min_is_one() {
        let span = Span {
            start: 0.0,
            end: 1600.0,
        };
        let fit = PortraitFit {
            left_x: 400.0,
            width: 800.0,
            capped: false,
        };
        let left = handle(&[0], Orientation::Horizontal, false, 400.0, 1200.0);
        let right = handle(&[], Orientation::Horizontal, true, 1200.0, 1600.0);
        let limits = portrait_limits(
            Some(&left),
            Some(&right),
            span,
            fit,
            SIBLING_MIN,
            SIBLING_MIN,
        );
        let left_lim = limits.iter().find(|(p, _)| p.as_slice() == [0]).unwrap().1;
        let right_lim = limits.iter().find(|(p, _)| p.is_empty()).unwrap().1;
        assert_eq!(left_lim.sibling_min, SIBLING_MIN as i32);
        assert_eq!(right_lim.sibling_min, SIBLING_MIN as i32);
        assert_eq!(left_lim.video_min, 1);
        assert_eq!(right_lim.video_min, 1);
    }

    #[test]
    fn portrait_short_cell_stays_at_height_times_dar() {
        let dar = 9.0 / 16.0;
        let cell_h = 500.0;
        let span = Span {
            start: 0.0,
            end: 1600.0,
        };
        let fit = portrait_fit(span, cell_h, dar, 1.0, SIBLING_MIN, SIBLING_MIN, 0.5).unwrap();
        let max_w = cell_h * dar;
        assert!(!fit.capped);
        assert!(fit.width <= max_w);
        assert!((fit.width - snap_down(max_w, 1.0)).abs() < 1e-9);
        assert!(fit.width < VIDEO_MIN_EDGE);
        let left = handle(&[0], Orientation::Horizontal, false, fit.left_x, 1200.0);
        let right = handle(
            &[],
            Orientation::Horizontal,
            true,
            fit.left_x + fit.width,
            1600.0,
        );
        let limits = portrait_limits(
            Some(&left),
            Some(&right),
            span,
            fit,
            SIBLING_MIN,
            SIBLING_MIN,
        );
        for (_, lim) in limits {
            assert!(
                f64::from(lim.video_min) <= fit.width,
                "video_min {} would stretch the cell past height×DAR {}",
                lim.video_min,
                fit.width
            );
        }
    }

    #[test]
    fn portrait_skip_idle_only_when_notify_queued() {
        assert!(portrait_skip_idle_after_drag(true));
        assert!(!portrait_skip_idle_after_drag(false));
    }

    #[test]
    fn portrait_place_keeps_locked_width() {
        let span = Span {
            start: 0.0,
            end: 1600.0,
        };
        let fit = portrait_place(span, 506.0, SIBLING_MIN, SIBLING_MIN, 0.4).unwrap();
        assert_eq!(fit.width, 506.0);
        assert!(!fit.capped);
        assert!(fit.left_x >= SIBLING_MIN);
        assert!(span.end - (fit.left_x + fit.width) >= SIBLING_MIN);
    }

    #[test]
    fn unlocked_floors_are_200_and_180() {
        assert_eq!(VIDEO_UNLOCKED_MIN, 200.0);
        assert_eq!(SIBLING_MIN, 180.0);
    }

    #[test]
    fn portrait_limits_single_edge_pins_handle() {
        let span = Span {
            start: 0.0,
            end: 1000.0,
        };
        let fit = PortraitFit {
            left_x: 400.0,
            width: 600.0,
            capped: false,
        };
        let left = handle(&[0], Orientation::Horizontal, false, 400.0, 1000.0);
        let limits = portrait_limits(Some(&left), None, span, fit, SIBLING_MIN, 0.0);
        assert_eq!(limits.len(), 1);
        assert_eq!(
            limits[0].1,
            AxisLimit {
                video_min: 600,
                sibling_min: 400,
            }
        );
        let right_fit = PortraitFit {
            left_x: 0.0,
            width: 600.0,
            capped: false,
        };
        let right = handle(&[], Orientation::Horizontal, true, 600.0, 1000.0);
        let limits = portrait_limits(None, Some(&right), span, right_fit, 0.0, SIBLING_MIN);
        assert_eq!(limits.len(), 1);
        assert_eq!(
            limits[0].1,
            AxisLimit {
                video_min: 600,
                sibling_min: 400,
            }
        );
    }

    fn on_grid(surface: f64, q: f64) {
        let v = snap_to_q(surface, q);
        assert!(
            (surface - v).abs() < 1e-9,
            "surface {surface} not on q={q} (nearest {v})"
        );
    }

    fn assert_edges_on_grid(origin: (f64, f64), size: (f64, f64), q: f64) {
        on_grid(origin.0, q);
        on_grid(origin.1, q);
        on_grid(origin.0 + size.0, q);
        on_grid(origin.1 + size.1, q);
    }

    #[test]
    fn grid_inner_cell_portrait_odd_height_rounds_bottom_up() {
        let q = 2.0;
        // On-screen K1: window-bounded cell_h=997 (no handle below).
        let cell = grid_inner_cell((528.0, 20.0), (560.0, 997.0), q);
        assert_eq!(cell.origin, (528.0, 20.0));
        assert_eq!(cell.size, (560.0, 996.0));
        assert_edges_on_grid(cell.origin, cell.size, q);
        // `fit_width` uses the aligned height; the widget keeps 997.
        let dar = 9.0 / 16.0;
        assert_eq!(snap_down(cell.size.1 * dar, q), 560.0);
    }

    #[test]
    fn grid_inner_cell_odd_origin_rounds_inward() {
        let q = 2.0;
        let cell = grid_inner_cell((47.0, 21.0), (560.0, 996.0), q);
        assert_eq!(cell.origin, (48.0, 22.0));
        assert_eq!(cell.size, (558.0, 994.0));
        assert_edges_on_grid(cell.origin, cell.size, q);
        let on = grid_inner_cell((48.0, 20.0), (560.0, 996.0), q);
        assert_eq!(on.size, (560.0, 996.0));
    }

    /// Default landscape: video in start of a vertical split inside the
    /// start of a horizontal split. Both far edges are handle edges.
    fn landscape_handles(h_pos: f64, v_pos: f64) -> [Handle; 2] {
        [
            handle_full(&[], Orientation::Horizontal, true, h_pos, 1500.0, 0.0, 1.0),
            handle_full(&[0], Orientation::Vertical, true, v_pos, 1000.0, 0.0, 1.0),
        ]
    }

    #[test]
    fn refit_odd_dragged_width_puts_far_edge_on_grid() {
        // On-screen: fit off, drag to an odd 833 px, refit keep-width.
        // The far edge must land on the grid through the handle (no
        // 1 px end margin), and the window-bounded near edges stay.
        let q = 2.0;
        let dar = 16.0 / 9.0;
        let root = (0.0, 0.0);
        let handles = landscape_handles(833.0, 469.0);
        let raw = (root, (833.0, 469.0));
        let cell = grid_inner_cell(raw.0, raw.1, q);
        assert_eq!(cell.size, (832.0, 468.0));
        let band = SizeBand {
            min_w: 360.0,
            max_w: 1275.0,
            min_h: 200.0,
            max_h: 850.0,
        };
        let (tw, th) = follow_other_axis(Orientation::Horizontal, cell.size.0, band, dar).unwrap();
        let out = grid_positions_for_size(&handles, tw, th, root, q, |_| None);
        let h = out.iter().find(|(p, _)| p.is_empty()).unwrap().1;
        let v = out.iter().find(|(p, _)| p.as_slice() == [0]).unwrap().1;
        assert_eq!(h, 832);
        on_grid(f64::from(h), q);
        on_grid(f64::from(v), q);
        assert_eq!(off_grid(root.0 + f64::from(h), q), 0.0);
        assert_eq!(off_grid(root.1 + f64::from(v), q), 0.0);
        assert!(holds_dar(f64::from(h), f64::from(v), dar, q));
    }

    #[test]
    fn grid_positions_odd_root_and_handle_thickness() {
        let q = 2.0;
        // Odd rail (47) and odd top (13): window edges stay odd, the
        // handle-bounded far edges are on the grid in surface coordinates.
        let root = (47.0, 13.0);
        let handles = landscape_handles(900.0, 500.0);
        let out = grid_positions_for_size(&handles, 896.0, 504.0, root, q, |_| None);
        for (path, pos) in &out {
            let surface = if path.is_empty() { root.0 } else { root.1 };
            on_grid(surface + f64::from(*pos), q);
        }
        // Video in end: the near edge sits after the handle.
        let end = handle_full(
            &[],
            Orientation::Horizontal,
            false,
            401.0,
            1200.0,
            10.0,
            1.0,
        );
        let out = grid_positions_for_size(&[end], 600.0, 0.0, (47.0, 0.0), q, |_| None);
        let pos = f64::from(out[0].1);
        on_grid(47.0 + 10.0 + pos + 1.0, q);
        assert!((pos - 600.0).abs() <= 1.0);
    }

    #[test]
    fn grid_positions_respect_gtk_limit_on_grid() {
        let q = 2.0;
        let handles = landscape_handles(900.0, 500.0);
        // GtkPaned would clamp to 801 (odd); the grid band stops at 800.
        let out = grid_positions_for_size(&handles, 1000.0, 500.0, (0.0, 0.0), q, |h| {
            (h.orientation == Orientation::Horizontal).then_some((300.0, 801.0))
        });
        assert_eq!(out.iter().find(|(p, _)| p.is_empty()).unwrap().1, 800);
    }

    #[test]
    fn release_snap_moves_at_most_q_minus_one() {
        let q = 2.0;
        // Far edge of a start-child video: offset = paned surface x.
        assert_eq!(grid_position(47.0, 834.0, 180.0, 1300.0, q), Some(835));
        assert_eq!(grid_position(47.0, 835.0, 180.0, 1300.0, q), Some(835));
        // Near edge after a 1 px handle (offset 47 + 1 = 48).
        assert_eq!(grid_position(48.0, 401.0, 180.0, 1300.0, q), Some(402));
        // Clamp first, then stay on the grid inside the band.
        assert_eq!(grid_position(0.0, 2000.0, 180.0, 1301.0, q), Some(1300));
        assert_eq!(grid_position(0.0, 10.0, 181.0, 1300.0, q), Some(182));
        for pos in 200..240 {
            let p = grid_position(47.0, f64::from(pos), 180.0, 1300.0, q).unwrap();
            assert!((p - pos).abs() <= 1);
            on_grid(47.0 + f64::from(p), q);
        }
        // Integer scale: never moves.
        assert_eq!(grid_position(47.0, 833.0, 180.0, 1300.0, 1.0), Some(833));
    }

    #[test]
    fn portrait_band_mins_keep_siblings_within_gtk_limits() {
        // Xvfb probe: root 593 px (handle 1) at odd surface x 47; a
        // band without the handle put the right edge at local 413, one
        // past GtkPaned's max-position 412 (sibling min 180), and GTK
        // clamped it back off the grid.
        let q = 2.0;
        let sx = 47.0;
        let right = handle_full(&[], Orientation::Horizontal, true, 414.0, 592.0, 0.0, 1.0);
        let left = handle_full(&[0], Orientation::Horizontal, false, 207.0, 413.0, 0.0, 1.0);
        let span = portrait_span(Some(&left), Some(&right)).unwrap();
        let (lmin, rmin) = portrait_band_mins(Some(&left), Some(&right));
        assert_eq!((lmin, rmin), (SIBLING_MIN + 1.0, SIBLING_MIN + 1.0));
        assert_eq!(portrait_band_mins(None, None), (0.0, 0.0));
        for share in [0.0, 0.5, 1.0] {
            let fit = portrait_fit(span, 480.0, 9.0 / 16.0, q, lmin, rmin, share).unwrap();
            let fit = snap_portrait_cell(fit, span, sx, q, lmin, rmin);
            on_grid(sx + fit.left_x, q);
            on_grid(sx + fit.left_x + fit.width, q);
            let pos = portrait_positions(Some(&left), Some(&right), fit);
            let root = pos.iter().find(|(p, _)| p.is_empty()).unwrap().1;
            let inner = pos.iter().find(|(p, _)| p.as_slice() == [0]).unwrap().1;
            assert!(
                f64::from(root) <= right.max - SIBLING_MIN,
                "share {share}: {root}"
            );
            assert!(f64::from(inner) >= SIBLING_MIN, "share {share}: {inner}");
        }
    }

    #[test]
    fn edge_handles_pick_deepest_per_side() {
        // Portrait default: inner (video in end) = left, outer (video in
        // start) = right; the landscape-style vertical axis is absent.
        let handles = [
            handle(&[], Orientation::Horizontal, true, 1100.0, 1600.0),
            handle(&[0], Orientation::Horizontal, false, 400.0, 1100.0),
        ];
        let paths: Vec<_> = edge_handles(&handles)
            .iter()
            .map(|h| h.path.clone())
            .collect();
        assert_eq!(paths, vec![vec![], vec![0]]);
        // Three columns: the outer start-side handle is shadowed.
        let handles = [
            handle(&[], Orientation::Horizontal, true, 1300.0, 1600.0),
            handle(&[0], Orientation::Horizontal, true, 900.0, 1300.0),
        ];
        let paths: Vec<_> = edge_handles(&handles)
            .iter()
            .map(|h| h.path.clone())
            .collect();
        assert_eq!(paths, vec![vec![0]]);
    }

    #[test]
    fn portrait_positions_include_handle_and_grid() {
        let q = 2.0;
        let surface_x = 47.0;
        let handle_w = 1.0;
        let span = Span {
            start: 0.0,
            end: 1600.0,
        };
        let dar = 9.0 / 16.0;
        let fit = portrait_fit(span, 900.0, dar, q, SIBLING_MIN, SIBLING_MIN, 0.5).unwrap();
        let fit = snap_portrait_cell(fit, span, surface_x, q, SIBLING_MIN, SIBLING_MIN);
        on_grid(surface_x + fit.left_x, q);
        on_grid(surface_x + fit.left_x + fit.width, q);

        let left = handle_full(
            &[0],
            Orientation::Horizontal,
            false,
            400.0,
            1200.0,
            0.0,
            handle_w,
        );
        let right = handle_full(
            &[],
            Orientation::Horizontal,
            true,
            1200.0,
            1600.0,
            0.0,
            handle_w,
        );
        let out = portrait_positions(Some(&left), Some(&right), fit);
        let right_pos = f64::from(out.iter().find(|(p, _)| p.is_empty()).unwrap().1);
        let left_pos = f64::from(out.iter().find(|(p, _)| p.as_slice() == [0]).unwrap().1);
        let cell_left = left.origin + left_pos + handle_w;
        let cell_right = right.origin + right_pos;
        assert!((cell_left - fit.left_x).abs() < 1e-9);
        assert!((cell_right - (fit.left_x + fit.width)).abs() < 1e-9);
        on_grid(surface_x + cell_left, q);
        on_grid(surface_x + cell_right, q);
        assert_eq!(cell_right - cell_left, fit.width);
    }

    #[test]
    fn portrait_translate_keeps_width_on_grid() {
        let q = 2.0;
        let surface_x = 47.0;
        let span = Span {
            start: 0.0,
            end: 1600.0,
        };
        let fit = PortraitFit {
            left_x: 400.0,
            width: 560.0,
            capped: false,
        };
        let (left_x, width) = snap_span(surface_x, fit.left_x, fit.width, q);
        let fit = PortraitFit {
            left_x,
            width,
            ..fit
        };
        on_grid(surface_x + fit.left_x, q);
        on_grid(surface_x + fit.left_x + fit.width, q);
        let moved = grid_portrait_translate(
            span,
            fit,
            fit.left_x + 25.0,
            SIBLING_MIN,
            SIBLING_MIN,
            surface_x,
            q,
        );
        assert_eq!(moved.width, fit.width);
        on_grid(surface_x + moved.left_x, q);
        on_grid(surface_x + moved.left_x + moved.width, q);
    }

    #[test]
    fn portrait_wall_clamp_stays_on_grid() {
        let q = 2.0;
        let surface_x = 47.0;
        let span = Span {
            start: 0.0,
            end: 1600.0,
        };
        let width = 506.0;
        let fit = PortraitFit {
            left_x: SIBLING_MIN,
            width,
            capped: false,
        };
        let snapped = snap_portrait_cell(fit, span, surface_x, q, SIBLING_MIN, SIBLING_MIN);
        on_grid(surface_x + snapped.left_x, q);
        on_grid(surface_x + snapped.left_x + snapped.width, q);
        assert!(snapped.left_x + 1e-9 >= SIBLING_MIN);
        assert!(span.end - (snapped.left_x + snapped.width) + 1e-9 >= SIBLING_MIN);

        let left_wall =
            grid_portrait_translate(span, snapped, 0.0, SIBLING_MIN, SIBLING_MIN, surface_x, q);
        on_grid(surface_x + left_wall.left_x, q);
        on_grid(surface_x + left_wall.left_x + left_wall.width, q);
        assert_eq!(left_wall.width, snapped.width);
        assert!(left_wall.left_x + 1e-9 >= SIBLING_MIN);

        let right_wall = grid_portrait_translate(
            span,
            snapped,
            10_000.0,
            SIBLING_MIN,
            SIBLING_MIN,
            surface_x,
            q,
        );
        on_grid(surface_x + right_wall.left_x, q);
        on_grid(surface_x + right_wall.left_x + right_wall.width, q);
        assert_eq!(right_wall.width, snapped.width);
        assert!(span.end - (right_wall.left_x + right_wall.width) + 1e-9 >= SIBLING_MIN);
        // Raw max_x = 914 → surface 961 → device 1441.5. Inwards snap keeps integer.
        assert_eq!(((surface_x + right_wall.left_x) * 1.5).fract(), 0.0);
        assert_eq!(
            ((surface_x + right_wall.left_x + right_wall.width) * 1.5).fract(),
            0.0
        );
        assert_eq!(((surface_x + left_wall.left_x) * 1.5).fract(), 0.0);
    }

    #[test]
    fn portrait_nested_orders_with_handle_match() {
        let fit = PortraitFit {
            left_x: 300.0,
            width: 600.0,
            capped: false,
        };
        let hw = 1.0;
        let left_inner = handle_full(&[0], Orientation::Horizontal, false, 480.0, 960.0, 0.0, hw);
        let right_outer = handle_full(&[], Orientation::Horizontal, true, 960.0, 1920.0, 0.0, hw);
        let inner_first = portrait_positions(Some(&left_inner), Some(&right_outer), fit);
        let right_pos = f64::from(inner_first.iter().find(|(p, _)| p.is_empty()).unwrap().1);
        let left_pos = f64::from(
            inner_first
                .iter()
                .find(|(p, _)| p.as_slice() == [0])
                .unwrap()
                .1,
        );
        assert_eq!(right_pos, 900.0);
        assert_eq!(left_pos, 299.0);
        assert_eq!(left_pos + hw, 300.0);

        let left_outer = handle_full(&[], Orientation::Horizontal, false, 480.0, 1920.0, 0.0, hw);
        let right_inner = handle_full(
            &[1],
            Orientation::Horizontal,
            true,
            480.0,
            1440.0,
            480.0,
            hw,
        );
        let outer_first = portrait_positions(Some(&left_outer), Some(&right_inner), fit);
        let left_pos = f64::from(outer_first.iter().find(|(p, _)| p.is_empty()).unwrap().1);
        let right_pos = f64::from(
            outer_first
                .iter()
                .find(|(p, _)| p.as_slice() == [1])
                .unwrap()
                .1,
        );
        assert_eq!(left_pos, 299.0);
        let abs_left = left_pos + hw;
        let abs_right = 300.0 + right_pos;
        assert_eq!(abs_left, 300.0);
        assert_eq!(abs_right, 900.0);
    }

    #[test]
    fn ratio_position_round_trips_within_a_pixel() {
        for base in [400, 997, 1440, 1600, 2560, 3840] {
            for pos in (0..=base).step_by(7) {
                let ratio = ratio_for_position(pos, base).unwrap();
                let back = position_for_ratio(ratio, base);
                let lo = (f64::from(base) * RATIO_MIN).round() as i32;
                let hi = (f64::from(base) * RATIO_MAX).round() as i32;
                let want = pos.clamp(lo, hi);
                assert!(
                    (back - want).abs() <= 1,
                    "base {base} pos {pos}: ratio {ratio} -> {back}, want {want}"
                );
            }
        }
    }

    #[test]
    fn ratio_for_position_rounds_and_clamps() {
        assert_eq!(ratio_for_position(733, 1000), Some(0.733));
        assert_eq!(ratio_for_position(1, 3), Some(0.3333));
        assert_eq!(ratio_for_position(10, 1000), Some(RATIO_MIN));
        assert_eq!(ratio_for_position(990, 1000), Some(RATIO_MAX));
        assert_eq!(ratio_for_position(10, 0), None);
        assert_eq!(ratio_for_position(10, -5), None);
        assert_eq!(position_for_ratio(f64::NAN, 1000), 500);
    }

    #[test]
    fn resize_refit_by_moved_axis_and_cell() {
        let dar = 16.0 / 9.0;
        // A moved video handle refits from its axis, DAR or not.
        assert_eq!(
            resize_refit(Some(Orientation::Vertical), (1056.0, 594.0), dar, 1.0),
            ResizeRefit::FromAxis(Orientation::Vertical)
        );
        assert_eq!(
            resize_refit(Some(Orientation::Horizontal), (2068.0, 594.0), dar, 1.0),
            ResizeRefit::FromAxis(Orientation::Horizontal)
        );
        // Size-only change: a cell still at DAR only realigns.
        assert_eq!(
            resize_refit(None, (1056.0, 594.0), dar, 1.0),
            ResizeRefit::Realign
        );
        assert_eq!(
            resize_refit(None, (1052.0, 594.0), dar, 2.0),
            ResizeRefit::Realign
        );
        // The BW maximize: width-only growth leaves 2068x594, refit from
        // the width.
        assert_eq!(
            resize_refit(None, (2068.0, 594.0), dar, 1.0),
            ResizeRefit::FromAxis(Orientation::Horizontal)
        );
        assert_eq!(
            resize_refit(None, (1056.0, 900.0), dar, 1.0),
            ResizeRefit::FromAxis(Orientation::Horizontal)
        );
    }

    #[test]
    fn paned_limits_match_gtk_compute_position() {
        // Neither child shrinks: both minimums count.
        assert_eq!(
            paned_position_limits(2535, 361, 213, false, false),
            (361, 2322)
        );
        // Shrinkable children drop their minimum.
        assert_eq!(paned_position_limits(1304, 203, 628, true, true), (0, 1304));
        assert_eq!(
            paned_position_limits(1304, 203, 628, false, true),
            (203, 1304)
        );
        // Minimums larger than the extent: max never below min (or 1).
        assert_eq!(
            paned_position_limits(300, 200, 250, false, false),
            (200, 200)
        );
        assert_eq!(paned_position_limits(100, 0, 250, true, false), (0, 1));
    }

    #[test]
    fn band_within_limits_gives_the_width_back() {
        let dar = 16.0 / 9.0;
        let h = handle(&[], Orientation::Horizontal, true, 2068.0, 2535.0);
        let v = handle(&[0], Orientation::Vertical, true, 594.0, 1304.0);
        let band = locked_band(&h, &v, dar);
        // Bottom panel needs 500 px: the video can only reach 804 high.
        let limit = |x: &Handle| {
            Some(if x.orientation == Orientation::Horizontal {
                (361.0, 2322.0)
            } else {
                (203.0, 804.0)
            })
        };
        let narrowed = band_within_limits(band, &h, &v, limit);
        assert_eq!(narrowed.max_h, 804.0);
        assert_eq!(narrowed.max_w, 2322.0);
        let (tw, th) = follow_other_axis(Orientation::Horizontal, 2068.0, narrowed, dar).unwrap();
        assert_eq!(th, 804.0);
        assert!((tw / th - dar).abs() < 0.01, "{tw}x{th}");
        assert!(tw < 2068.0, "width not given back: {tw}");
        // Video in end: the limit is mirrored onto the extent.
        let v_end = handle(&[0], Orientation::Vertical, false, 500.0, 1304.0);
        let n = band_within_limits(band, &h, &v_end, |_| Some((400.0, 1100.0)));
        assert_eq!(
            (n.min_h, n.max_h),
            (band.min_h.max(204.0), band.max_h.min(904.0))
        );
        // Disjoint limits leave the band alone.
        let n = band_within_limits(band, &h, &v, |_| Some((5000.0, 6000.0)));
        assert_eq!((n.min_w, n.max_w), (band.min_w, band.max_w));
    }

    #[test]
    fn first_fit_uses_continuous_dar_and_both_limits() {
        let band = SizeBand {
            min_w: 360.,
            min_h: 203.,
            max_w: 1400.,
            max_h: 810.,
        };
        let dar = 16. / 9.;
        let fit = |w, h, limits| first_fit_size((w, h), limits, dar, 2.).unwrap();
        assert_eq!(fit(848., 478., band), (848., 478.));
        assert_eq!(fit(1310., 802., band), (1310., 1310. / dar));
        assert_eq!(fit(970., 492., band), (492. * dar, 492.));
        assert_eq!(
            fit(
                1310.,
                802.,
                SizeBand {
                    max_w: 955.,
                    ..band
                }
            ),
            (955., 955. / dar)
        );
        assert_eq!(
            fit(
                1310.,
                802.,
                SizeBand {
                    max_h: 500.,
                    ..band
                }
            ),
            (500. * dar, 500.)
        );
        assert_eq!(fit(210., 201., band), (203. * dar, 203.));
        assert_eq!(first_fit_size((970., 492.), band, f64::NAN, 2.), None);
    }

    #[test]
    fn holds_dar_keeps_dragged_cells_only() {
        let dar = 16.0 / 9.0;
        // Left by a locked drag at q=2 (1052/dar = 591.75).
        assert!(holds_dar(1052.0, 594.0, dar, 2.0));
        assert!(holds_dar(1120.0, 630.0, dar, 2.0));
        // Unfitted cells still go through shrink_to_dar.
        assert!(!holds_dar(1086.0, 574.0, dar, 2.0));
        assert!(!holds_dar(1052.0, 600.0, dar, 2.0));
        // q=1 allows 2px: 591.75 → 592 holds, 594 does not.
        assert!(holds_dar(1052.0, 592.0, dar, 1.0));
        assert!(!holds_dar(1052.0, 594.0, dar, 1.0));
        assert!(!holds_dar(0.0, 594.0, dar, 2.0));
        assert!(!holds_dar(1052.0, 594.0, f64::NAN, 2.0));
    }

    #[test]
    fn video_has_both_axes_by_tree() {
        use crate::layout_config::{default_live, default_portrait, live_presets, presets};
        let preset = |name: &str| {
            presets()
                .into_iter()
                .chain(live_presets())
                .find(|(n, _)| *n == name)
                .map(|(_, tree)| tree.root)
                .unwrap()
        };
        // H[V[video, live_info], chat].
        assert!(video_has_both_axes(&default_live().root));
        // H[video, V[live_info, chat]]: the video spans the full height.
        assert!(!video_has_both_axes(&preset("右侧一栏")));
        // H[V[video, Tabs[intro, related]], comments].
        assert!(video_has_both_axes(&default_landscape().root));
        // H[H[tabs, video], comments]: two handles, one axis.
        assert!(!video_has_both_axes(&default_portrait().root));
        // V[video, tabs].
        assert!(!video_has_both_axes(&preset("上下")));
        assert!(!video_has_both_axes(&preset("三栏")));
        assert!(!video_has_both_axes(&Node::Panel(PanelId::Video)));
        // No video at all, however many splits.
        let split = |orientation, start, end| Node::Split {
            orientation,
            ratio: 0.5,
            start: Box::new(start),
            end: Box::new(end),
        };
        assert!(!video_has_both_axes(&split(
            Orientation::Horizontal,
            split(
                Orientation::Vertical,
                Node::Panel(PanelId::LiveInfo),
                Node::Panel(PanelId::LiveChat),
            ),
            Node::Panel(PanelId::LiveChat),
        )));
        // Video in `end` on both levels.
        assert!(video_has_both_axes(&split(
            Orientation::Vertical,
            Node::Panel(PanelId::LiveChat),
            split(
                Orientation::Horizontal,
                Node::Panel(PanelId::LiveInfo),
                Node::Panel(PanelId::Video),
            ),
        )));
    }

    #[test]
    fn wide_screen_edge_ratios_round_trip_without_15_85_clamp() {
        // On a 2560px wide split, a 180px sibling sits at ~7.03% / ~92.97%.
        // Both must round-trip without bouncing back to 15% / 85%.
        for (base, pos) in [(2560, 180), (2560, 2380), (3840, 180), (3840, 3660)] {
            let ratio = ratio_for_position(pos, base).unwrap();
            let back = position_for_ratio(ratio, base);
            assert!(
                (back - pos).abs() <= 1,
                "base={base} pos={pos}: ratio={ratio} back={back}"
            );
        }
        // Collapsed side splits at 0 / base clamp to RATIO_MIN / RATIO_MAX.
        assert_eq!(ratio_for_position(0, 1000), Some(RATIO_MIN));
        assert_eq!(ratio_for_position(1000, 1000), Some(RATIO_MAX));
    }

    #[test]
    fn locked_limits_with_wide_sibling_caps_cross_axis_and_release_holds_dar() {
        let dar = 16.0 / 9.0;
        // Horizontal sibling needs 320px (> SIBLING_MIN 180px) on a 1600px split,
        // so video width cannot exceed 1280px and height must stop at 720px.
        let h = handle(&[], Orientation::Horizontal, true, 1200.0, 1600.0);
        let v = handle(&[0], Orientation::Vertical, true, 760.0, 1000.0);
        let [lh, lv] = locked_limits_with_mins(&h, &v, dar, 320.0, SIBLING_MIN).unwrap();
        assert_eq!(lh.sibling_min, 320);
        assert_eq!(lv.sibling_min, 1000 - 720);
        // Repeating with the same natural min (not the inflated limit) is idempotent.
        assert_eq!(
            locked_limits_with_mins(&h, &v, dar, 320.0, SIBLING_MIN).unwrap(),
            [lh, lv]
        );

        // Even if only gtk_limit knows about the 320px sibling (e.g. max=1280),
        // band_within_limits + live_follow_size / release_grid_size push the
        // dragged vertical axis back so the cell holds DAR on the grid.
        let limit = |x: &Handle| {
            Some(if x.orientation == Orientation::Horizontal {
                (361.0, 1280.0)
            } else {
                (203.0, 820.0)
            })
        };
        let band = band_within_limits(locked_band(&h, &v, dar), &h, &v, limit);
        assert_eq!(band.max_w, 1280.0);

        let (lw, lh_px) = live_follow_size(Orientation::Vertical, 760.0, band, dar).unwrap();
        assert!(lw <= 1280.0);
        assert!(
            holds_dar(lw, lh_px, dar, 1.0),
            "live follow off DAR: {lw}x{lh_px}"
        );

        let root = (47.0, 0.0);
        let q = 2.0;
        let (rw, rh) = release_grid_size(&v, band, dar, root, q, limit).unwrap();
        assert!(holds_dar(rw, rh, dar, q), "release off DAR: {rw}x{rh}");
        let positions = grid_positions_for_size(&[h, v], rw, rh, root, q, limit);
        let h_pos = positions.iter().find(|(p, _)| p.is_empty()).unwrap().1;
        let v_pos = positions
            .iter()
            .find(|(p, _)| p.as_slice() == [0])
            .unwrap()
            .1;
        assert_eq!(off_grid(root.0 + f64::from(h_pos), q), 0.0);
        assert_eq!(off_grid(root.1 + f64::from(v_pos), q), 0.0);
        assert!(
            holds_dar(f64::from(h_pos), f64::from(v_pos), dar, q),
            "snapped cell off DAR: {h_pos}x{v_pos}"
        );
    }

    #[test]
    fn portrait_band_mins_with_siblings_respects_natural_min_above_default() {
        let left = Handle {
            path: vec![0],
            orientation: Orientation::Horizontal,
            video_in_start: false,
            position: 320.0,
            max: 1000.0,
            origin: 0.0,
            handle: 1.0,
        };
        let right = Handle {
            path: vec![],
            orientation: Orientation::Horizontal,
            video_in_start: true,
            position: 1000.0,
            max: 1600.0,
            origin: 0.0,
            handle: 1.0,
        };
        assert_eq!(
            portrait_band_mins_with_siblings(Some(&left), Some(&right), 320.0, 120.0),
            (321.0, SIBLING_MIN + 1.0)
        );
        assert_eq!(
            portrait_band_mins_with_siblings(None, Some(&right), 320.0, 260.0),
            (0.0, 261.0)
        );
    }

    fn count_reversals(values: &[f64]) -> usize {
        let mut revs = 0;
        let mut last_dir = 0i8;
        for pair in values.windows(2) {
            let d = if pair[1] > pair[0] + 0.5 {
                1
            } else if pair[1] < pair[0] - 0.5 {
                -1
            } else {
                0
            };
            if d != 0 {
                if last_dir != 0 && d != last_dir {
                    revs += 1;
                }
                last_dir = d;
            }
        }
        revs
    }

    #[test]
    fn sibling_anchor_keeps_right_panel_fixed_and_zero_reversals() {
        let dar = 16.0 / 9.0;
        let q = 2.0;

        // 1. 16:9 DAR-cap narrowest (v_max=670, sibling_min=180 -> max_h=490 ->
        // w_hi=round(490*16/9)=872; h_max=1215 -> min sibling=1215-872=343).
        // Every step keeps sibling strictly 343px.
        let handles = vec![
            Handle {
                path: vec![],
                orientation: Orientation::Horizontal,
                video_in_start: true,
                position: 872.0,
                max: 1215.0,
                origin: 0.0,
                handle: 1.0,
            },
            Handle {
                path: vec![0],
                orientation: Orientation::Vertical,
                video_in_start: true,
                position: 490.0,
                max: 670.0,
                origin: 0.0,
                handle: 1.0,
            },
        ];
        let limit = |h: &Handle| {
            if h.orientation == Orientation::Horizontal {
                if h.video_in_start {
                    Some((VIDEO_MIN_EDGE, h.max - SIBLING_MIN))
                } else {
                    Some((SIBLING_MIN, h.max - VIDEO_MIN_EDGE))
                }
            } else {
                Some((200.0, h.max - SIBLING_MIN))
            }
        };
        let mut seq = Vec::new();
        for step in (1039..=1215)
            .rev()
            .step_by(4)
            .chain((1039..=1215).step_by(4))
        {
            let m = f64::from(step);
            let res = anchored_landscape_positions_for_sibling(
                &handles,
                343.0,
                Some(m),
                dar,
                (64.0, 47.0),
                q,
                step == 1039 || step == 1215,
                limit,
            )
            .expect("anchored");
            let pos_h = f64::from(res.positions.iter().find(|(p, _)| p.is_empty()).unwrap().1);
            let sib = m - pos_h;
            seq.push(sib);
            assert!(
                (sib - 343.0).abs() <= 1.0,
                "DAR-cap narrowest step h_max={m}: sibling={sib} drifted from 343"
            );
            assert!(
                (res.size.1 - res.size.0 / dar).abs() <= 1.5,
                "DAR drifted: {:?}",
                res.size
            );
        }
        assert_eq!(count_reversals(&seq), 0);

        // 2. Natural-min narrowest (189px) when vertical room is generous (v_max=960).
        let tall_handles = vec![
            handles[0].clone(),
            Handle {
                max: 960.0,
                ..handles[1].clone()
            },
        ];
        for m in [1215.0, 1127.0, 1039.0, 1127.0, 1215.0] {
            let res = anchored_landscape_positions_for_sibling(
                &tall_handles,
                189.0,
                Some(m),
                dar,
                (64.0, 47.0),
                q,
                m == 1039.0 || m == 1215.0,
                limit,
            )
            .expect("anchored");
            let pos_h = f64::from(res.positions.iter().find(|(p, _)| p.is_empty()).unwrap().1);
            assert!(
                ((m - pos_h) - 189.0).abs() <= 1.0,
                "natural-min sibling drifted at h_max={m}: {}",
                m - pos_h
            );
        }

        // 3. Narrow window hitting VIDEO_MIN_EDGE (360px): video clamps at 360 and
        // sibling absorbs only overflow; restoring width returns exact sibling_width.
        let mut sibs = Vec::new();
        for m in [680.0, 620.0, 580.0, 540.0, 580.0, 620.0, 680.0] {
            let res = anchored_landscape_positions_for_sibling(
                &tall_handles,
                280.0,
                Some(m),
                dar,
                (64.0, 47.0),
                q,
                m == 540.0 || m == 680.0,
                limit,
            )
            .expect("narrow");
            let pos_h = f64::from(res.positions.iter().find(|(p, _)| p.is_empty()).unwrap().1);
            assert!(pos_h >= VIDEO_MIN_EDGE, "video fell below floor: {pos_h}");
            sibs.push(m - pos_h);
        }
        assert_eq!(sibs[0], 280.0);
        assert_eq!(sibs[3], 540.0 - 360.0);
        assert_eq!(*sibs.last().unwrap(), 280.0);

        // 4. Vertical DAR ceiling (v_max=670, sibling_min=180 -> max_h=490 -> w_hi=871):
        // collapsing sidebar widens h_max past w_hi + sibling_width; video caps cleanly
        // and sibling absorbs surplus, then returns to exact sibling_width on re-expand.
        let res_wide = anchored_landscape_positions_for_sibling(
            &handles,
            240.0,
            Some(1215.0),
            dar,
            (64.0, 47.0),
            q,
            true,
            limit,
        )
        .expect("dar cap");
        let pos_wide = f64::from(
            res_wide
                .positions
                .iter()
                .find(|(p, _)| p.is_empty())
                .unwrap()
                .1,
        );
        assert!(pos_wide <= 872.0, "video exceeded DAR ceiling: {pos_wide}");
        assert!(1215.0 - pos_wide >= 240.0);

        let res_back = anchored_landscape_positions_for_sibling(
            &handles,
            240.0,
            Some(1039.0),
            dar,
            (240.0, 47.0),
            q,
            true,
            limit,
        )
        .expect("dar back");
        let pos_back = f64::from(
            res_back
                .positions
                .iter()
                .find(|(p, _)| p.is_empty())
                .unwrap()
                .1,
        );
        assert!(((1039.0 - pos_back) - 240.0).abs() <= 1.0);

        // 5. video_in_start == false symmetry & FitMode::Off.
        let rev_handles = vec![
            Handle {
                video_in_start: false,
                position: 339.0,
                ..handles[0].clone()
            },
            handles[1].clone(),
        ];
        let rev_res = anchored_landscape_positions_for_sibling(
            &rev_handles,
            339.0,
            Some(1039.0),
            dar,
            (240.0, 47.0),
            q,
            false,
            limit,
        )
        .expect("reversed");
        let rev_pos = f64::from(
            rev_res
                .positions
                .iter()
                .find(|(p, _)| p.is_empty())
                .unwrap()
                .1,
        );
        assert_eq!(rev_pos, 339.0);

        let (_, off_pos, off_ext, off_max) =
            anchored_horizontal_position_for_sibling(&rev_handles, 339.0, Some(1039.0), limit)
                .expect("off");
        assert_eq!(off_pos, 339);
        assert_eq!(off_ext, 700.0);
        assert_eq!(off_max, 1039.0);
    }
}
