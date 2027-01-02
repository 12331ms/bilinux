//! Pure logic for the home feed: batch-loading state machine, bvid dedup,
//! view-count and duration formatting. No GTK types here.

use std::collections::HashSet;

use bili_api::{
    CompactKind, DynAuthor, DynBody, DynContent, DynForward, DynPic, DynamicsEntry, DynamicsPage,
    FeedItem, MediaKind,
};

/// Minimum home-feed `ps` (also the 1–4 column request size).
pub const FEED_PAGE_SIZE: u32 = 12;

/// Hard cap of the rcmd `ps` query parameter. Measured 2026-10-29:
/// `ps=30` returns 30 raw items, `ps=31` is API `-400`. See
/// `research/threshold-summary.md`.
pub const FEED_PS_CAP: u32 = 30;

/// Historical card `width_request` in logical pixels (before the card grids
/// cleared libadwaita's `gridview > child` padding); [`FEED_CELL_WIDTH`] is
/// derived from it so every column count stays as it was.
pub const FEED_CARD_MIN_WIDTH: i32 = 290;

/// Extra width GridView adds per cell beyond `width_request`: libadwaita's
/// `gridview > child { padding: 3px }` (measured 2026-10-29; see
/// threshold-summary). Feed grids (`bilinux-feed-grid`) clear it.
pub const GRID_CELL_EXTRA: i32 = 6;

/// GridView cell width shared by every card grid, in logical pixels. Card
/// grids (`bilinux-feed-grid`: feed, users, dynamics) clear the child
/// padding and give the card this whole width as its `width_request`, so
/// the column count is min(setting, ⌊available / this⌋), at least 1.
pub const FEED_CELL_WIDTH: i32 = FEED_CARD_MIN_WIDTH + GRID_CELL_EXTRA;

/// GridView cell width for 3:4 portrait PGC poster cards, in logical pixels.
pub const PGC_CELL_WIDTH: i32 = 216;

const _: () = assert!(FEED_CELL_WIDTH == 296);

/// Margin around a feed card's visible surface, inside
/// [`FEED_CELL_WIDTH`], so the cell width and column count do not change.
/// Adjacent cards sit 24px apart. Contract: `ui/visual-system.md`.
pub const FEED_CARD_MARGIN: i32 = 12;

/// Card surface padding around cover and text (`.bilinux-media-card` is
/// frameless with zero outer padding).
pub const FEED_CARD_PADDING: i32 = 0;

/// Narrowest real cover allocation: feed-card floor minus margins and
/// padding. Narrower snapshot reports are transient, not a real card width.
pub const FEED_COVER_MIN_WIDTH: i32 =
    FEED_CELL_WIDTH - 2 * FEED_CARD_MARGIN - 2 * FEED_CARD_PADDING;

const _: () = assert!(FEED_COVER_MIN_WIDTH == 272);

/// Cover URL size used when a caller has no real allocation. Distinct
/// from [`FEED_CELL_WIDTH`]: a 296-wide card *is* allocated and
/// must still request a cover.
pub const FALLBACK_COVER_WIDTH: i32 = 400;

const _: () = assert!(FEED_CELL_WIDTH < FALLBACK_COVER_WIDTH);

/// GridView start/end margin so cards do not touch the window edge.
pub const GRID_MARGIN: i32 = 28;

/// Maximum cell width of one dynamics card column across all column counts
/// (480 px visible card + [`FEED_CARD_MARGIN`] on both sides).
pub const DYN_SINGLE_COL_CELL: i32 = 480 + 2 * FEED_CARD_MARGIN;

const _: () = assert!(DYN_SINGLE_COL_CELL == 504);

/// Single-column `adw::ClampScrollable` maximum, including the grid margins.
pub const DYNAMICS_CLAMP_MAX: i32 = DYN_SINGLE_COL_CELL + 2 * GRID_MARGIN;

const _: () = assert!(DYNAMICS_CLAMP_MAX == 560);

/// Minimum comfortable column width for the dynamics masonry view before
/// auto-downgrading column count on narrower viewports.
pub const DYN_MASONRY_MIN_COL_WIDTH: i32 = 360;

/// Actual column-width threshold below which `DynCard` switches to compact
/// narrow padding and compact-strip layout.
pub const DYN_CARD_NARROW_THRESHOLD: i32 = 460;

/// `adw::ClampScrollable` / `adw::Clamp` `maximum_size` for dynamics views at
/// `columns` (clamped to `1..=3`), keeping every card at most single-column
/// width and centering the column group on wide displays.
pub const fn dyn_clamp_max(columns: u8) -> i32 {
    let c = if columns < 1 {
        1
    } else if columns > 3 {
        3
    } else {
        columns as i32
    };
    c * DYN_SINGLE_COL_CELL + 2 * GRID_MARGIN
}

const _: () = assert!(dyn_clamp_max(1) == 560);
const _: () = assert!(dyn_clamp_max(2) == 1064);
const _: () = assert!(dyn_clamp_max(3) == 1568);

/// Side-rail thickness used to estimate grid width from the window
/// (measured 2026-10-29 on the left rail; top/bottom add 0).
pub const RAIL_SIDE_THICKNESS: i32 = 91;

/// Consecutive empty batches (a fully filtered or all-duplicate rcmd page)
/// after which the feed is treated as exhausted. One empty page is routine,
/// but an unbounded chain would keep requesting at a real end or on API
/// anomalies.
const MAX_EMPTY_BATCHES: u32 = 3;

/// User travel toward the bottom (observed while `upper` is unchanged) that
/// re-arms a cooled-down scroll trigger. It sits far above scrollbar-drag
/// hand jitter (±2 px net displacement between events) and below the travel
/// a wheel user can still cover in the tightest case: a minimum-height
/// batch (at least 3 rows even at the 6-column cap, height > 250 px; see
/// [`batch_size`]) landing on a position parked at the bottom clamp, whose
/// two landing-swallowed events eat two wheel steps (~100 px each, measured
/// on GTK 4.24), leaving hundreds of px before the new clamp — 250 keeps
/// headroom so wheeling on re-arms instead of stalling until a full page
/// is scrolled back up.
const SCROLL_REARM_TRAVEL: f64 = 250.0;

/// Tolerance for "the value sits on the bottom clamp" (`upper - page`):
/// covers float noise in the adjustment and near-clamp hand jitter. That
/// jitter counting as a re-arm is safe: the clamp path only exists for
/// short content, and the next append adds a full card row (more than
/// [`SCROLL_REARM_TRAVEL`], see that constant), closing the path again.
const SCROLL_CLAMP_EPSILON: f64 = 1.0;
/// Smaller `upper` changes come from variable-height row measurements rather
/// than batch appends; ignore them so scroll travel keeps accumulating.
const UPPER_SETTLE_DELTA: f64 = 64.0;

/// Identifies one in-flight batch so a `reset()` during flight can discard
/// the late answer (stale items must not land in the fresh list).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoadTicket {
    pub generation: u32,
    pub fresh_idx: u32,
}

/// Feed batch state. One request may be in flight at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedPhase {
    /// No request in flight.
    Idle,
    /// A request for [`FeedModel::fresh_idx`] is in flight.
    Loading,
    /// The last request failed; an empty view offers a retry.
    Failed,
}

/// Scroll/loader state machine for the home grid.
///
/// The page owns the widgets; this struct owns every decision (when to send
/// a request, which items are new, what to show while empty), so the rules
/// are testable without a main loop.
#[derive(Debug)]
pub struct FeedModel {
    phase: FeedPhase,
    fresh_idx: u32,
    generation: u32,
    seen: HashSet<String>,
    empty_batches: u32,
    /// The source said there is nothing after the last batch (one-shot
    /// lists, `no_more`): see [`FeedModel::finish`].
    finished: bool,
    scroll: ScrollTrigger,
}

impl Default for FeedModel {
    fn default() -> Self {
        Self::new()
    }
}

impl FeedModel {
    pub fn new() -> Self {
        Self {
            phase: FeedPhase::Idle,
            fresh_idx: 1,
            generation: 0,
            seen: HashSet::new(),
            empty_batches: 0,
            finished: false,
            scroll: ScrollTrigger::new(),
        }
    }

    /// Begin loading the next batch. Returns the ticket to hand back on
    /// completion, or `None` while a request is already in flight (callers
    /// must not send a second one).
    pub fn begin_load(&mut self) -> Option<LoadTicket> {
        if self.phase == FeedPhase::Loading || self.finished {
            return None;
        }
        self.phase = FeedPhase::Loading;
        Some(LoadTicket {
            generation: self.generation,
            fresh_idx: self.fresh_idx,
        })
    }

    pub fn is_loading(&self) -> bool {
        self.phase == FeedPhase::Loading
    }

    /// Merge a successful batch: dedup by bvid, advance `fresh_idx`, return
    /// the items to append (in order). `None` means a `reset()` happened
    /// while the request was in flight and the batch is stale.
    pub fn loaded<I: IntoIterator<Item = FeedItem>>(
        &mut self,
        ticket: LoadTicket,
        items: I,
    ) -> Option<Vec<FeedItem>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = FeedPhase::Idle;
        self.fresh_idx = self.fresh_idx.saturating_add(1);
        let mut fresh = Vec::new();
        for item in items {
            if self.seen.insert(item.bvid.clone()) {
                fresh.push(item);
            }
        }
        if fresh.is_empty() {
            self.empty_batches = self.empty_batches.saturating_add(1);
        } else {
            self.empty_batches = 0;
        }
        Some(fresh)
    }

    /// Mark the in-flight request failed. Loading may start again. Returns
    /// `false` for a stale ticket.
    pub fn failed(&mut self, ticket: LoadTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = FeedPhase::Failed;
        true
    }

    /// Full refresh: forget every seen bvid, restart from `fresh_idx=1`, and
    /// invalidate any in-flight ticket.
    pub fn reset(&mut self) {
        self.phase = FeedPhase::Idle;
        self.fresh_idx = 1;
        self.generation = self.generation.wrapping_add(1);
        self.seen.clear();
        self.empty_batches = 0;
        self.finished = false;
        self.scroll = ScrollTrigger::new();
    }

    /// Mark the list complete after a landed batch: a one-shot list (the
    /// whole list in one response) or a source reporting no next page.
    /// No further batch is requested until [`Self::reset`].
    pub fn finish(&mut self) {
        self.finished = true;
    }

    /// Near-bottom scroll trigger with hysteresis (see [`ScrollTrigger`]).
    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    /// Whether an unfilled viewport may request the next batch: false
    /// while a request is in flight, after [`MAX_EMPTY_BATCHES`]
    /// consecutive batches appended nothing, or after [`Self::finish`].
    pub fn can_autofill(&self) -> bool {
        self.phase != FeedPhase::Loading && !self.end()
    }

    /// Removing placeholders after a failure can clamp the viewport to
    /// the new end. Ignore that clamp, but keep normal scroll retries
    /// available once the user moves away from it.
    pub fn can_auto_page_recommendations(&self, remaining: f64) -> bool {
        self.can_autofill() && (self.phase != FeedPhase::Failed || remaining > SCROLL_CLAMP_EPSILON)
    }

    /// No new rows means no adjustment signal. Only bridge empty pages
    /// close to the end, and respect the normal empty streak limit.
    pub fn should_skip_empty_page(&self, upper: f64, value: f64, page: f64) -> bool {
        self.empty_batches > 0
            && self.can_autofill()
            && (self.seen.is_empty() || (page > 0.0 && near_bottom(upper, value, page)))
    }

    /// Whether the feed is exhausted ([`MAX_EMPTY_BATCHES`] consecutive
    /// empty batches, or [`Self::finish`]): callers re-entering the mode must show the empty
    /// end state, not a loading page `begin_load` would never replace.
    pub fn end(&self) -> bool {
        self.finished || self.empty_batches >= MAX_EMPTY_BATCHES
    }
}

/// Scroll position test for loading the next batch: the remaining distance
/// above the bottom is less than one viewport height.
pub fn near_bottom(upper: f64, value: f64, page: f64) -> bool {
    upper - (value + page) < page
}

/// Hysteresis for the near-bottom scroll trigger: triggering one batch
/// starts a cooldown, and the trigger only re-arms after the user
/// demonstrably moved — either out of the bottom zone (a full viewport
/// above the end), toward the bottom by [`SCROLL_REARM_TRAVEL`] while the
/// content height stood still, or — when the content's whole scrollable
/// travel is shorter than that re-arm distance — onto the bottom clamp
/// (short first batches would otherwise deadlock the feed: the travel
/// rule is physically unreachable and the zone never exits).
///
/// Why: while the scrollbar thumb is held, the adjustment anchors `value`
/// to the thumb's position, so every appended batch grows `upper` and drags
/// `value` along — near-bottom never lifts and batches stream with zero
/// user input (measured: 15 batches in 4 s). That re-anchoring shows up as
/// one or two events right after `upper` changes (the transient
/// `(new upper, old value)` pair, then the anchored value jump), so those
/// events only re-baseline: their motion is content-driven, not user
/// travel. Wheel steps land between content changes and do count.
#[derive(Debug)]
pub struct ScrollTrigger {
    armed: bool,
    /// Whether the first observation already established a baseline.
    primed: bool,
    /// `(upper, value)` the user's downward travel is measured from; reset
    /// on content changes and at cooldown entry.
    base_upper: f64,
    base_value: f64,
    /// `upper` changed since the previous event; the next event carries the
    /// re-anchoring jump and must not count as user travel.
    after_append: bool,
    lookahead_pages: f64,
}

impl Default for ScrollTrigger {
    fn default() -> Self {
        Self::new()
    }
}

impl ScrollTrigger {
    pub fn new() -> Self {
        Self::with_lookahead(1.0)
    }

    pub fn with_lookahead(pages: f64) -> Self {
        Self {
            armed: true,
            primed: false,
            base_upper: 0.0,
            base_value: 0.0,
            after_append: false,
            lookahead_pages: pages.max(1.0),
        }
    }

    /// Feed one `value-changed` observation; returns `true` when this event
    /// should load the next batch.
    pub fn on_scroll(&mut self, upper: f64, value: f64, page: f64) -> bool {
        if !self.primed {
            self.primed = true;
            self.base_upper = upper;
            self.base_value = value;
        } else if upper != self.base_upper {
            if (upper - self.base_upper).abs() < UPPER_SETTLE_DELTA {
                self.base_upper = upper;
            } else {
                // Content grew. `(new upper, old value)` never matches a real
                // scroll position while the thumb is held, so re-baseline and
                // decide nothing until the height is observed stable.
                self.base_upper = upper;
                self.base_value = value;
                self.after_append = true;
                return false;
            }
        } else if std::mem::take(&mut self.after_append) {
            // First observation after the append: any value jump it carries
            // is the thumb re-anchoring, not user travel. Re-baseline and
            // allow only the releases below — the anchored position may
            // genuinely sit above the bottom zone now, or on the clamp of
            // still-short content.
            self.base_value = value;
            if !self.armed && self.rearm_due(upper, value, page) {
                self.armed = true;
            }
            return false;
        }
        if !self.armed && self.rearm_due(upper, value, page) {
            self.armed = true;
        }
        if self.armed && upper - (value + page) < page * self.lookahead_pages {
            self.armed = false;
            self.base_value = value;
            return true;
        }
        false
    }

    /// Full re-arm rules: out of the bottom zone (a full viewport above
    /// the end), the re-arm travel covered on stable content, or — only
    /// when the whole scrollable travel (`upper - page`) is shorter than
    /// that distance — the bottom clamp reached, which is deliberate
    /// travel no matter how small. The clamp path is gated to short
    /// content because with long content the thumb-held hold-at-bottom
    /// storm also parks the anchored value on the clamp; letting it re-arm
    /// there would resume the storm (the 10-24 regression the travel rule
    /// exists to prevent).
    fn rearm_due(&self, upper: f64, value: f64, page: f64) -> bool {
        if upper - (value + page) >= page * self.lookahead_pages
            || value - self.base_value >= SCROLL_REARM_TRAVEL
        {
            return true;
        }
        let clamp = upper - page;
        clamp < SCROLL_REARM_TRAVEL && value >= clamp - SCROLL_CLAMP_EPSILON
    }
}

/// Whether the content is too short to scroll at all, so appending must be
/// triggered without a scroll event.
pub fn content_shorter_than_viewport(upper: f64, page: f64) -> bool {
    page > 0.0 && upper <= page
}

/// Consecutive batches that produce no new entries (every entry dropped as
/// unsupported — live rcmd, pgc, courses… — or duplicated) after which the
/// dynamics feed is treated as exhausted, so such a follow list cannot
/// storm the endpoint with follow-up requests.
pub const MAX_FILTERED_BATCHES: u32 = 5;

/// Identifies one in-flight dynamics batch so a `reset()` during flight can
/// discard the late answer. `offset` is the cursor the request was sent
/// with (`None` = first page).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynTicket {
    pub generation: u32,
    pub offset: Option<String>,
}

/// Dynamics batch state. One request may be in flight at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DynPhase {
    /// No request in flight.
    Idle,
    /// A request for the cursor in [`DynamicsModel::next_offset`] is in
    /// flight.
    Loading,
    /// The last request failed; an empty view offers a retry.
    Failed,
}

/// Cursor-based loader state machine for the dynamics grid. Mirrors
/// [`FeedModel`] with three differences: pagination is an opaque offset
/// cursor instead of a counter, the end is the server's `has_more == false`
/// (plus the filtered-batch cap), and dedup keys mix two id spaces (bvid
/// for videos, dynamic id for every other post).
#[derive(Debug)]
pub struct DynamicsModel {
    phase: DynPhase,
    /// Cursor for the next request; `None` = first page. Kept even after
    /// `end` so a manual retry re-requests the same boundary.
    next_offset: Option<String>,
    /// No more pages (`has_more == false`, or the filtered-batch cap hit).
    end: bool,
    generation: u32,
    seen: HashSet<String>,
    filtered_batches: u32,
    scroll: ScrollTrigger,
}

impl Default for DynamicsModel {
    fn default() -> Self {
        Self::new()
    }
}

impl DynamicsModel {
    pub fn new() -> Self {
        Self {
            phase: DynPhase::Idle,
            next_offset: None,
            end: false,
            generation: 0,
            seen: HashSet::new(),
            filtered_batches: 0,
            scroll: ScrollTrigger::new(),
        }
    }

    /// Begin loading the next page. Returns the ticket to hand back on
    /// completion, or `None` while a request is in flight or after the end
    /// was reached (callers must not send another one).
    pub fn begin_load(&mut self) -> Option<DynTicket> {
        if self.phase == DynPhase::Loading || self.end {
            return None;
        }
        self.phase = DynPhase::Loading;
        Some(DynTicket {
            generation: self.generation,
            offset: self.next_offset.clone(),
        })
    }

    /// Merge a page: dedup entries (videos by bvid, every other post by
    /// dynamic id, prefixed so the two id spaces cannot collide), advance the
    /// cursor, return the entries to append (in order). `None` means a
    /// `reset()` happened while the request was in flight and the page is
    /// stale. The 4101132 "no data" code arrives here as an empty page
    /// with `has_more == false`, which is simply the end.
    pub fn loaded(&mut self, ticket: DynTicket, page: DynamicsPage) -> Option<Vec<DynamicsEntry>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = DynPhase::Idle;
        self.end = !page.has_more || page.next_offset.is_none();
        self.next_offset = page.next_offset;
        let mut fresh = Vec::new();
        for entry in page.entries {
            let key = match &entry.content.body {
                DynBody::Video(video) => format!("v:{}", video.item.bvid),
                _ => format!("t:{}", entry.dyn_id),
            };
            if self.seen.insert(key) {
                fresh.push(entry);
            }
        }
        if fresh.is_empty() {
            self.filtered_batches = self.filtered_batches.saturating_add(1);
            if self.filtered_batches >= MAX_FILTERED_BATCHES {
                self.end = true;
            }
        } else {
            self.filtered_batches = 0;
        }
        Some(fresh)
    }

    /// Mark the in-flight request failed. Loading may start again. Returns
    /// `false` for a stale ticket.
    pub fn failed(&mut self, ticket: DynTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = DynPhase::Failed;
        true
    }

    /// Mode switch / refresh: forget every seen entry, restart from the
    /// first page, and invalidate any in-flight ticket.
    pub fn reset(&mut self) {
        self.phase = DynPhase::Idle;
        self.next_offset = None;
        self.end = false;
        self.generation = self.generation.wrapping_add(1);
        self.seen.clear();
        self.filtered_batches = 0;
        self.scroll = ScrollTrigger::new();
    }

    /// Near-bottom scroll trigger with hysteresis (see [`ScrollTrigger`]).
    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    /// Whether an unfilled viewport may request the next page: false while
    /// a request is in flight or after the end was reached.
    pub fn can_autofill(&self) -> bool {
        !self.end && self.phase != DynPhase::Loading
    }

    pub fn is_loading(&self) -> bool {
        self.phase == DynPhase::Loading
    }

    pub fn end(&self) -> bool {
        self.end
    }
}

/// `70.5万` style view counts: plain below 1万, one decimal in 万, one
/// decimal in 亿, trailing `.0` dropped.
pub fn format_views(view: u64) -> String {
    if view < 10_000 {
        return view.to_string();
    }
    if view < 100_000_000 {
        return format!("{}万", one_decimal(view as f64 / 1e4));
    }
    format!("{}亿", one_decimal(view as f64 / 1e8))
}

fn one_decimal(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").unwrap_or(&s).to_owned()
}

/// `m:ss` under an hour, `h:mm:ss` above it.
pub fn format_duration(total_secs: u32) -> String {
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// Items to request for one home-feed batch: three rows at the configured
/// column count, never below [`FEED_PAGE_SIZE`] and never above
/// [`FEED_PS_CAP`]. Keeps each append taller than [`SCROLL_REARM_TRAVEL`].
pub fn batch_size(feed_columns: u8) -> u32 {
    (u32::from(feed_columns) * 3).clamp(FEED_PAGE_SIZE, FEED_PS_CAP)
}

/// How many [`FEED_CELL_WIDTH`] cells fit in `grid_width` logical pixels
/// (feed and dynamics grids alike). At least 1.
pub fn max_columns_for_grid_width(grid_width: i32) -> u32 {
    u32::try_from((grid_width.max(0) / FEED_CELL_WIDTH).max(1)).unwrap_or(1)
}

/// Estimate the home GridView's content width from the window: subtract
/// the side rail (if any) and the left+right [`GRID_MARGIN`].
pub fn estimate_grid_width(window_width: i32, side_rail: bool) -> i32 {
    let rail = if side_rail { RAIL_SIDE_THICKNESS } else { 0 };
    (window_width - rail - GRID_MARGIN * 2).max(0)
}

/// Cover request size bucket for a 16:9 card: snapped to warm Bilibili CDN
/// dimensions so textures stay sharp on HiDPI displays and share LRU keys.
pub fn cover_size(logical_w: i32, scale: f64) -> (u32, u32) {
    let phys = (f64::from(logical_w.max(1)) * scale.max(1.0)).ceil() as u32;
    // Stay within 2x of the physical width for ordinary cards. Past
    // that point GTK can switch to softer mip levels even at rest.
    if phys < 240 {
        (320, 180)
    } else if phys < 336 {
        (480, 270)
    } else if phys <= 480 {
        (672, 378)
    } else if phys <= 720 {
        (960, 540)
    } else {
        (1280, 720)
    }
}

/// Poster request size bucket `(w, h)` for a 3:4 portrait PGC poster, snapped
/// to warm Bilibili CDN dimensions for sharpness and cache sharing.
pub fn poster_size(logical_w: i32, scale: f64) -> (u32, u32) {
    let phys = (f64::from(logical_w.max(1)) * scale.max(1.0)).ceil() as u32;
    if phys < 180 {
        (240, 320)
    } else if phys <= 240 {
        (360, 480)
    } else if phys <= 360 {
        (480, 640)
    } else if phys <= 540 {
        (720, 960)
    } else {
        (960, 1280)
    }
}

/// Gap between dynamics-feed picture cells (logical px).
pub const FEED_PICS_SPACING: i32 = 4;
/// Maximum width for one dynamics-feed picture.
pub const FEED_PICS_SINGLE_MAX_WIDTH: i32 = 320;
/// Maximum width for a two-column picture grid.
pub const FEED_PICS_TWO_COL_MAX_WIDTH: i32 = 400;
/// Width used to measure a picture grid before its first allocation.
pub const FEED_PICS_FALLBACK_WIDTH: i32 = 594;
/// Single pictures taller than this many widths are cropped from the top
/// and badged「长图」.
pub const FEED_PICS_LONG_RATIO: f64 = 2.6;

/// One picture cell, relative to the grid's top-left corner (logical px).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// Layout of a dynamics-feed picture grid.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GridGeometry {
    pub cells: Vec<CellRect>,
    /// Bounding box of all cells (the grid is start-aligned, so this can be
    /// narrower than the available width).
    pub width: i32,
    pub height: i32,
    /// Single picture taller than [`FEED_PICS_LONG_RATIO`] widths.
    pub long_image: bool,
}

/// Dynamics picture-grid rules for `n` pictures in `avail_w` logical px;
/// `first` is the first picture's original pixel size (0 when unknown).
pub fn feed_grid_geometry(n: usize, first: (u32, u32), avail_w: i32) -> GridGeometry {
    if n == 0 || avail_w <= 0 {
        return GridGeometry::default();
    }
    match n {
        1 => single_geometry(first, avail_w.min(FEED_PICS_SINGLE_MAX_WIDTH)),
        2 | 4 => {
            let width = avail_w.min(FEED_PICS_TWO_COL_MAX_WIDTH);
            square_geometry(n, 2, ((width - FEED_PICS_SPACING) / 2).max(1))
        }
        _ => square_geometry(n, 3, ((avail_w - 2 * FEED_PICS_SPACING) / 3).max(1)),
    }
}

fn single_geometry((pw, ph): (u32, u32), max_w: i32) -> GridGeometry {
    let known = pw > 0 && ph > 0;
    let (w, h) = if known {
        (f64::from(pw), f64::from(ph))
    } else {
        (1.0, 1.0)
    };
    let tall = h / w;
    let base = if known && tall >= 1.5 {
        (f64::from(max_w) * 0.75).round()
    } else {
        f64::from(max_w)
    };
    let width = if known { base.min(w) } else { base };
    let cw = (width.floor() as i32).max(1);
    let ch = ((f64::from(cw) * tall.min(FEED_PICS_LONG_RATIO)).round() as i32).max(1);
    GridGeometry {
        cells: vec![CellRect {
            x: 0,
            y: 0,
            w: cw,
            h: ch,
        }],
        width: cw,
        height: ch,
        long_image: known && tall > FEED_PICS_LONG_RATIO,
    }
}

fn square_geometry(n: usize, cols: usize, side: i32) -> GridGeometry {
    let step = side + FEED_PICS_SPACING;
    let cells = (0..n)
        .map(|i| CellRect {
            x: (i % cols) as i32 * step,
            y: (i / cols) as i32 * step,
            w: side,
            h: side,
        })
        .collect();
    let used_cols = cols.min(n) as i32;
    let rows = n.div_ceil(cols) as i32;
    GridGeometry {
        cells,
        width: used_cols * step - FEED_PICS_SPACING,
        height: rows * step - FEED_PICS_SPACING,
        long_image: false,
    }
}

/// What activating a dynamics card does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DynAction {
    /// Play the video (bvid).
    Play(String),
    /// Open the picture / text detail page (dynamic id).
    Detail(String),
    /// Open the article reader (opus id = the dynamic's id).
    Article(String),
    /// Open any input `vod::prepare_input_on` takes: a live room URL or an
    /// `av` id (ugc-season episode).
    Open(String),
    /// Open a PGC season or episode via `vod::prepare_pgc_on`.
    Pgc(bili_api::PgcId),
    /// Open a favourite folder's contents page.
    Fav {
        media_id: i64,
        title: String,
    },
    Toast(&'static str),
}

/// Card activation: videos play, picture / text posts open the detail page,
/// articles open the reader, live rooms open the live page, ugc-season
/// updates play the episode, medialists open the folder; pgc, courses,
/// music and common shares toast. A forward opens its own detail page; its
/// original is reached through [`entry_orig_action`].
pub fn dyn_action(entry: &DynamicsEntry) -> DynAction {
    match &entry.content.body {
        DynBody::Forward(_) => DynAction::Detail(entry.dyn_id.clone()),
        _ => content_action(&entry.dyn_id, &entry.content),
    }
}

/// Activating a forward's original block: the original's own card rule;
/// `None` for an unavailable original (the block does not respond).
pub fn orig_action(forward: &DynForward) -> Option<DynAction> {
    match forward {
        DynForward::Orig {
            dyn_id, content, ..
        } => Some(content_action(dyn_id, content)),
        DynForward::Unavailable { .. } => None,
    }
}

/// [`orig_action`] of a card's forwarded original; `None` when the card is
/// not a forward.
pub fn entry_orig_action(entry: &DynamicsEntry) -> Option<DynAction> {
    match &entry.content.body {
        DynBody::Forward(forward) => orig_action(forward),
        _ => None,
    }
}

fn content_action(dyn_id: &str, content: &DynContent) -> DynAction {
    match &content.body {
        DynBody::Video(video) => DynAction::Play(video.item.bvid.clone()),
        DynBody::Live(live) => {
            DynAction::Open(format!("https://live.bilibili.com/{}", live.room_id))
        }
        DynBody::Media(media) => match media.kind {
            MediaKind::UgcSeason { aid } => DynAction::Open(format!("av{aid}")),
            MediaKind::Pgc { target } => DynAction::Pgc(target),
        },
        DynBody::Compact(compact) => match compact.kind {
            CompactKind::Medialist { id } => DynAction::Fav {
                media_id: id,
                title: compact.title.clone(),
            },
            CompactKind::Courses => DynAction::Toast("暂不支持查看课程"),
            CompactKind::Music => DynAction::Toast("暂不支持播放音频"),
            CompactKind::Common => DynAction::Toast("暂不支持查看此内容"),
        },
        _ if content.article => DynAction::Article(dyn_id.to_owned()),
        _ => DynAction::Detail(dyn_id.to_owned()),
    }
}

/// Pictures of a card's top-level content (`nested == false`) or of its
/// forwarded original (`nested == true`); empty when there are none.
pub fn dyn_pics_of(entry: &DynamicsEntry, nested: bool) -> &[DynPic] {
    let content = if nested {
        match &entry.content.body {
            DynBody::Forward(forward) => match forward.as_ref() {
                DynForward::Orig { content, .. } => content,
                DynForward::Unavailable { .. } => return &[],
            },
            _ => return &[],
        }
    } else {
        &entry.content
    };
    match &content.body {
        DynBody::Pics(pics) => pics,
        _ => &[],
    }
}

/// One count of the card's stat row: 万 / 亿 shortened, `label` for zero.
pub fn stat_text(count: u64, label: &str) -> String {
    if count == 0 {
        label.to_owned()
    } else {
        format_views(count)
    }
}

/// Author second line: "time · action". The server's `pub_time` wins;
/// otherwise `pub_ts` is formatted relative to `now` (unix seconds, local
/// time `utc_offset` seconds east of UTC). An empty part drops the
/// separator.
pub fn dyn_time_line(author: &DynAuthor, now: i64, utc_offset: i64) -> String {
    let time = match author.pub_time.trim() {
        "" => format_relative_time(author.pub_ts, now, utc_offset),
        t => t.to_owned(),
    };
    let action = author.pub_action.trim();
    match (time.is_empty(), action.is_empty()) {
        (_, true) => time,
        (true, false) => action.to_owned(),
        (false, false) => format!("{time} · {action}"),
    }
}

/// PiliPlus feed time: 刚刚 / N分钟前 / N小时前 / 昨天 HH:mm / N天前 (< 4) /
/// `MM-dd` this year / `yyyy-MM-dd`. Empty for `ts <= 0`.
pub fn format_relative_time(ts: i64, now: i64, utc_offset: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    let diff = now - ts;
    if diff < 60 {
        return "刚刚".to_owned();
    }
    if diff < 3600 {
        return format!("{}分钟前", diff / 60);
    }
    if diff < 86_400 {
        return format!("{}小时前", diff / 3600);
    }
    let local_ts = ts + utc_offset;
    let day_ts = local_ts.div_euclid(86_400);
    let day_now = (now + utc_offset).div_euclid(86_400);
    let days = day_now - day_ts;
    if days == 1 {
        let secs = local_ts.rem_euclid(86_400);
        return format!("昨天 {:02}:{:02}", secs / 3600, (secs % 3600) / 60);
    }
    if days < 4 {
        return format!("{days}天前");
    }
    let (y, m, d) = civil_from_days(day_ts);
    let (y_now, _, _) = civil_from_days(day_now);
    if y == y_now {
        format!("{m:02}-{d:02}")
    } else {
        format!("{y}-{m:02}-{d:02}")
    }
}

/// Feed-card publish time (stats row): 刚刚 (< 1 min, or in the future) /
/// N分钟前 / N小时前 (< 24 h) / 昨天 (previous local calendar day) / `MM-DD`
/// this year / `YYYY-MM-DD`. `utc_offset` is seconds east of UTC at `now`.
/// `None` for `ts <= 0` (missing). Computed only at bind / settings change;
/// never refreshed by a timer.
pub fn format_card_pubdate(ts: i64, now: i64, utc_offset: i64) -> Option<String> {
    if ts <= 0 {
        return None;
    }
    let diff = now - ts;
    if diff < 60 {
        return Some("刚刚".to_owned());
    }
    if diff < 3600 {
        return Some(format!("{}分钟前", diff / 60));
    }
    if diff < 86_400 {
        return Some(format!("{}小时前", diff / 3600));
    }
    let day_ts = (ts + utc_offset).div_euclid(86_400);
    let day_now = (now + utc_offset).div_euclid(86_400);
    if day_now - day_ts == 1 {
        return Some("昨天".to_owned());
    }
    let (y, m, d) = civil_from_days(day_ts);
    let (y_now, _, _) = civil_from_days(day_now);
    Some(if y == y_now {
        format!("{m:02}-{d:02}")
    } else {
        format!("{y}-{m:02}-{d:02}")
    })
}

/// Proleptic Gregorian date of a day count since 1970-01-01 (H. Hinnant's
/// `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(bvid: &str) -> FeedItem {
        FeedItem {
            bvid: bvid.to_owned(),
            cid: 1,
            title: String::new(),
            owner_name: String::new(),
            owner_mid: 0,
            cover: String::new(),
            duration: 0,
            view: 0,
            danmaku: None,
            like: None,
            pubdate: 0,
            rank: None,
            dislike: None,
        }
    }

    /// Unix seconds of a local wall-clock time at UTC+8.
    fn cst(y: i64, m: u32, d: u32, h: i64, min: i64) -> i64 {
        // days_from_civil (Hinnant), inverse of civil_from_days.
        let y = if m <= 2 { y - 1 } else { y };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let mp = i64::from((m + 9) % 12);
        let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        let days = era * 146_097 + doe - 719_468;
        days * 86_400 + h * 3600 + min * 60 - CST
    }

    #[test]
    fn card_pubdate_minutes_and_hours() {
        assert_eq!(
            cst(2026, 11, 7, 12, 0),
            NOW,
            "helper matches the known instant"
        );
        let now = cst(2026, 11, 15, 12, 0);
        assert_eq!(format_card_pubdate(0, now, CST), None);
        assert_eq!(format_card_pubdate(-5, now, CST), None);
        assert_eq!(format_card_pubdate(now, now, CST).as_deref(), Some("刚刚"));
        assert_eq!(
            format_card_pubdate(now - 59, now, CST).as_deref(),
            Some("刚刚")
        );
        assert_eq!(
            format_card_pubdate(now + 600, now, CST).as_deref(),
            Some("刚刚")
        );
        assert_eq!(
            format_card_pubdate(now - 60, now, CST).as_deref(),
            Some("1分钟前")
        );
        assert_eq!(
            format_card_pubdate(now - 3599, now, CST).as_deref(),
            Some("59分钟前")
        );
        assert_eq!(
            format_card_pubdate(now - 3600, now, CST).as_deref(),
            Some("1小时前")
        );
        assert_eq!(
            format_card_pubdate(now - 86_399, now, CST).as_deref(),
            Some("23小时前")
        );
    }

    #[test]
    fn card_pubdate_yesterday_is_the_calendar_day() {
        // 00:30 now; 23:00 the previous local day is under 24 h → hours.
        let now = cst(2026, 11, 15, 0, 30);
        assert_eq!(
            format_card_pubdate(cst(2026, 11, 14, 23, 0), now, CST).as_deref(),
            Some("1小时前")
        );
        // ≥ 24 h but still the previous calendar day: 23:00 now, 22:00 yesterday.
        let now = cst(2026, 11, 15, 23, 0);
        assert_eq!(
            format_card_pubdate(cst(2026, 11, 14, 22, 0), now, CST).as_deref(),
            Some("昨天")
        );
        // ≥ 24 h, two calendar days back → date.
        let now = cst(2026, 11, 15, 0, 30);
        assert_eq!(
            format_card_pubdate(cst(2026, 11, 13, 23, 59), now, CST).as_deref(),
            Some("11-13")
        );
        // Same instant in UTC would be another day; the offset decides.
        let now = cst(2026, 11, 15, 7, 0);
        assert_eq!(
            format_card_pubdate(cst(2026, 11, 14, 1, 0), now, CST).as_deref(),
            Some("昨天")
        );
    }

    #[test]
    fn card_pubdate_same_year_and_year_rollover() {
        let now = cst(2026, 11, 15, 12, 0);
        assert_eq!(
            format_card_pubdate(cst(2026, 1, 1, 0, 0), now, CST).as_deref(),
            Some("01-01")
        );
        assert_eq!(
            format_card_pubdate(cst(2025, 12, 31, 23, 59), now, CST).as_deref(),
            Some("2025-12-31")
        );
        // New Year's Day: last night is 昨天, earlier days carry the year.
        let now = cst(2027, 1, 1, 23, 30);
        assert_eq!(
            format_card_pubdate(cst(2026, 12, 31, 20, 0), now, CST).as_deref(),
            Some("昨天")
        );
        assert_eq!(
            format_card_pubdate(cst(2026, 12, 30, 20, 0), now, CST).as_deref(),
            Some("2026-12-30")
        );
    }

    #[test]
    fn views_below_wan_are_plain() {
        assert_eq!(format_views(0), "0");
        assert_eq!(format_views(9_999), "9999");
    }

    #[test]
    fn views_wan_one_decimal() {
        assert_eq!(format_views(10_000), "1万");
        assert_eq!(format_views(705_221), "70.5万");
        assert_eq!(format_views(12_345_678), "1234.6万");
        assert_eq!(format_views(99_999_999), "10000万");
    }

    #[test]
    fn views_yi_one_decimal() {
        assert_eq!(format_views(100_000_000), "1亿");
        assert_eq!(format_views(123_456_789), "1.2亿");
    }

    #[test]
    fn duration_formats() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(59), "0:59");
        assert_eq!(format_duration(60), "1:00");
        assert_eq!(format_duration(1595), "26:35");
        assert_eq!(format_duration(3599), "59:59");
        assert_eq!(format_duration(3600), "1:00:00");
        assert_eq!(format_duration(3671), "1:01:11");
    }

    #[test]
    fn begin_load_blocks_while_in_flight() {
        let mut m = FeedModel::new();
        assert_eq!(m.begin_load().map(|t| t.fresh_idx), Some(1));
        assert_eq!(m.begin_load(), None, "second begin must merge");
    }

    #[test]
    fn loaded_dedups_and_advances_idx() {
        let mut m = FeedModel::new();
        let t1 = m.begin_load().expect("idle");
        let batch1 = m
            .loaded(t1, [item("a"), item("b"), item("a")])
            .expect("fresh generation");
        assert_eq!(
            batch1.iter().map(|i| i.bvid.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        let t2 = m.begin_load().expect("idle");
        assert_eq!(t2.fresh_idx, 2);
        let batch2 = m
            .loaded(t2, [item("b"), item("c")])
            .expect("fresh generation");
        assert_eq!(
            batch2.iter().map(|i| i.bvid.as_str()).collect::<Vec<_>>(),
            ["c"]
        );
    }

    #[test]
    fn failed_allows_retry_and_idle_allows_next() {
        let mut m = FeedModel::new();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        assert!(
            !m.can_auto_page_recommendations(0.0),
            "removing placeholders must not retry"
        );
        assert!(m.can_auto_page_recommendations(100.0));
        // Failed clears the in-flight state: loading may start again.
        let t = m.begin_load().expect("idle after failure");
        assert!(m.loaded(t, std::iter::empty()).is_some());
        assert!(m.begin_load().is_some(), "idle after empty batch");
    }

    #[test]
    fn finish_stops_loading_until_reset() {
        let mut m = FeedModel::new();
        let t = m.begin_load().expect("idle");
        assert_eq!(
            m.loaded(t, [item("a"), item("b")]).map(|v| v.len()),
            Some(2)
        );
        m.finish();
        assert!(m.end(), "finished list is at its end");
        assert!(!m.can_autofill());
        assert!(m.begin_load().is_none(), "no batch after finish");
        m.reset();
        assert!(!m.end());
        assert!(m.can_autofill());
        let t = m.begin_load().expect("reset clears finish");
        assert_eq!(t.fresh_idx, 1);
    }

    #[test]
    fn failure_before_finish_still_retries() {
        let mut m = FeedModel::new();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        assert!(!m.end(), "a failed one-shot list is not finished");
        assert!(m.begin_load().is_some(), "retry allowed");
    }

    #[test]
    fn reset_invalidates_in_flight_ticket() {
        let mut m = FeedModel::new();
        m.begin_load();
        m.loaded(
            LoadTicket {
                generation: 0,
                fresh_idx: 1,
            },
            [item("a")],
        )
        .expect("first batch");
        let stale = m.begin_load().expect("idle");
        m.reset();
        assert!(
            m.loaded(stale, [item("z")]).is_none(),
            "stale batch dropped"
        );
        assert!(!m.failed(stale));
        // the fresh generation starts clean
        let fresh = m.begin_load().expect("idle");
        assert_eq!(fresh.fresh_idx, 1);
        let again = m.loaded(fresh, [item("a")]).expect("fresh generation");
        assert_eq!(again.len(), 1);
    }

    #[test]
    fn reset_forgets_seen_items() {
        let mut m = FeedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, [item("a")]).expect("fresh generation");
        m.reset();
        let t = m.begin_load().expect("idle");
        assert_eq!(t.fresh_idx, 1);
        let again = m.loaded(t, [item("a")]).expect("fresh generation");
        assert_eq!(again.len(), 1);
    }

    #[test]
    fn autofill_blocked_while_loading() {
        let mut m = FeedModel::new();
        let t = m.begin_load().expect("idle");
        assert!(!m.can_autofill());
        m.loaded(t, [item("a")]).expect("fresh generation");
        assert!(m.can_autofill());
    }

    #[test]
    fn empty_batch_advances_idx_and_allows_next() {
        let mut m = FeedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, [item("a")]).expect("fresh generation");
        let t = m.begin_load().expect("idle");
        m.loaded(t, std::iter::empty()).expect("fresh generation");
        let t = m.begin_load().expect("idle after empty batch");
        assert_eq!(t.fresh_idx, 3);
    }

    #[test]
    fn productive_batch_resets_empty_streak() {
        let mut m = FeedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, [item("a")]).expect("fresh generation");
        for _ in 0..2 {
            let t = m.begin_load().expect("idle");
            assert!(
                m.loaded(t, std::iter::empty())
                    .expect("fresh generation")
                    .is_empty()
            );
            assert!(m.can_autofill(), "chain continues after an empty batch");
        }
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, [item("b")]).expect("fresh generation");
        assert_eq!(fresh.len(), 1);
        // the streak restarted: two more empty batches are not enough to stop
        for _ in 0..2 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, std::iter::empty()).expect("fresh generation");
        }
        assert!(m.can_autofill());
    }

    #[test]
    fn three_consecutive_empty_batches_stop_autofill() {
        let mut m = FeedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, [item("a")]).expect("fresh generation");
        for _ in 0..3 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, std::iter::empty()).expect("fresh generation");
        }
        assert!(!m.can_autofill());
        m.reset();
        assert!(m.can_autofill(), "reset clears the empty streak");
    }

    #[test]
    fn duplicate_pages_at_the_clamp_advance_without_an_adjustment_event() {
        let mut model = FeedModel::new();
        let first = model.begin_load().unwrap();
        model.loaded(first, [item("a")]).unwrap();
        assert!(!model.should_skip_empty_page(3000.0, 2000.0, 1000.0));
        assert!(model.scroll_should_load(3000.0, 2000.0, 1000.0));
        for i in 1..=MAX_EMPTY_BATCHES {
            let ticket = model.begin_load().unwrap();
            assert_eq!(ticket.fresh_idx, i + 1);
            assert!(!model.should_skip_empty_page(3000.0, 2000.0, 1000.0));
            assert!(model.loaded(ticket, [item("a")]).unwrap().is_empty());
            assert!(!model.should_skip_empty_page(3000.0, 500.0, 1000.0));
            assert_eq!(
                model.should_skip_empty_page(3000.0, 2000.0, 1000.0),
                i < MAX_EMPTY_BATCHES
            );
        }
        let retry = model.begin_load().expect("explicit wheel retry");
        assert!(model.begin_load().is_none());
        assert_eq!(model.loaded(retry, [item("b")]).unwrap().len(), 1);
        assert!(model.can_autofill());
        assert!(!model.should_skip_empty_page(3000.0, 2000.0, 1000.0));
    }

    #[test]
    fn filtered_first_page_does_not_need_a_mapped_grid() {
        let mut model = FeedModel::new();
        let ticket = model.begin_load().unwrap();
        model.loaded(ticket, []).unwrap();
        assert!(model.should_skip_empty_page(0.0, 0.0, 0.0));
        model.reset();
        assert!(!model.should_skip_empty_page(0.0, 0.0, 0.0));
    }

    #[test]
    fn near_bottom_boundary() {
        // exactly one full viewport above the bottom: hold
        assert!(!near_bottom(2.0, 0.0, 1.0));
        // less than a viewport remains: load
        assert!(near_bottom(2.0, 0.5, 1.0));
        // more than a viewport remains: hold
        assert!(!near_bottom(3.0, 0.0, 1.0));
        assert!(!near_bottom(3.0, 0.9, 1.0));
        assert!(near_bottom(3.0, 1.1, 1.0));
        // exactly at the bottom
        assert!(near_bottom(2.0, 1.0, 1.0));
    }

    #[test]
    fn hold_at_bottom_does_not_retrigger() {
        let mut t = ScrollTrigger::new();
        let page = 1000.0;
        // drag into the bottom zone: one trigger
        assert!(t.on_scroll(3000.0, 2000.0, page));
        // batches land while the thumb is held: upper grows and the
        // anchored value follows — no retrigger
        for (upper, value) in [(3850.0, 2842.0), (4700.0, 3691.0), (5550.0, 4540.0)] {
            assert!(
                !t.on_scroll(upper, value, page),
                "anchored growth must not retrigger at ({upper}, {value})"
            );
        }
        // hand jitter on a static list (upper unchanged, +-2 px)
        assert!(!t.on_scroll(5550.0, 4542.0, page));
        assert!(!t.on_scroll(5550.0, 4540.0, page));
        assert!(!t.on_scroll(5550.0, 4541.0, page));
    }

    #[test]
    fn split_anchor_landing_does_not_retrigger() {
        // The exact shape observed on X11: a batch landing emits the
        // transient (new upper, old value) and the anchored value jump as
        // two separate events. Neither may re-arm or trigger while the
        // position stays inside the bottom zone (this leaked 2 extra
        // batches per hold before the settling handling).
        let mut t = ScrollTrigger::new();
        let page = 648.0;
        assert!(t.on_scroll(3391.0, 2600.0, page)); // rem 143: in the zone
        assert!(!t.on_scroll(4628.0, 2600.6, page)); // transient
        let anchored = 4628.0 - 648.0 - 98.0; // anchored rem stays in-zone
        assert!(!t.on_scroll(4628.0, anchored, page));
        assert!(!t.on_scroll(4628.0, anchored + 15.0, page)); // jitter
        assert!(!t.on_scroll(4628.0, anchored - 15.0, page));
    }

    #[test]
    fn anchored_above_zone_rearms_via_zone_exit() {
        // When the re-anchored position lands above the bottom zone (the
        // content outgrew the thumb ratio), the cooldown must lift so
        // scrolling down again loads the next batch.
        let mut t = ScrollTrigger::new();
        let page = 648.0;
        assert!(t.on_scroll(2333.0, 1800.0, page)); // rem -115: in the zone
        assert!(!t.on_scroll(3322.0, 1800.0, page)); // transient
        assert!(!t.on_scroll(3322.0, 1918.5, page)); // anchored rem 755: released
        assert!(t.on_scroll(3322.0, 2800.0, page)); // back into the zone
    }

    #[test]
    fn leaving_bottom_zone_rearms() {
        let mut t = ScrollTrigger::new();
        let page = 1000.0;
        assert!(t.on_scroll(3000.0, 2000.0, page));
        // wheel up more than a viewport above the end (no content change):
        // released, but not near the bottom, so no load yet
        assert!(!t.on_scroll(3000.0, 500.0, page));
        // wheel back down into the zone: loads again
        assert!(t.on_scroll(3000.0, 2100.0, page));
    }

    #[test]
    fn wheel_travel_rearms_without_leaving_zone() {
        let mut t = ScrollTrigger::new();
        let page = 1000.0;
        assert!(t.on_scroll(3000.0, 2000.0, page));
        // a short batch lands (less than a viewport): the landing events
        // are swallowed, then wheel steps accumulate as user travel
        assert!(!t.on_scroll(3600.0, 2100.0, page)); // transient
        assert!(!t.on_scroll(3600.0, 2200.0, page)); // settle + re-baseline
        assert!(!t.on_scroll(3600.0, 2300.0, page)); // travel 100
        assert!(!t.on_scroll(3600.0, 2380.0, page)); // travel 180
        // 250 px of travel re-arms; the position is still near the bottom,
        // so the same event loads the next batch
        assert!(t.on_scroll(3600.0, 2450.0, page));
    }

    #[test]
    fn wheel_rearms_when_short_batch_lands_at_clamp() {
        // Tightest geometry for the travel margin: a short batch lands
        // while the user is parked at the bottom clamp. The landing
        // swallows two ~100 px wheel steps; the remainder before the new
        // clamp must still re-arm, or the user is stuck until they
        // scroll a full page up (travel can never exceed the clamp).
        // Production batches are at least 3 rows (height > 250 px), so
        // this 550 px scenario is a lower bound.
        let mut t = ScrollTrigger::new();
        let page = 900.0;
        assert!(t.on_scroll(3000.0, 2100.0, page)); // parked at the clamp
        // batch lands (+550; value is unchanged so no event fires), then
        // wheeling resumes toward the new clamp at 2650
        assert!(!t.on_scroll(3550.0, 2190.0, page)); // stale upper: swallowed
        assert!(!t.on_scroll(3550.0, 2283.0, page)); // settle: swallowed
        assert!(!t.on_scroll(3550.0, 2376.0, page)); // travel 93
        assert!(!t.on_scroll(3550.0, 2469.0, page)); // travel 186
        // travel 250 re-arms with the clamp still 117 px ahead
        assert!(t.on_scroll(3550.0, 2533.0, page));
    }

    #[test]
    fn wheel_chain_through_normal_batches() {
        let mut t = ScrollTrigger::new();
        let page = 1000.0;
        // batches taller than a viewport: each append leaves the zone by
        // itself, so continuous wheeling keeps loading batch after batch
        assert!(t.on_scroll(3000.0, 2000.0, page));
        assert!(!t.on_scroll(4200.0, 2050.0, page)); // transient
        assert!(!t.on_scroll(4200.0, 2100.0, page)); // settle: rem 1100, released
        assert!(t.on_scroll(4200.0, 3200.0, page)); // wheeled to the new bottom
        assert!(!t.on_scroll(5400.0, 3250.0, page)); // transient
        assert!(!t.on_scroll(5400.0, 3300.0, page)); // settle: released
        assert!(t.on_scroll(5400.0, 4400.0, page));
    }

    #[test]
    fn reset_rearms_scroll_trigger() {
        let mut m = FeedModel::new();
        assert!(m.scroll_should_load(3000.0, 2000.0, 1000.0));
        assert!(!m.scroll_should_load(3000.0, 2010.0, 1000.0));
        m.reset();
        assert!(
            m.scroll_should_load(3000.0, 2000.0, 1000.0),
            "reset clears the hysteresis"
        );
    }

    #[test]
    fn autofill_ignores_scroll_cooldown() {
        let mut m = FeedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, [item("a")]).expect("fresh generation");
        assert!(m.scroll_should_load(3000.0, 2000.0, 1000.0));
        assert!(
            m.can_autofill(),
            "short-content autofill must bypass the scroll cooldown"
        );
    }

    #[test]
    fn short_content_detection() {
        assert!(content_shorter_than_viewport(0.5, 1.0));
        assert!(content_shorter_than_viewport(1.0, 1.0));
        assert!(!content_shorter_than_viewport(1.001, 1.0));
        assert!(!content_shorter_than_viewport(2.0, 0.0));
    }

    #[test]
    fn short_content_reaches_clamp_rearms() {
        // A first batch slightly taller than the viewport: the scrollable
        // travel (150 px) is below SCROLL_REARM_TRAVEL, so the travel rule
        // can never re-arm and the zone is never exited — the only
        // demonstrable user motion is reaching the bottom clamp.
        let mut t = ScrollTrigger::new();
        let page = 1000.0;
        assert!(t.on_scroll(1150.0, 0.0, page)); // first batch: in the zone
        assert!(!t.on_scroll(1150.0, 60.0, page)); // travel 60
        assert!(!t.on_scroll(1150.0, 110.0, page)); // travel 110
        // the clamp itself is deliberate travel: re-arms, and short content
        // is always near the bottom, so the same event loads the next batch
        assert!(t.on_scroll(1150.0, 150.0, page));
    }

    #[test]
    fn long_content_clamp_does_not_rearm() {
        // The hold-at-bottom storm parks the anchored value exactly on the
        // clamp; with long content that must not re-arm (this is the
        // regression the travel rule prevents), only wheel travel does.
        let mut t = ScrollTrigger::new();
        let page = 1000.0;
        assert!(t.on_scroll(3000.0, 2000.0, page));
        // batch lands while the thumb is held; the anchored value parks on
        // the clamp at 2850 (scrollable travel 2850 >> 250)
        assert!(!t.on_scroll(3850.0, 2842.0, page)); // transient
        assert!(!t.on_scroll(3850.0, 2850.0, page)); // anchored on the clamp
        assert!(!t.on_scroll(3850.0, 2850.0, page)); // still pinned
        assert!(!t.on_scroll(3850.0, 2848.0, page)); // hand jitter
    }

    #[test]
    fn lookahead_triggers_earlier_and_holds_at_bottom() {
        let mut t = ScrollTrigger::with_lookahead(2.5);
        let page = 1000.0;
        // 2500 px remaining: still outside the 2.5-page zone.
        assert!(!t.on_scroll(5000.0, 1500.0, page));
        // 2400 px remaining: inside the 2.5-page zone, triggers once.
        assert!(t.on_scroll(5000.0, 1600.0, page));
        // Holding at bottom while batches arrive must not retrigger.
        for (upper, value) in [(7180.0, 3780.0), (9360.0, 5960.0)] {
            assert!(!t.on_scroll(upper, value, page));
        }
        // Moving above the 2.5-page zone re-arms it.
        assert!(!t.on_scroll(9360.0, 5800.0, page));
        assert!(t.on_scroll(9360.0, 6000.0, page));
    }

    #[test]
    fn variable_row_measurement_jitter_preserves_rearm_travel() {
        let mut t = ScrollTrigger::with_lookahead(2.5);
        let page = 1000.0;
        assert!(t.on_scroll(6000.0, 2600.0, page));
        // Small upper growth (+7 px / +39 px) from newly measured 2-line rows
        // or a section header must not reset `base_value`.
        assert!(!t.on_scroll(6007.0, 2680.0, page));
        assert!(!t.on_scroll(6046.0, 2760.0, page));
        assert!(t.on_scroll(6053.0, 2855.0, page));
    }

    #[test]
    fn changed_signal_autofill_after_layout_race() {
        // A first batch that lands before the first layout: the idle check
        // sees page_size == 0 and must not fill; when layout later updates
        // the adjustment, the `changed` handler re-runs the same decision
        // and fills (pure-logic half of the home page wiring).
        let mut m = FeedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, [item("a"), item("b")])
            .expect("fresh generation");
        // pre-layout adjustment: no viewport yet, the guard holds the fill
        assert!(!content_shorter_than_viewport(0.0, 0.0));
        assert!(m.can_autofill());
        // layout reports a viewport larger than the content: fill
        assert!(content_shorter_than_viewport(800.0, 1000.0));
        let t = m.begin_load().expect("idle after the changed signal");
        assert_eq!(t.fresh_idx, 2);
    }

    #[test]
    fn cover_size_snaps_to_warm_cdn_buckets() {
        assert_eq!(cover_size(0, 1.0), (320, 180));
        assert_eq!(cover_size(100, 1.5), (320, 180));
        assert_eq!(cover_size(160, 1.0), (320, 180));
        assert_eq!(cover_size(160, 1.5), (480, 270));
        assert_eq!(cover_size(192, 1.5), (480, 270));
        assert_eq!(cover_size(272, 1.5), (672, 378));
        assert_eq!(cover_size(300, 1.5), (672, 378));
        assert_eq!(cover_size(300, 2.0), (960, 540));
        assert_eq!(cover_size(480, 1.5), (960, 540));
        assert_eq!(cover_size(800, 1.5), (1280, 720));
    }

    #[test]
    fn poster_size_snaps_to_warm_cdn_buckets() {
        assert_eq!(poster_size(0, 1.0), (240, 320));
        assert_eq!(poster_size(90, 1.5), (240, 320));
        assert_eq!(poster_size(200, 1.0), (360, 480));
        assert_eq!(poster_size(201, 1.5), (480, 640));
        assert_eq!(poster_size(210, 2.0), (720, 960));
        assert_eq!(poster_size(400, 1.5), (960, 1280));
    }

    #[test]
    fn batch_size_is_three_rows_clamped() {
        assert_eq!(batch_size(1), 12);
        assert_eq!(batch_size(2), 12);
        assert_eq!(batch_size(3), 12);
        assert_eq!(batch_size(4), 12);
        assert_eq!(batch_size(5), 15);
        assert_eq!(batch_size(6), 18);
        assert_eq!(batch_size(0), 12);
        assert_eq!(batch_size(20), FEED_PS_CAP);
    }

    #[test]
    fn max_columns_for_measured_window_widths() {
        // Half-width 835 and maximized 1682 from threshold-summary (1.5 scale,
        // left rail). Grid width = window - 91 rail - 56 margin.
        assert_eq!(estimate_grid_width(835, true), 688);
        assert_eq!(estimate_grid_width(1682, true), 1535);
        assert_eq!(max_columns_for_grid_width(688), 2);
        assert_eq!(max_columns_for_grid_width(1535), 5);
        assert_eq!(max_columns_for_grid_width(0), 1);
        assert_eq!(max_columns_for_grid_width(295), 1);
        assert_eq!(max_columns_for_grid_width(296), 1);
        assert_eq!(max_columns_for_grid_width(592), 2);
        assert_eq!(estimate_grid_width(1682, false), 1626);
    }

    #[test]
    fn card_redesign_keeps_baseline_columns() {
        // research/baseline-summary.md (main@3400f06, feed_columns = 5): the
        // feed grid clears libadwaita's child padding and the card takes the
        // old cell width (290 + padding), its 8px margin inside; every
        // column count stays as before. The dynamics grid follows suit.
        assert_eq!(FEED_CELL_WIDTH, 296);
        assert_eq!(FEED_CELL_WIDTH, FEED_CARD_MIN_WIDTH + GRID_CELL_EXTRA);
        assert_eq!(
            FEED_COVER_MIN_WIDTH,
            FEED_CELL_WIDTH - 2 * FEED_CARD_MARGIN - 2 * FEED_CARD_PADDING
        );
        assert_eq!(FEED_COVER_MIN_WIDTH, 272);
        let cases = [
            (835, true, 2),
            (835, false, 2),
            (1280, true, 3),
            (1280, false, 4),
            (1682, true, 5),
            (1682, false, 5),
            (1920, true, 5),
            (1920, false, 5),
            (2560, true, 5),
            (2560, false, 5),
        ];
        for (window, rail, want) in cases {
            let fit = max_columns_for_grid_width(estimate_grid_width(window, rail));
            assert_eq!(fit.min(5), want, "window {window}, rail {rail}");
        }
    }

    fn entry_with(dyn_id: &str, body: DynBody) -> DynamicsEntry {
        DynamicsEntry {
            dyn_id: dyn_id.to_owned(),
            author: bili_api::DynAuthor::default(),
            pinned: false,
            stat: bili_api::DynStat::default(),
            content: bili_api::DynContent {
                topic: None,
                title: None,
                nodes: Vec::new(),
                truncated: false,
                article: false,
                body,
            },
        }
    }

    fn video_entry(bvid: &str) -> DynamicsEntry {
        // Distinct dynamic ids: videos dedup by bvid, not by dynamic id.
        entry_with(
            &format!("dyn-{bvid}"),
            DynBody::Video(bili_api::DynVideo {
                item: item(bvid),
                danmaku: 0,
            }),
        )
    }

    fn text_entry(dyn_id: &str) -> DynamicsEntry {
        entry_with(dyn_id, DynBody::Text)
    }

    fn dyn_page(entries: Vec<DynamicsEntry>, offset: Option<&str>, has_more: bool) -> DynamicsPage {
        DynamicsPage {
            entries,
            next_offset: offset.map(str::to_owned),
            has_more,
            update_baseline: None,
            total: None,
        }
    }

    #[test]
    fn dyn_begin_load_first_page_has_no_cursor_and_blocks_in_flight() {
        let mut m = DynamicsModel::new();
        let t = m.begin_load().expect("idle");
        assert_eq!(t.offset, None, "first page requests without a cursor");
        assert!(m.begin_load().is_none(), "second begin must merge");
    }

    #[test]
    fn dyn_loaded_dedups_both_id_spaces_and_advances_cursor() {
        let mut m = DynamicsModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(
                t,
                dyn_page(
                    vec![
                        video_entry("BV1"),
                        text_entry("d1"),
                        video_entry("BV1"),
                        text_entry("d1"),
                    ],
                    Some("c1"),
                    true,
                ),
            )
            .expect("fresh generation");
        assert_eq!(fresh.len(), 2);
        let t = m.begin_load().expect("idle");
        assert_eq!(t.offset.as_deref(), Some("c1"), "cursor advances");
        // The same id in the other space must not collide (prefixes).
        let fresh = m
            .loaded(
                t,
                dyn_page(vec![video_entry("BV1"), text_entry("d2")], Some("c2"), true),
            )
            .expect("fresh generation");
        assert_eq!(fresh.len(), 1, "only the new text entry is fresh");
    }

    #[test]
    fn dyn_has_more_false_ends_and_blocks_begin() {
        let mut m = DynamicsModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, dyn_page(vec![video_entry("a")], Some("c1"), false))
            .expect("fresh");
        assert!(m.end());
        assert!(!m.can_autofill());
        assert!(m.begin_load().is_none(), "no request after the end");
    }

    #[test]
    fn dyn_empty_page_with_has_more_false_is_the_end() {
        // The 4101132 "no data" code arrives as this shape.
        let mut m = DynamicsModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, DynamicsPage::default()).expect("fresh");
        assert!(fresh.is_empty());
        assert!(m.end());
    }

    #[test]
    fn dyn_empty_offset_with_has_more_true_ends() {
        let mut m = DynamicsModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, dyn_page(vec![video_entry("a")], None, true))
            .expect("fresh");
        assert!(m.end());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn dyn_five_filtered_batches_cap_the_chain() {
        let mut m = DynamicsModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, dyn_page(vec![video_entry("a")], Some("c1"), true))
            .expect("fresh");
        for i in 1..=5 {
            let t = m.begin_load().expect("idle");
            assert!(
                m.loaded(t, dyn_page(vec![], Some(&format!("c{i}")), true))
                    .expect("fresh")
                    .is_empty()
            );
            if i < 5 {
                assert!(
                    m.can_autofill(),
                    "chain continues before the cap (batch {i})"
                );
            }
        }
        assert!(m.end(), "fifth filtered batch treats the feed as exhausted");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn dyn_productive_batch_resets_filtered_streak() {
        let mut m = DynamicsModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, dyn_page(vec![video_entry("a")], Some("c1"), true))
            .expect("fresh");
        for _ in 0..3 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, dyn_page(vec![], Some("c2"), true))
                .expect("fresh");
        }
        let t = m.begin_load().expect("idle");
        m.loaded(t, dyn_page(vec![text_entry("d1")], Some("c3"), true))
            .expect("fresh");
        for _ in 0..4 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, dyn_page(vec![], Some("c4"), true))
                .expect("fresh");
        }
        assert!(
            m.begin_load().is_some(),
            "the streak restarted at the productive batch"
        );
    }

    #[test]
    fn dyn_reset_invalidates_in_flight_and_clears_state() {
        let mut m = DynamicsModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, dyn_page(vec![video_entry("a")], Some("c1"), true))
            .expect("fresh");
        let stale = m.begin_load().expect("idle");
        m.reset();
        assert!(
            m.loaded(
                stale.clone(),
                dyn_page(vec![video_entry("z")], Some("cz"), true)
            )
            .is_none(),
            "stale page dropped"
        );
        assert!(!m.failed(stale));
        let fresh = m.begin_load().expect("idle");
        assert_eq!(fresh.offset, None, "reset restarts from the first page");
        let again = m
            .loaded(fresh, dyn_page(vec![video_entry("a")], Some("c1"), true))
            .expect("fresh generation");
        assert_eq!(again.len(), 1, "seen was cleared by reset");
    }

    #[test]
    fn dyn_failed_allows_retry_of_same_cursor() {
        let mut m = DynamicsModel::new();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        let t = m.begin_load().expect("idle after failure");
        assert_eq!(t.offset, None, "failed first page is retried");
        m.loaded(t, dyn_page(vec![video_entry("a")], Some("c1"), true))
            .expect("fresh");
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t.clone()));
        let t = m.begin_load().expect("idle after failure");
        assert_eq!(t.offset.as_deref(), Some("c1"), "failed cursor is retried");
    }

    #[test]
    fn dyn_reset_rearms_scroll_trigger() {
        let mut m = DynamicsModel::new();
        assert!(m.scroll_should_load(3000.0, 2000.0, 1000.0));
        assert!(!m.scroll_should_load(3000.0, 2010.0, 1000.0));
        m.reset();
        assert!(
            m.scroll_should_load(3000.0, 2000.0, 1000.0),
            "reset clears the hysteresis"
        );
    }

    fn cell(x: i32, y: i32, w: i32, h: i32) -> CellRect {
        CellRect { x, y, w, h }
    }

    #[test]
    fn grid_single_landscape_takes_full_width() {
        let g = feed_grid_geometry(1, (1920, 1080), 600);
        assert_eq!(g.cells, [cell(0, 0, 320, 180)]);
        assert_eq!((g.width, g.height, g.long_image), (320, 180, false));
    }

    #[test]
    fn grid_single_portrait_variants() {
        let g = feed_grid_geometry(1, (1080, 1440), 600);
        assert_eq!(g.cells, [cell(0, 0, 320, 427)]);
        // Tall images use 75% of the single-image maximum.
        let g = feed_grid_geometry(1, (1000, 2000), 600);
        assert_eq!(g.cells, [cell(0, 0, 240, 480)]);
        assert!(!g.long_image);
        let g = feed_grid_geometry(1, (800, 800), 600);
        assert_eq!(g.cells, [cell(0, 0, 320, 320)]);
    }

    #[test]
    fn grid_single_long_image_is_capped_and_badged() {
        let g = feed_grid_geometry(1, (1000, 5000), 600);
        assert_eq!(g.cells, [cell(0, 0, 240, 624)], "height = 2.6 × width");
        assert!(g.long_image);
    }

    #[test]
    fn grid_single_unknown_size_is_square() {
        let g = feed_grid_geometry(1, (0, 0), 600);
        assert_eq!(g.cells, [cell(0, 0, 320, 320)]);
        assert!(!g.long_image);
        let g = feed_grid_geometry(1, (500, 0), 600);
        assert_eq!(g.cells, [cell(0, 0, 320, 320)]);
    }

    #[test]
    fn grid_single_never_wider_than_original() {
        let g = feed_grid_geometry(1, (200, 100), 600);
        assert_eq!(g.cells, [cell(0, 0, 200, 100)]);
    }

    #[test]
    fn grid_narrow_column_uses_available_width() {
        let g = feed_grid_geometry(1, (1920, 1080), 300);
        assert_eq!(g.width, 300);
        let g = feed_grid_geometry(3, (0, 0), 300);
        assert_eq!(g.cells[2], cell(202, 0, 97, 97));
    }

    #[test]
    fn grid_two_pictures_are_two_squares() {
        let g = feed_grid_geometry(2, (0, 0), 600);
        assert_eq!(g.cells, [cell(0, 0, 198, 198), cell(202, 0, 198, 198)]);
        assert_eq!((g.width, g.height), (400, 198));
    }

    #[test]
    fn grid_three_pictures_one_row() {
        let g = feed_grid_geometry(3, (0, 0), 600);
        assert_eq!(
            g.cells,
            [
                cell(0, 0, 197, 197),
                cell(201, 0, 197, 197),
                cell(402, 0, 197, 197)
            ]
        );
        assert_eq!((g.width, g.height), (599, 197));
    }

    #[test]
    fn grid_four_pictures_two_by_two() {
        let g = feed_grid_geometry(4, (0, 0), 600);
        assert_eq!(
            g.cells,
            [
                cell(0, 0, 198, 198),
                cell(202, 0, 198, 198),
                cell(0, 202, 198, 198),
                cell(202, 202, 198, 198)
            ]
        );
        assert_eq!((g.width, g.height), (400, 400));
    }

    #[test]
    fn grid_five_nine_eighteen_three_columns_all_shown() {
        let g = feed_grid_geometry(5, (0, 0), 600);
        assert_eq!(g.cells.len(), 5);
        assert_eq!(g.cells[4], cell(201, 201, 197, 197));
        assert_eq!((g.width, g.height), (599, 398));
        let g = feed_grid_geometry(9, (0, 0), 600);
        assert_eq!(g.cells.len(), 9);
        assert_eq!(g.cells[8], cell(402, 402, 197, 197));
        assert_eq!(g.height, 599);
        let g = feed_grid_geometry(18, (0, 0), 600);
        assert_eq!(g.cells.len(), 18, "no +N overflow");
        assert_eq!(g.cells[17], cell(402, 1005, 197, 197));
        assert_eq!(g.height, 6 * 201 - 4);
    }

    #[test]
    fn grid_empty_or_unallocated_is_empty() {
        assert_eq!(feed_grid_geometry(0, (0, 0), 600), GridGeometry::default());
        assert_eq!(feed_grid_geometry(3, (0, 0), 0), GridGeometry::default());
    }

    fn content(body: DynBody, article: bool) -> DynContent {
        DynContent {
            topic: None,
            title: None,
            nodes: Vec::new(),
            truncated: false,
            article,
            body,
        }
    }

    fn pic(url: &str) -> DynPic {
        DynPic {
            url: url.to_owned(),
            width: 0,
            height: 0,
        }
    }

    fn forward_of(orig: DynForward) -> DynamicsEntry {
        entry_with("fwd", DynBody::Forward(Box::new(orig)))
    }

    #[test]
    fn action_by_kind() {
        assert_eq!(
            dyn_action(&video_entry("BV1")),
            DynAction::Play("BV1".into())
        );
        assert_eq!(
            dyn_action(&text_entry("42")),
            DynAction::Detail("42".into())
        );
        let pics = entry_with("43", DynBody::Pics(vec![pic("u")]));
        assert_eq!(dyn_action(&pics), DynAction::Detail("43".into()));
        let mut article = entry_with("44", DynBody::Pics(vec![pic("u")]));
        article.content.article = true;
        assert_eq!(dyn_action(&article), DynAction::Article("44".into()));
    }

    #[test]
    fn forward_opens_its_own_detail() {
        let fwd = forward_of(DynForward::Orig {
            dyn_id: "orig-v".into(),
            author: bili_api::DynAuthor::default(),
            content: content(
                DynBody::Video(bili_api::DynVideo {
                    item: item("BV9"),
                    danmaku: 0,
                }),
                false,
            ),
        });
        assert_eq!(
            dyn_action(&fwd),
            DynAction::Detail("fwd".into()),
            "the forward's id, not the original's"
        );
        let gone = forward_of(DynForward::Unavailable {
            tip: "源动态已被作者删除".into(),
        });
        assert_eq!(dyn_action(&gone), DynAction::Detail("fwd".into()));
    }

    #[test]
    fn orig_block_acts_on_original() {
        let orig_video = forward_of(DynForward::Orig {
            dyn_id: "orig-v".into(),
            author: bili_api::DynAuthor::default(),
            content: content(
                DynBody::Video(bili_api::DynVideo {
                    item: item("BV9"),
                    danmaku: 0,
                }),
                false,
            ),
        });
        assert_eq!(
            entry_orig_action(&orig_video),
            Some(DynAction::Play("BV9".into()))
        );
        let orig_text = forward_of(DynForward::Orig {
            dyn_id: "orig-t".into(),
            author: bili_api::DynAuthor::default(),
            content: content(DynBody::Text, false),
        });
        assert_eq!(
            entry_orig_action(&orig_text),
            Some(DynAction::Detail("orig-t".into())),
            "the original's id, not the forward's"
        );
        let orig_article = forward_of(DynForward::Orig {
            dyn_id: "orig-a".into(),
            author: bili_api::DynAuthor::default(),
            content: content(DynBody::Pics(vec![pic("u")]), true),
        });
        assert_eq!(
            entry_orig_action(&orig_article),
            Some(DynAction::Article("orig-a".into())),
            "the original article's opus id, not the forward's"
        );
        let orig_live = forward_of(DynForward::Orig {
            dyn_id: "orig-l".into(),
            author: bili_api::DynAuthor::default(),
            content: content(live_body(7, true), false),
        });
        assert_eq!(
            entry_orig_action(&orig_live),
            Some(DynAction::Open("https://live.bilibili.com/7".into()))
        );
        let gone = forward_of(DynForward::Unavailable {
            tip: "源动态已被作者删除".into(),
        });
        assert_eq!(entry_orig_action(&gone), None);
        assert_eq!(entry_orig_action(&text_entry("42")), None, "not a forward");
    }

    fn live_body(room_id: u64, live: bool) -> DynBody {
        DynBody::Live(bili_api::DynLive {
            room_id,
            title: "直播".into(),
            cover: String::new(),
            live,
            area: String::new(),
            watched: String::new(),
        })
    }

    fn media_body(kind: MediaKind) -> DynBody {
        DynBody::Media(bili_api::DynMedia {
            kind,
            title: "剧集".into(),
            cover: String::new(),
            badge: String::new(),
            duration: 0,
            play: 0,
            danmaku: 0,
        })
    }

    fn compact_body(kind: CompactKind) -> DynBody {
        DynBody::Compact(bili_api::DynCompact {
            kind,
            title: "收藏夹名".into(),
            subtitle: String::new(),
            cover: String::new(),
            badge: String::new(),
        })
    }

    #[test]
    fn action_by_new_kind() {
        let cases = [
            (
                live_body(5_055_636, true),
                DynAction::Open("https://live.bilibili.com/5055636".into()),
            ),
            (
                live_body(7, false),
                DynAction::Open("https://live.bilibili.com/7".into()),
            ),
            (
                media_body(MediaKind::UgcSeason { aid: 998_877 }),
                DynAction::Open("av998877".into()),
            ),
            (
                media_body(MediaKind::Pgc {
                    target: bili_api::PgcId::Episode(6_828_387),
                }),
                DynAction::Pgc(bili_api::PgcId::Episode(6_828_387)),
            ),
            (
                compact_body(CompactKind::Medialist { id: 1_234 }),
                DynAction::Fav {
                    media_id: 1_234,
                    title: "收藏夹名".into(),
                },
            ),
            (
                compact_body(CompactKind::Courses),
                DynAction::Toast("暂不支持查看课程"),
            ),
            (
                compact_body(CompactKind::Music),
                DynAction::Toast("暂不支持播放音频"),
            ),
            (
                compact_body(CompactKind::Common),
                DynAction::Toast("暂不支持查看此内容"),
            ),
        ];
        for (body, want) in cases {
            // Top level, and the same as a forward's original.
            let top = entry_with("1", body.clone());
            assert_eq!(dyn_action(&top), want, "{body:?}");
            let fwd = forward_of(DynForward::Orig {
                dyn_id: "o".into(),
                author: bili_api::DynAuthor::default(),
                content: content(body.clone(), false),
            });
            assert_eq!(entry_orig_action(&fwd), Some(want), "forwarded {body:?}");
            assert!(dyn_pics_of(&fwd, true).is_empty());
        }
    }

    #[test]
    fn new_kinds_dedup_by_dynamic_id() {
        let mut model = DynamicsModel::new();
        let ticket = model.begin_load().expect("ticket");
        let page = DynamicsPage {
            entries: vec![
                entry_with("1", live_body(9, true)),
                entry_with("1", live_body(9, true)),
                entry_with(
                    "2",
                    media_body(MediaKind::Pgc {
                        target: bili_api::PgcId::Season(330_060),
                    }),
                ),
            ],
            next_offset: Some("x".into()),
            has_more: true,
            update_baseline: None,
            total: None,
        };
        let fresh = model.loaded(ticket, page).expect("current");
        let ids: Vec<&str> = fresh.iter().map(|e| e.dyn_id.as_str()).collect();
        assert_eq!(ids, vec!["1", "2"]);
    }

    #[test]
    fn pics_of_top_level_and_forwarded_original() {
        let top = entry_with("1", DynBody::Pics(vec![pic("a"), pic("b")]));
        assert_eq!(dyn_pics_of(&top, false).len(), 2);
        assert!(dyn_pics_of(&top, true).is_empty());
        let fwd = forward_of(DynForward::Orig {
            dyn_id: "o".into(),
            author: bili_api::DynAuthor::default(),
            content: content(DynBody::Pics(vec![pic("c")]), false),
        });
        assert!(dyn_pics_of(&fwd, false).is_empty());
        assert_eq!(dyn_pics_of(&fwd, true), [pic("c")]);
        let gone = forward_of(DynForward::Unavailable { tip: String::new() });
        assert!(dyn_pics_of(&gone, true).is_empty());
        assert!(dyn_pics_of(&video_entry("BV1"), false).is_empty());
    }

    #[test]
    fn stat_text_zero_shows_label() {
        assert_eq!(stat_text(0, "点赞"), "点赞");
        assert_eq!(stat_text(7, "点赞"), "7");
        assert_eq!(stat_text(12_345, "评论"), "1.2万");
        assert_eq!(stat_text(230_000_000, "转发"), "2.3亿");
    }

    fn author(pub_time: &str, pub_ts: i64, pub_action: &str) -> DynAuthor {
        DynAuthor {
            pub_time: pub_time.to_owned(),
            pub_ts,
            pub_action: pub_action.to_owned(),
            ..DynAuthor::default()
        }
    }

    /// 2026-11-07 12:00:00 at UTC+8.
    const NOW: i64 = 1_794_024_000;
    const CST: i64 = 8 * 3600;

    #[test]
    fn time_line_joins_time_and_action() {
        assert_eq!(
            dyn_time_line(&author("2小时前", 0, "投稿了视频"), NOW, CST),
            "2小时前 · 投稿了视频"
        );
        assert_eq!(
            dyn_time_line(&author("2小时前", 0, ""), NOW, CST),
            "2小时前"
        );
        assert_eq!(
            dyn_time_line(&author("", NOW - 300, ""), NOW, CST),
            "5分钟前",
            "empty pub_time falls back to pub_ts"
        );
        assert_eq!(
            dyn_time_line(&author("  ", 0, "发布了动态"), NOW, CST),
            "发布了动态",
            "no time: action alone, no separator"
        );
        assert_eq!(dyn_time_line(&author("", 0, ""), NOW, CST), "");
    }

    #[test]
    fn relative_time_buckets() {
        assert_eq!(format_relative_time(0, NOW, CST), "");
        assert_eq!(format_relative_time(NOW - 10, NOW, CST), "刚刚");
        assert_eq!(
            format_relative_time(NOW + 30, NOW, CST),
            "刚刚",
            "clock skew"
        );
        assert_eq!(format_relative_time(NOW - 59 * 60, NOW, CST), "59分钟前");
        assert_eq!(format_relative_time(NOW - 3 * 3600, NOW, CST), "3小时前");
        // Yesterday 09:30 local (26.5 h ago).
        assert_eq!(
            format_relative_time(NOW - 26 * 3600 - 1800, NOW, CST),
            "昨天 09:30"
        );
        assert_eq!(format_relative_time(NOW - 3 * 86_400, NOW, CST), "3天前");
        assert_eq!(format_relative_time(NOW - 10 * 86_400, NOW, CST), "10-28");
        // 2025-12-31 12:00 local.
        assert_eq!(
            format_relative_time(NOW - 311 * 86_400, NOW, CST),
            "2025-12-31"
        );
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(20_764), (2026, 11, 7));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }
}
