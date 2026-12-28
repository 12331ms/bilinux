//! Time-indexed danmaku store and layout. No I/O, no clock, no GTK.

pub mod ass;
pub mod filter;
mod layout;

use std::collections::HashSet;
use std::sync::Arc;

pub use filter::{
    BlockReason, BlockTypes, CompiledFilter, FilterCounts, FilterRule, FilterRules, RuleKind,
};
pub use layout::{
    BIG_EMOTE_SCALE, BorderStyle, CachedMeasure, INLINE_EMOTE_SCALE, LayoutConfig, Layouter,
    Placed, TextMeasure, WidthCache, emote_aspect, layout, layout_preserving_live,
    placed_box_height, placed_lane_height,
};

/// Frame colour (RGB888) drawn around the viewer's own comments
/// ([`Danmaku::own`]) on every render path.
pub const OWN_BORDER_RGB: u32 = 0x0066_ccff;

/// Length of one Bilibili VOD danmaku segment, in milliseconds (6 minutes).
pub const SEGMENT_MS: u32 = 360_000;

/// Display style kept in v1. Advanced (mode 7) comments are dropped before insert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Scroll,
    Top,
    Bottom,
}

/// One emote image referenced inside a live danmaku comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DanmakuEmote {
    pub url: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

/// One segment of an inline rich danmaku comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DanmakuSegment {
    Text(String),
    Emote { text: String, emote: DanmakuEmote },
}

/// Optional rich emote content for live danmaku comments (`None` for plain text
/// and all VOD comments).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DanmakuRich {
    Inline(Vec<DanmakuSegment>),
    Big {
        emote: DanmakuEmote,
        fallback: String,
    },
}

/// One comment after conversion from the wire format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Danmaku {
    pub id: u64,
    pub time_ms: u32,
    pub kind: Kind,
    pub color: u32,
    pub size: u8,
    pub text: String,
    /// Server weight (VOD segments; 0 for live and fixtures).
    pub weight: i32,
    /// Sender `midHash` (lowercase hex CRC32 of the mid, not zero-padded);
    /// empty when unknown (live, fixtures).
    pub mid_hash: String,
    /// Posted by the viewer: inserted locally after a send, or a segment
    /// element with `attr` bit 18. Never blocked by rules, never dropped by
    /// layout, drawn with a frame.
    pub own: bool,
    /// Optional inline/big emote content (live only).
    pub rich: Option<Arc<DanmakuRich>>,
}

/// 1-based segment containing `time_ms`.
pub fn segment_index(time_ms: u32) -> u32 {
    time_ms / SEGMENT_MS + 1
}

/// Sorted, de-duplicated comments plus the set of loaded segment indexes.
#[derive(Debug, Default)]
pub struct DanmakuStore {
    items: Vec<Danmaku>,
    ids: HashSet<u64>,
    loaded: HashSet<u32>,
}

impl DanmakuStore {
    /// Merge `items` into the store. Duplicate `id`s are kept from the first insert.
    /// An empty list still marks `index` as loaded (a 304 / empty segment).
    pub fn insert_segment(&mut self, index: u32, items: Vec<Danmaku>) {
        self.loaded.insert(index);
        let mut added = false;
        for item in items {
            if self.ids.insert(item.id) {
                self.items.push(item);
                added = true;
            }
        }
        if added {
            self.items.sort_by_key(|d| (d.time_ms, d.id));
        }
    }

    /// Insert one comment (the viewer's own, just posted) without marking
    /// any segment loaded, so the segment is still fetched later; the
    /// fetched copy with the same `id` is then dropped. Returns `false` when
    /// the `id` is already present.
    pub fn insert_one(&mut self, item: Danmaku) -> bool {
        if !self.ids.insert(item.id) {
            return false;
        }
        let key = (item.time_ms, item.id);
        let at = self.items.partition_point(|d| (d.time_ms, d.id) < key);
        self.items.insert(at, item);
        true
    }

    pub fn has_segment(&self, index: u32) -> bool {
        self.loaded.contains(&index)
    }

    /// All comments in `(time_ms, id)` order.
    pub fn items(&self) -> &[Danmaku] {
        &self.items
    }

    /// Comments with `time_ms` in `[t0_ms, t1_ms)`.
    pub fn range(&self, t0_ms: u32, t1_ms: u32) -> &[Danmaku] {
        if t0_ms >= t1_ms {
            return &[];
        }
        let start = self.items.partition_point(|d| d.time_ms < t0_ms);
        let end = self.items.partition_point(|d| d.time_ms < t1_ms);
        &self.items[start..end]
    }

    /// The comment with this `(time_ms, id)` (the store's sort key).
    pub fn get(&self, time_ms: u32, id: u64) -> Option<&Danmaku> {
        let i = self
            .items
            .binary_search_by_key(&(time_ms, id), |d| (d.time_ms, d.id))
            .ok()?;
        self.items.get(i)
    }

    /// Drop everything (new page / new video).
    pub fn clear(&mut self) {
        self.items.clear();
        self.ids.clear();
        self.loaded.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u64, time_ms: u32, text: &str) -> Danmaku {
        Danmaku {
            id,
            time_ms,
            kind: Kind::Scroll,
            color: 0x00ff_ffff,
            size: 25,
            text: text.to_owned(),
            weight: 0,
            mid_hash: String::new(),
            own: false,
            rich: None,
        }
    }

    #[test]
    fn insert_one_keeps_segment_unloaded_and_dedupes() {
        let mut store = DanmakuStore::default();
        store.insert_segment(1, vec![item(1, 100, "a"), item(3, 300, "c")]);
        let mine = Danmaku {
            own: true,
            ..item(9_007_199_254_740_993, 400_000, "mine")
        };
        assert!(store.insert_one(mine.clone()));
        assert!(!store.has_segment(2), "segment 2 must still be fetched");
        assert!(!store.insert_one(mine.clone()), "same id twice");
        assert!(store.insert_one(Danmaku {
            own: true,
            ..item(2, 200, "b")
        }));
        let ids: Vec<u64> = store.items().iter().map(|d| d.id).collect();
        assert_eq!(ids, [1, 2, 3, 9_007_199_254_740_993]);

        // The segment arriving later carries the same comment (not own-flagged
        // if bit 18 were missing): the local copy wins, no duplicate.
        store.insert_segment(
            2,
            vec![
                item(9_007_199_254_740_993, 400_000, "mine"),
                item(5, 410_000, "e"),
            ],
        );
        assert!(store.has_segment(2));
        let got: Vec<(u64, bool)> = store
            .range(400_000, 500_000)
            .iter()
            .map(|d| (d.id, d.own))
            .collect();
        assert_eq!(got, [(9_007_199_254_740_993, true), (5, false)]);
    }

    #[test]
    fn get_finds_by_time_and_id() {
        let mut store = DanmakuStore::default();
        store.insert_segment(
            1,
            vec![item(2, 500, "b"), item(1, 100, "a"), item(3, 100, "c")],
        );
        assert_eq!(store.get(100, 3).map(|d| d.text.as_str()), Some("c"));
        assert_eq!(store.get(500, 2).map(|d| d.text.as_str()), Some("b"));
        assert!(store.get(100, 2).is_none());
        assert!(store.get(0, 1).is_none());
    }

    #[test]
    fn segment_index_boundaries() {
        assert_eq!(segment_index(0), 1);
        assert_eq!(segment_index(359_999), 1);
        assert_eq!(segment_index(360_000), 2);
    }

    #[test]
    fn unsorted_insert_is_queried_in_time_order() {
        let mut store = DanmakuStore::default();
        store.insert_segment(
            1,
            vec![item(2, 500, "b"), item(1, 100, "a"), item(3, 100, "c")],
        );
        let ids: Vec<u64> = store.range(0, 1000).iter().map(|d| d.id).collect();
        assert_eq!(ids, [1, 3, 2]);
    }

    #[test]
    fn range_is_half_open() {
        let mut store = DanmakuStore::default();
        store.insert_segment(
            1,
            vec![item(1, 100, "a"), item(2, 200, "b"), item(3, 300, "c")],
        );
        let ids = |t0, t1| store.range(t0, t1).iter().map(|d| d.id).collect::<Vec<_>>();
        assert_eq!(ids(200, 300), [2]);
        assert_eq!(ids(200, 301), [2, 3]);
        assert_eq!(ids(100, 100), Vec::<u64>::new());
        assert_eq!(ids(100, 101), [1]);
        assert_eq!(ids(0, 100), Vec::<u64>::new());
        assert_eq!(ids(300, 1000), [3]);
    }

    #[test]
    fn merge_deduplicates_by_id() {
        let mut store = DanmakuStore::default();
        store.insert_segment(1, vec![item(1, 10, "a"), item(2, 20, "b")]);
        store.insert_segment(2, vec![item(2, 20, "b-dup"), item(3, 30, "c")]);
        assert!(store.has_segment(1));
        assert!(store.has_segment(2));
        let got: Vec<(u64, &str)> = store
            .range(0, 100)
            .iter()
            .map(|d| (d.id, d.text.as_str()))
            .collect();
        assert_eq!(got, [(1, "a"), (2, "b"), (3, "c")]);
    }

    #[test]
    fn empty_segment_is_still_loaded() {
        let mut store = DanmakuStore::default();
        store.insert_segment(9, Vec::new());
        assert!(store.has_segment(9));
        assert!(!store.has_segment(1));
    }

    #[test]
    fn segment_load_order_does_not_change_layout() {
        struct CharWidth;
        impl TextMeasure for CharWidth {
            fn width(&self, text: &str, size_px: f64, _bold: bool) -> f64 {
                text.chars().count() as f64 * size_px
            }
        }
        let cfg = LayoutConfig::default();
        let a = {
            let mut s = DanmakuStore::default();
            s.insert_segment(2, vec![item(3, 400_000, "c")]);
            s.insert_segment(1, vec![item(1, 10, "a"), item(2, 20, "b")]);
            layout(s.items(), &CharWidth, &cfg)
        };
        let b = {
            let mut s = DanmakuStore::default();
            s.insert_segment(1, vec![item(1, 10, "a"), item(2, 20, "b")]);
            s.insert_segment(2, vec![item(3, 400_000, "c")]);
            layout(s.items(), &CharWidth, &cfg)
        };
        assert_eq!(a, b);
        assert_eq!(a.len(), 3);
    }

    #[test]
    fn clear_drops_items_and_loaded_set() {
        let mut store = DanmakuStore::default();
        store.insert_segment(1, vec![item(1, 10, "a")]);
        store.clear();
        assert!(!store.has_segment(1));
        assert!(store.range(0, 100).is_empty());
        store.insert_segment(1, vec![item(1, 10, "again")]);
        assert_eq!(store.range(0, 100)[0].text, "again");
    }
}
