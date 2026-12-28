//! Pure-Rust masonry layout and card-height estimation engine for multi-column
//! dynamics feeds. Zero GTK dependencies so every layout invariant can be
//! verified offline with unit tests.

use bili_api::{DynBody, DynContent, DynForward, DynamicsEntry, RichNode};

use crate::feed_model::{
    DYN_CARD_NARROW_THRESHOLD, DYN_MASONRY_MIN_COL_WIDTH, DYN_SINGLE_COL_CELL, FEED_CARD_MARGIN,
    feed_grid_geometry,
};

/// Maximum number of columns supported by the dynamics masonry view.
pub const MAX_MASONRY_COLUMNS: usize = 3;

/// Minimum estimated height of a dynamics card (logical px).
const MIN_CARD_HEIGHT: i32 = 120;

/// Position and height of one item inside [`MasonryLayout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MasonrySlot {
    /// Column index (`0..effective_columns`).
    pub col: u8,
    /// Position of this item within `columns[col]`.
    pub col_pos: usize,
    /// Top coordinate in logical px within the virtual content space.
    pub y: i32,
    /// Height in logical px (estimated initially, reconciled with GTK measure
    /// once bound).
    pub height: i32,
    /// Whether `height` has been reconciled with a real GTK measure at the
    /// current column width.
    pub measured: bool,
}

/// Keyboard arrow-navigation direction inside the masonry view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavDir {
    Up,
    Down,
    Left,
    Right,
}

/// Adaptive column count for `avail_width` logical px and user setting
/// `max_columns` (clamped to `1..=MAX_MASONRY_COLUMNS`). Never overflows or
/// squeezes cards narrower than [`DYN_MASONRY_MIN_COL_WIDTH`].
pub fn effective_columns(avail_width: i32, max_columns: u8) -> usize {
    let cap = usize::from(max_columns.clamp(1, MAX_MASONRY_COLUMNS as u8));
    let fit = (avail_width.max(0) / DYN_MASONRY_MIN_COL_WIDTH).max(1) as usize;
    cap.min(fit).max(1)
}

/// Whether a dynamics column of `col_width` logical px should render cards in
/// narrow/compact style.
pub const fn is_narrow_dyn_column(col_width: i32) -> bool {
    col_width < DYN_CARD_NARROW_THRESHOLD
}

/// Horizontal `(x, width)` geometry for column `col` among `col_count`
/// equal-width columns within `avail_width` logical px.
///
/// Each column is capped at [`DYN_SINGLE_COL_CELL`] so multi-column dynamics
/// cards never inflate past single-column size; surplus width is split evenly
/// on both sides to center the column group. Remainder pixels from integer
/// division are distributed 1 px each to the leftmost columns so adjacent
/// columns meet with zero gap.
pub fn column_rect(col: usize, col_count: usize, avail_width: i32) -> (i32, i32) {
    let c_usize = col_count.max(1);
    let col = col.min(c_usize - 1) as i32;
    let c = c_usize as i32;
    let w = avail_width.max(0);
    let max_total = c.saturating_mul(DYN_SINGLE_COL_CELL);
    let eff_total = w.min(max_total);
    let offset = (w - eff_total) / 2;
    let base = eff_total / c;
    let rem = eff_total % c;
    let width = base + i32::from(col < rem);
    let x = offset + col * base + col.min(rem);
    (x, width)
}

/// Pure-math initial height estimate for a [`DynamicsEntry`] at `col_width`
/// logical px so off-screen cards can be placed immediately without triggering
/// avatar / cover / emoji network fetches. Real GTK measurements reconcile
/// active cards via [`MasonryLayout::reconcile_height`].
pub fn estimate_dyn_card_height(entry: &DynamicsEntry, col_width: i32, narrow: bool) -> i32 {
    let h_pad = if narrow { 12 } else { 16 };
    let v_pad = if narrow { 12 + 10 } else { 16 + 12 };
    // Outer margins (24) + body padding + author row (36) + action bar (1px line + 40).
    let mut total = 2 * FEED_CARD_MARGIN + v_pad + 36 + 41;
    let inner_w = (col_width - 2 * FEED_CARD_MARGIN - 2 * h_pad).max(120);

    let top_h = estimate_content_height(&entry.content, inner_w, narrow, false);
    if top_h > 0 {
        total += 12 + top_h;
    }

    if let DynBody::Forward(forward) = &entry.content.body {
        // Forward block: margin_top 12 + padding 24 (12 top + 12 bottom).
        total += 12 + 24;
        match forward.as_ref() {
            DynForward::Orig { content, .. } => {
                // "@author · time" header row.
                total += 20;
                let nested_w = (inner_w - 24).max(100);
                let nested_h = estimate_content_height(content, nested_w, narrow, true);
                if nested_h > 0 {
                    total += 5 + nested_h;
                }
            }
            DynForward::Unavailable { .. } => {
                total += 22;
            }
        }
    }

    total.max(MIN_CARD_HEIGHT)
}

fn estimate_content_height(content: &DynContent, inner_w: i32, narrow: bool, nested: bool) -> i32 {
    let spacing = if nested { 8 } else { 12 };
    let mut parts = 0i32;
    let mut height = 0i32;

    let mut add = |h: i32| {
        if h > 0 {
            if parts > 0 {
                height += spacing;
            }
            height += h;
            parts += 1;
        }
    };

    if content.topic.is_some() {
        add(28);
    }

    if let Some(title) = content.title.as_deref()
        && !title.is_empty()
    {
        let lines = estimate_text_lines(title, inner_w, 14).clamp(1, 2);
        add(lines * 20);
    }

    if !content.nodes.is_empty() {
        let (lines, has_large_emoji) = estimate_rich_lines(&content.nodes, inner_w, nested);
        let shown = lines.clamp(1, 6);
        let line_h = if has_large_emoji && shown == 1 {
            40
        } else {
            22
        };
        let mut body_h = shown * line_h;
        if lines > 6 || content.truncated {
            // "查看更多" expansion line.
            body_h += 22;
        }
        add(body_h);
    }

    match &content.body {
        DynBody::Video(video) => {
            let cover_h = ((f64::from(inner_w) * 9.0 / 16.0).round() as i32).max(1);
            let title_h = if video.item.title.is_empty() {
                0
            } else {
                8 + 20
            };
            add(cover_h + title_h);
        }
        DynBody::Live(live) => {
            let cover_h = ((f64::from(inner_w) * 9.0 / 16.0).round() as i32).max(1);
            let title_h = if live.title.is_empty() { 0 } else { 8 + 20 };
            add(cover_h + title_h);
        }
        DynBody::Media(media) => {
            let cover_h = ((f64::from(inner_w) * 9.0 / 16.0).round() as i32).max(1);
            let title_h = if media.title.is_empty() { 0 } else { 8 + 20 };
            add(cover_h + title_h);
        }
        DynBody::Pics(pics) if !pics.is_empty() => {
            let first_wh = (pics[0].width, pics[0].height);
            let geom = feed_grid_geometry(pics.len(), first_wh, inner_w);
            add(geom.height);
        }
        DynBody::Compact(_) => {
            add(if narrow { 50 + 16 } else { 64 + 16 });
        }
        DynBody::Text | DynBody::Pics(_) | DynBody::Forward(_) => {}
    }

    height
}

fn estimate_text_lines(text: &str, avail_w: i32, cjk_px: i32) -> i32 {
    let max_w = avail_w.max(40);
    let ascii_px = (cjk_px * 4 / 7).max(6);
    let mut lines = 1i32;
    let mut cur_w = 0i32;
    for ch in text.chars() {
        if ch == '\n' {
            lines += 1;
            cur_w = 0;
            continue;
        }
        let cw = if ch.is_ascii() { ascii_px } else { cjk_px };
        if cur_w > 0 && cur_w + cw > max_w {
            lines += 1;
            cur_w = cw;
        } else {
            cur_w += cw;
        }
    }
    lines
}

fn estimate_rich_lines(nodes: &[RichNode], avail_w: i32, nested: bool) -> (i32, bool) {
    let max_w = avail_w.max(40);
    let cjk_px = if nested { 13 } else { 14 };
    let ascii_px = if nested { 7 } else { 8 };
    let mut lines = 1i32;
    let mut cur_w = 0i32;
    let mut has_large_emoji = false;

    for node in nodes {
        match node {
            RichNode::Text(s) | RichNode::Highlight { text: s, .. } => {
                for ch in s.chars() {
                    if ch == '\n' {
                        lines += 1;
                        cur_w = 0;
                        continue;
                    }
                    let cw = if ch.is_ascii() { ascii_px } else { cjk_px };
                    if cur_w > 0 && cur_w + cw > max_w {
                        lines += 1;
                        cur_w = cw;
                    } else {
                        cur_w += cw;
                    }
                }
            }
            RichNode::Emoji { large, .. } => {
                let ew = if *large {
                    has_large_emoji = true;
                    40
                } else {
                    20
                };
                if cur_w > 0 && cur_w + ew > max_w {
                    lines += 1;
                    cur_w = ew;
                } else {
                    cur_w += ew;
                }
            }
        }
    }

    (lines, has_large_emoji)
}

/// Shortest-column masonry layout state.
///
/// Within each column, item `y` coordinates are strictly non-decreasing and
/// contiguous (`next.y == prev.y + prev.height`), enabling `O(log(N/C))`
/// binary search for visible slices and keyboard neighbors.
#[derive(Debug)]
pub struct MasonryLayout {
    max_columns: u8,
    effective_columns: usize,
    viewport_width: i32,
    slots: Vec<MasonrySlot>,
    columns: [Vec<usize>; MAX_MASONRY_COLUMNS],
    col_heights: [i32; MAX_MASONRY_COLUMNS],
}

impl MasonryLayout {
    pub fn new(max_columns: u8) -> Self {
        let clamped = max_columns.clamp(1, MAX_MASONRY_COLUMNS as u8);
        Self {
            max_columns: clamped,
            effective_columns: 1,
            viewport_width: 0,
            slots: Vec::new(),
            columns: Default::default(),
            col_heights: [0; MAX_MASONRY_COLUMNS],
        }
    }

    pub fn max_columns(&self) -> u8 {
        self.max_columns
    }

    pub fn set_max_columns(&mut self, max_columns: u8) {
        self.max_columns = max_columns.clamp(1, MAX_MASONRY_COLUMNS as u8);
    }

    pub fn effective_columns(&self) -> usize {
        self.effective_columns
    }

    pub fn viewport_width(&self) -> i32 {
        self.viewport_width
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn slot(&self, index: usize) -> Option<MasonrySlot> {
        self.slots.get(index).copied()
    }

    pub fn total_height(&self) -> i32 {
        self.col_heights[..self.effective_columns]
            .iter()
            .copied()
            .max()
            .unwrap_or(0)
    }

    pub fn column_rect(&self, col: u8) -> (i32, i32) {
        column_rect(
            usize::from(col),
            self.effective_columns,
            self.viewport_width,
        )
    }

    /// Column index that would receive the next appended item (shortest column,
    /// ties broken by leftmost).
    pub fn next_append_column(&self) -> usize {
        let mut best = 0;
        let mut best_h = self.col_heights[0];
        for (c, &h) in self
            .col_heights
            .iter()
            .enumerate()
            .take(self.effective_columns)
            .skip(1)
        {
            if h < best_h {
                best = c;
                best_h = h;
            }
        }
        best
    }

    /// Clear all items while preserving the viewport width and column settings.
    pub fn clear(&mut self) {
        self.slots.clear();
        for col in &mut self.columns {
            col.clear();
        }
        self.col_heights = [0; MAX_MASONRY_COLUMNS];
    }

    /// Append a batch of new items using their initial height estimates.
    /// Existing items' columns, positions, and heights are never modified.
    pub fn append_items<I: IntoIterator<Item = i32>>(&mut self, estimates: I) {
        for est in estimates {
            let h = est.max(1);
            let col = self.next_append_column();
            let y = self.col_heights[col];
            let col_pos = self.columns[col].len();
            let idx = self.slots.len();
            self.slots.push(MasonrySlot {
                col: col as u8,
                col_pos,
                y,
                height: h,
                measured: false,
            });
            self.columns[col].push(idx);
            self.col_heights[col] += h;
        }
    }

    /// Reconcile item `index`'s estimated height with a real GTK measurement.
    /// Shifts subsequent items in the same column by `dy = real_h - old_h`.
    ///
    /// Returns the scroll compensation delta (`dy` if the card sat completely
    /// above `scroll_y` before reconciliation so the visible viewport does not
    /// jump when scrolling back up; `0.0` otherwise).
    pub fn reconcile_height(&mut self, index: usize, real_height: i32, scroll_y: f64) -> f64 {
        let Some(slot) = self.slots.get_mut(index) else {
            return 0.0;
        };
        let real_h = real_height.max(1);
        if slot.measured && slot.height == real_h {
            return 0.0;
        }
        let old_y = slot.y;
        let old_h = slot.height;
        let col = usize::from(slot.col);
        let col_pos = slot.col_pos;
        let dy = real_h - old_h;
        slot.height = real_h;
        slot.measured = true;

        if dy != 0 {
            for &later_idx in &self.columns[col][(col_pos + 1)..] {
                self.slots[later_idx].y += dy;
            }
            self.col_heights[col] += dy;
            if old_y + old_h <= scroll_y.round() as i32 {
                return f64::from(dy);
            }
        }
        0.0
    }

    /// Re-estimate vertical coordinates for a width change that keeps the same
    /// effective column count. Every item keeps its exact column and order so
    /// cards never jump sideways during minor window resizes.
    pub fn relayout_same_columns<F>(&mut self, new_width: i32, mut estimate_fn: F)
    where
        F: FnMut(usize, i32) -> i32,
    {
        self.viewport_width = new_width.max(0);
        for c in 0..self.effective_columns {
            let (_, col_w) = column_rect(c, self.effective_columns, self.viewport_width);
            let mut y = 0;
            for &idx in &self.columns[c] {
                let h = estimate_fn(idx, col_w).max(1);
                let slot = &mut self.slots[idx];
                slot.y = y;
                slot.height = h;
                slot.measured = false;
                y += h;
            }
            self.col_heights[c] = y;
        }
    }

    /// Reflow all items into `new_cols` columns for `new_width`, preserving the
    /// item anchored at the top of `scroll_y` and returning the new scroll
    /// offset for that anchor.
    pub fn reflow_new_columns<F>(
        &mut self,
        new_width: i32,
        new_cols: usize,
        scroll_y: f64,
        mut estimate_fn: F,
    ) -> f64
    where
        F: FnMut(usize, i32) -> i32,
    {
        let anchor = if !self.slots.is_empty() && scroll_y > 0.5 {
            let sy = scroll_y.floor() as i32;
            let best = self
                .slots
                .iter()
                .enumerate()
                .filter(|(_, s)| s.y + s.height > sy)
                .min_by_key(|(idx, s)| (s.y, *idx))
                .or_else(|| {
                    self.slots
                        .iter()
                        .enumerate()
                        .max_by_key(|(idx, s)| (s.y, *idx))
                });
            best.map(|(idx, s)| (idx, scroll_y - f64::from(s.y)))
        } else {
            None
        };

        let count = self.slots.len();
        self.viewport_width = new_width.max(0);
        self.effective_columns = new_cols.clamp(1, MAX_MASONRY_COLUMNS);
        self.slots.clear();
        for col in &mut self.columns {
            col.clear();
        }
        self.col_heights = [0; MAX_MASONRY_COLUMNS];

        for idx in 0..count {
            let col = self.next_append_column();
            let (_, col_w) = column_rect(col, self.effective_columns, self.viewport_width);
            let h = estimate_fn(idx, col_w).max(1);
            let y = self.col_heights[col];
            let col_pos = self.columns[col].len();
            self.slots.push(MasonrySlot {
                col: col as u8,
                col_pos,
                y,
                height: h,
                measured: false,
            });
            self.columns[col].push(idx);
            self.col_heights[col] += h;
        }

        match anchor {
            Some((idx, offset)) => {
                let s = self.slots[idx];
                let clamped_offset = offset.clamp(0.0, f64::from(s.height));
                (f64::from(s.y) + clamped_offset).max(0.0)
            }
            None => 0.0,
        }
    }

    /// Collect indices of all items overlapping `[scroll_y - overscan,
    /// scroll_y + viewport_h + overscan]` in `O(C * log(N/C) + K)` time.
    pub fn visible_indices(
        &self,
        scroll_y: f64,
        viewport_h: f64,
        overscan: f64,
        out: &mut Vec<usize>,
    ) {
        out.clear();
        if self.slots.is_empty() || viewport_h <= 0.0 {
            return;
        }
        let top = (scroll_y - overscan).floor() as i32;
        let bottom = (scroll_y + viewport_h + overscan).ceil() as i32;
        for c in 0..self.effective_columns {
            let col = &self.columns[c];
            let start = col.partition_point(|&i| self.slots[i].y + self.slots[i].height <= top);
            for &idx in &col[start..] {
                if self.slots[idx].y >= bottom {
                    break;
                }
                out.push(idx);
            }
        }
        out.sort_unstable();
    }

    /// Find the keyboard-navigation neighbor of `index` in direction `dir`.
    pub fn neighbor(&self, index: usize, dir: NavDir) -> Option<usize> {
        let slot = *self.slots.get(index)?;
        let col = usize::from(slot.col);
        match dir {
            NavDir::Up => slot
                .col_pos
                .checked_sub(1)
                .and_then(|pos| self.columns[col].get(pos).copied()),
            NavDir::Down => self.columns[col].get(slot.col_pos + 1).copied(),
            NavDir::Left | NavDir::Right => {
                let target_col = match dir {
                    NavDir::Left => col.checked_sub(1)?,
                    NavDir::Right => (col + 1 < self.effective_columns).then_some(col + 1)?,
                    _ => unreachable!(),
                };
                let target = &self.columns[target_col];
                if target.is_empty() {
                    return None;
                }
                let cy = slot.y + slot.height / 2;
                let pos =
                    target.partition_point(|&i| self.slots[i].y + self.slots[i].height / 2 < cy);
                let mut best: Option<(i32, usize)> = None;
                for candidate_pos in [pos.checked_sub(1), Some(pos)].into_iter().flatten() {
                    if let Some(&cand_idx) = target.get(candidate_pos) {
                        let cand_slot = self.slots[cand_idx];
                        let cand_cy = cand_slot.y + cand_slot.height / 2;
                        let dist = (cand_cy - cy).abs();
                        if best.is_none_or(|(best_dist, _)| dist < best_dist) {
                            best = Some((dist, cand_idx));
                        }
                    }
                }
                best.map(|(_, idx)| idx)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::{
        CompactKind, DynAuthor, DynCompact, DynPic, DynStat, DynTopic, DynVideo, FeedItem,
    };

    fn make_entry(id: u32, body: DynBody) -> DynamicsEntry {
        DynamicsEntry {
            dyn_id: id.to_string(),
            author: DynAuthor {
                mid: 1,
                name: "UP".into(),
                ..Default::default()
            },
            pinned: false,
            stat: DynStat::default(),
            content: DynContent {
                topic: None,
                title: None,
                nodes: Vec::new(),
                truncated: false,
                article: false,
                body,
            },
        }
    }

    #[test]
    fn effective_columns_clamps_to_setting_and_available_width() {
        assert_eq!(effective_columns(0, 3), 1);
        assert_eq!(effective_columns(-50, 3), 1);
        assert_eq!(effective_columns(DYN_MASONRY_MIN_COL_WIDTH - 1, 3), 1);
        assert_eq!(effective_columns(DYN_MASONRY_MIN_COL_WIDTH * 2 - 1, 3), 1);
        assert_eq!(effective_columns(DYN_MASONRY_MIN_COL_WIDTH * 2, 3), 2);
        assert_eq!(effective_columns(DYN_MASONRY_MIN_COL_WIDTH * 3 - 1, 3), 2);
        assert_eq!(effective_columns(DYN_MASONRY_MIN_COL_WIDTH * 3, 3), 3);
        assert_eq!(effective_columns(2200, 1), 1);
        assert_eq!(effective_columns(2200, 2), 2);
        assert_eq!(effective_columns(2200, 3), 3);
        assert_eq!(effective_columns(2200, 0), 1);
        assert_eq!(effective_columns(2200, 9), 3);
    }

    #[test]
    fn narrow_dyn_column_uses_actual_width_threshold() {
        assert!(is_narrow_dyn_column(360));
        assert!(is_narrow_dyn_column(DYN_CARD_NARROW_THRESHOLD - 1));
        assert!(!is_narrow_dyn_column(DYN_CARD_NARROW_THRESHOLD));
        assert!(!is_narrow_dyn_column(DYN_SINGLE_COL_CELL));
    }

    #[test]
    fn column_rect_elastically_fills_then_caps_and_centers() {
        // Elastic range (avail <= cols * DYN_SINGLE_COL_CELL): seamless full partition.
        for cols in 1..=3 {
            let cap = cols as i32 * DYN_SINGLE_COL_CELL;
            for avail in [360, 593, 720, 1000, 1001, 1002, cap] {
                if avail > cap {
                    continue;
                }
                let mut cursor = 0;
                let mut total_w = 0;
                for c in 0..cols {
                    let (x, w) = column_rect(c, cols, avail);
                    assert_eq!(
                        x, cursor,
                        "gap before col {c} for avail={avail}, cols={cols}"
                    );
                    assert!(w >= avail / cols as i32);
                    cursor += w;
                    total_w += w;
                }
                assert_eq!(total_w, avail);
            }
        }

        // Wide range (avail > cols * DYN_SINGLE_COL_CELL): each column caps at 504 and centers.
        for (cols, avail) in [(1, 1280), (2, 1600), (2, 2200), (3, 2400)] {
            let cap = cols as i32 * DYN_SINGLE_COL_CELL;
            let expected_offset = (avail - cap) / 2;
            let mut cursor = expected_offset;
            for c in 0..cols {
                let (x, w) = column_rect(c, cols, avail);
                assert_eq!(w, DYN_SINGLE_COL_CELL, "cols={cols} avail={avail}");
                assert_eq!(x, cursor, "cols={cols} avail={avail} col={c}");
                cursor += w;
            }
            let right_gap = avail - cursor;
            assert!((right_gap - expected_offset).abs() <= 1);
        }
    }

    #[test]
    fn estimate_dyn_card_height_reflects_content_complexity() {
        let short = make_entry(1, DynBody::Text);
        let mut long_text = make_entry(2, DynBody::Text);
        long_text.content.topic = Some(DynTopic {
            id: 1,
            name: "话题".into(),
            jump_url: String::new(),
        });
        long_text.content.title = Some("这是一个标题".into());
        long_text.content.nodes = vec![RichNode::Text(
            "第一行\n第二行\n第三行\n第四行\n第五行\n第六行\n第七行超出折叠".into(),
        )];
        let pics_entry = make_entry(
            3,
            DynBody::Pics(vec![
                DynPic {
                    url: String::new(),
                    width: 800,
                    height: 800,
                };
                9
            ]),
        );
        let video_entry = make_entry(
            4,
            DynBody::Video(DynVideo {
                item: FeedItem {
                    bvid: "BV1".into(),
                    cid: 0,
                    title: "视频标题".into(),
                    owner_name: "UP".into(),
                    owner_mid: 1,
                    cover: String::new(),
                    duration: 120,
                    view: 100,
                    danmaku: None,
                    like: None,
                    pubdate: 0,
                    rank: None,
                    dislike: None,
                },
                danmaku: 0,
            }),
        );
        let compact_entry = make_entry(
            5,
            DynBody::Compact(DynCompact {
                kind: CompactKind::Common,
                title: "分享".into(),
                subtitle: String::new(),
                cover: String::new(),
                badge: String::new(),
            }),
        );
        let fwd_entry = make_entry(
            6,
            DynBody::Forward(Box::new(DynForward::Orig {
                dyn_id: "99".into(),
                author: DynAuthor::default(),
                content: pics_entry.content.clone(),
            })),
        );

        let h_short = estimate_dyn_card_height(&short, 400, true);
        let h_long = estimate_dyn_card_height(&long_text, 400, true);
        let h_pics = estimate_dyn_card_height(&pics_entry, 400, true);
        let h_video = estimate_dyn_card_height(&video_entry, 400, true);
        let h_compact = estimate_dyn_card_height(&compact_entry, 400, true);
        let h_fwd = estimate_dyn_card_height(&fwd_entry, 400, true);

        assert!(h_short >= MIN_CARD_HEIGHT);
        assert!(h_long > h_short);
        assert!(h_pics > h_short);
        assert!(h_video > h_short);
        assert!(h_compact > h_short);
        assert!(h_fwd > h_pics);
    }

    #[test]
    fn incremental_append_places_into_shortest_column_without_moving_existing() {
        let mut layout = MasonryLayout::new(3);
        layout.reflow_new_columns(900, 3, 0.0, |_, _| 100);
        // Batch 1: col0=500, col1=200, col2=300; item 3 -> col1 (200->450)
        layout.append_items([500, 200, 300, 250]);
        assert_eq!(layout.slot(0).unwrap().col, 0);
        assert_eq!(layout.slot(1).unwrap().col, 1);
        assert_eq!(layout.slot(2).unwrap().col, 2);
        assert_eq!(layout.slot(3).unwrap().col, 1);
        assert_eq!(layout.slot(3).unwrap().y, 200);

        let before: Vec<_> = (0..4).map(|i| layout.slot(i).unwrap()).collect();

        // Batch 2: col heights are [500, 450, 300] -> item 4 goes to col2 (300->500),
        // item 5 goes to col1 (450->650), item 6 ties col0 & col2 at 500 -> leftmost col0.
        layout.append_items([200, 200, 150]);
        for (i, slot) in before.into_iter().enumerate() {
            assert_eq!(layout.slot(i).unwrap(), slot, "existing item {i} moved");
        }
        assert_eq!(layout.slot(4).unwrap().col, 2);
        assert_eq!(layout.slot(4).unwrap().y, 300);
        assert_eq!(layout.slot(5).unwrap().col, 1);
        assert_eq!(layout.slot(5).unwrap().y, 450);
        assert_eq!(layout.slot(6).unwrap().col, 0);
        assert_eq!(layout.slot(6).unwrap().y, 500);
        assert_eq!(layout.total_height(), 650);
    }

    #[test]
    fn reconcile_height_shifts_only_same_column_and_anchors_above_viewport() {
        let mut layout = MasonryLayout::new(2);
        layout.reflow_new_columns(700, 2, 0.0, |_, _| 100);
        // col0: item 0 (y=0, h=200), item 2 (y=200, h=200), item 4 (y=400, h=200)
        // col1: item 1 (y=0, h=200), item 3 (y=200, h=200)
        layout.append_items([200, 200, 200, 200, 200]);

        // Reconcile item 0 while viewport is at scroll_y = 350 (item 0 is completely above).
        let delta = layout.reconcile_height(0, 260, 350.0);
        assert_eq!(delta, 60.0);
        assert!(layout.slot(0).unwrap().measured);
        assert_eq!(layout.slot(0).unwrap().height, 260);
        assert_eq!(layout.slot(2).unwrap().y, 260);
        assert_eq!(layout.slot(4).unwrap().y, 460);
        // Other column untouched.
        assert_eq!(layout.slot(1).unwrap().y, 0);
        assert_eq!(layout.slot(3).unwrap().y, 200);

        // Reconciling with same height is a no-op.
        assert_eq!(layout.reconcile_height(0, 260, 350.0), 0.0);

        // Reconciling an item intersecting or below scroll_y returns 0.0 compensation.
        let delta2 = layout.reconcile_height(2, 300, 350.0);
        assert_eq!(delta2, 0.0);
        assert_eq!(layout.slot(4).unwrap().y, 560);
    }

    #[test]
    fn relayout_same_columns_preserves_column_membership() {
        let mut layout = MasonryLayout::new(2);
        layout.reflow_new_columns(700, 2, 0.0, |_, _| 100);
        layout.append_items([400, 150, 150, 300, 200]);
        let cols_before: Vec<u8> = (0..5).map(|i| layout.slot(i).unwrap().col).collect();

        // Width changes within 2-column range: heights invert, but columns must not jump!
        layout.relayout_same_columns(800, |idx, _| if idx % 2 == 0 { 180 } else { 360 });
        let cols_after: Vec<u8> = (0..5).map(|i| layout.slot(i).unwrap().col).collect();
        assert_eq!(cols_after, cols_before);
        assert_eq!(layout.viewport_width(), 800);
        for i in 0..5 {
            assert!(!layout.slot(i).unwrap().measured);
        }
    }

    #[test]
    fn reflow_new_columns_anchors_viewport_top_item() {
        let mut layout = MasonryLayout::new(3);
        layout.reflow_new_columns(900, 3, 0.0, |_, _| 100);
        layout.append_items([200; 15]);
        // At 3 cols, each row has 3 items of height 200. Scroll to y = 430 -> anchor is
        // item 6 (col 0, y = 400, offset = +30).
        let new_scroll = layout.reflow_new_columns(690, 1, 430.0, |_, _| 220);
        assert_eq!(layout.effective_columns(), 1);
        // In 1 col, item 6 sits at y = 6 * 220 = 1320 -> anchored scroll = 1320 + 30 = 1350.
        assert_eq!(new_scroll, 1350.0);

        // Reflow at scroll_y = 0 stays at 0.
        let top_scroll = layout.reflow_new_columns(900, 3, 0.0, |_, _| 200);
        assert_eq!(top_scroll, 0.0);

        // When a tall anchor shrinks dramatically on reflow, the relative offset
        // is clamped to the anchor's new height so we do not overshoot past it.
        let mut tall = MasonryLayout::new(2);
        tall.reflow_new_columns(700, 2, 0.0, |_, _| 100);
        tall.append_items([1000, 200, 200, 200]);
        let shrunk = tall.reflow_new_columns(690, 1, 700.0, |_, _| 300);
        assert_eq!(shrunk, 300.0);
    }

    #[test]
    fn visible_indices_binary_search_matches_brute_force() {
        let mut layout = MasonryLayout::new(3);
        layout.reflow_new_columns(960, 3, 0.0, |_, _| 100);
        let heights: Vec<i32> = (0..120).map(|i| 140 + ((i * 73) % 320)).collect();
        layout.append_items(heights);

        let mut got = Vec::new();
        for scroll_y in [0.0, 250.0, 1800.0, 6000.0, 20_000.0] {
            let vh = 720.0;
            let overscan = 500.0;
            layout.visible_indices(scroll_y, vh, overscan, &mut got);

            let top = (scroll_y - overscan).floor() as i32;
            let bottom = (scroll_y + vh + overscan).ceil() as i32;
            let mut expected: Vec<usize> = (0..layout.len())
                .filter(|&i| {
                    let s = layout.slot(i).unwrap();
                    s.y + s.height > top && s.y < bottom
                })
                .collect();
            expected.sort_unstable();
            assert_eq!(got, expected, "mismatch at scroll_y={scroll_y}");
        }
    }

    #[test]
    fn neighbor_navigation_moves_within_and_across_columns() {
        let mut layout = MasonryLayout::new(3);
        layout.reflow_new_columns(960, 3, 0.0, |_, _| 100);
        // col 0: item 0 (0..300, cy=150), item 5 (300..500, cy=400)
        // col 1: item 1 (0..150, cy=75), item 3 (150..350, cy=250), item 6 (350..600, cy=475)
        // col 2: item 2 (0..250, cy=125), item 4 (250..450, cy=350)
        layout.append_items([300, 150, 250, 200, 200, 200, 250]);

        assert_eq!(layout.neighbor(0, NavDir::Up), None);
        assert_eq!(layout.neighbor(0, NavDir::Down), Some(5));
        assert_eq!(layout.neighbor(5, NavDir::Up), Some(0));
        assert_eq!(layout.neighbor(5, NavDir::Down), None);

        assert_eq!(layout.neighbor(0, NavDir::Left), None);
        // item 0 center = 150; col 1 centers: item 1 = 75 (dist 75), item 3 = 250 (dist 100) -> item 1.
        assert_eq!(layout.neighbor(0, NavDir::Right), Some(1));
        // item 5 center = 400; col 1 centers: item 3 = 250 (dist 150), item 6 = 475 (dist 75) -> item 6.
        assert_eq!(layout.neighbor(5, NavDir::Right), Some(6));
        // item 6 center = 475; col 2 centers: item 2 = 125, item 4 = 350 -> item 4.
        assert_eq!(layout.neighbor(6, NavDir::Right), Some(4));
        assert_eq!(layout.neighbor(4, NavDir::Right), None);
        // item 4 center = 350; col 1 centers: item 3 = 250 (dist 100), item 6 = 475 (dist 125) -> item 3.
        assert_eq!(layout.neighbor(4, NavDir::Left), Some(3));
    }
}
