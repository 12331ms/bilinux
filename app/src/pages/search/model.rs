//! Pagination state machine shared by every search result list.
//!
//! One [`PagedModel`] per list (keyword + filter combination): at most one
//! request in flight, a generation counter that discards late answers after
//! a `restart()`, cross-page dedup by the item's key, a streak of
//! all-duplicate batches as a fallback end detector, and the shared
//! [`ScrollTrigger`] hysteresis. The page owns the widgets; this module owns
//! every decision, so the rules are testable without a main loop.
//!
//! Endpoints signal their end differently, captured by [`EndRule`]:
//! - [`EndRule::Clamp`] (video search): past-the-end requests are clamped
//!   back to the last page, detected from the echoed page number.
//! - [`EndRule::EmptyOrNumPages`] (users, live rooms, articles): an empty
//!   `result` is the end, `numPages` a secondary precheck.
//! - [`EndRule::Reported`] (combined search): the API layer already decided.
//!
//! `end` stops the automatic fill/scroll chain but never blocks a fresh
//! [`PagedModel::begin_load`]: leaving the bottom zone and returning still
//! pulls one more page by hand, and the response sets `end` again.

use std::collections::HashSet;
use std::hash::Hash;

use bili_api::{
    AllSearchPage, ArticleItem, ArticlePage, LiveRoomItem, LiveRoomPage, LiveUserItem,
    LiveUserPage, PgcSearchItem, PgcSearchPage, SearchItem, SearchPage, UserSearchItem,
    UserSearchPage,
};

use crate::feed_model::ScrollTrigger;

/// Consecutive all-duplicate batches after which pagination stops. Covers a
/// result set that keeps looping duplicates without tripping the endpoint's
/// own end signal.
const MAX_EMPTY_BATCHES: u32 = 3;

/// How the endpoint behind a list signals that no page follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndRule {
    /// The echoed page differs from the requested one.
    Clamp,
    /// An empty raw page, or the next page would exceed `numPages`.
    EmptyOrNumPages,
    /// [`PageInfo::end`] as reported by the API layer.
    Reported,
}

/// Identifies one in-flight page request so a `restart()` during flight can
/// discard the late answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageTicket {
    pub generation: u32,
    pub page: u32,
}

/// Batch state. One request may be in flight at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Loading,
    Failed,
}

/// End-related facts of one response, whichever [`EndRule`] reads them.
#[derive(Debug, Clone, Copy, Default)]
pub struct PageInfo {
    /// Page number echoed by the server (0 = absent).
    pub echoed: u32,
    /// `numPages` (0 = unknown).
    pub num_pages: u32,
    /// The API layer's own end verdict.
    pub end: bool,
}

/// An item with a cross-page dedup key.
pub trait PagedItem {
    type Key: Hash + Eq;
    fn key(&self) -> Self::Key;
}

/// One API response page.
pub trait PagedResponse {
    type Item: PagedItem;
    fn into_parts(self) -> (PageInfo, Vec<Self::Item>);
}

#[derive(Debug)]
pub struct PagedModel<T: PagedItem> {
    rule: EndRule,
    phase: Phase,
    next_page: u32,
    generation: u32,
    seen: HashSet<T::Key>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl<T: PagedItem> PagedModel<T> {
    pub fn new(rule: EndRule) -> Self {
        Self {
            rule,
            phase: Phase::Idle,
            next_page: 1,
            generation: 0,
            seen: HashSet::new(),
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
        }
    }

    /// Begin loading the next page. Returns the ticket to hand back on
    /// completion, or `None` while a request is already in flight.
    pub fn begin_load(&mut self) -> Option<PageTicket> {
        if self.phase == Phase::Loading {
            return None;
        }
        self.phase = Phase::Loading;
        Some(PageTicket {
            generation: self.generation,
            page: self.next_page,
        })
    }

    pub fn is_loading(&self) -> bool {
        self.phase == Phase::Loading
    }

    /// Merge a page: global dedup by key, then the end rule (or a third
    /// consecutive all-duplicate batch) decides `end`. `None` means a
    /// `restart()` happened while the request was in flight.
    pub fn loaded<R>(&mut self, ticket: PageTicket, page: R) -> Option<Vec<T>>
    where
        R: PagedResponse<Item = T>,
    {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = Phase::Idle;
        let (info, items) = page.into_parts();
        let raw_empty = items.is_empty();
        let clamped = self.rule == EndRule::Clamp && info.echoed != 0 && info.echoed != ticket.page;
        // A clamped page does not exist; keep requesting the same number so
        // a manual continue after `end` retries the boundary, not beyond it.
        if !clamped {
            self.next_page = self.next_page.saturating_add(1);
        }
        let mut fresh = Vec::new();
        for item in items {
            if self.seen.insert(item.key()) {
                fresh.push(item);
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        let rule_end = match self.rule {
            EndRule::Clamp => clamped,
            EndRule::EmptyOrNumPages => {
                raw_empty || (info.num_pages > 0 && self.next_page > info.num_pages)
            }
            EndRule::Reported => info.end,
        };
        self.end = rule_end || self.empty_streak >= MAX_EMPTY_BATCHES;
        Some(fresh)
    }

    /// Mark the in-flight request failed. Loading may start again. Returns
    /// `false` for a stale ticket.
    pub fn failed(&mut self, ticket: PageTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = Phase::Failed;
        true
    }

    /// Keyword / filter change: forget every seen key, restart from page 1,
    /// and invalidate any in-flight ticket.
    pub fn restart(&mut self) {
        self.phase = Phase::Idle;
        self.next_page = 1;
        self.generation = self.generation.wrapping_add(1);
        self.seen.clear();
        self.end = false;
        self.empty_streak = 0;
        self.scroll = ScrollTrigger::new();
    }

    /// Near-bottom scroll trigger with hysteresis (see [`ScrollTrigger`]).
    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    /// Whether an unfilled viewport may pull the next page: false while a
    /// request is in flight or after the end was detected.
    pub fn can_autofill(&self) -> bool {
        !self.end && self.phase != Phase::Loading
    }

    pub fn end(&self) -> bool {
        self.end
    }
}

impl PagedItem for SearchItem {
    type Key = String;
    fn key(&self) -> String {
        self.bvid.clone()
    }
}

impl PagedItem for UserSearchItem {
    type Key = i64;
    fn key(&self) -> i64 {
        self.mid
    }
}

impl PagedItem for LiveRoomItem {
    type Key = i64;
    fn key(&self) -> i64 {
        self.room_id
    }
}

impl PagedItem for LiveUserItem {
    type Key = i64;
    fn key(&self) -> i64 {
        self.uid
    }
}

impl PagedItem for ArticleItem {
    type Key = u64;
    fn key(&self) -> u64 {
        self.cv
    }
}

impl PagedItem for PgcSearchItem {
    type Key = u64;
    fn key(&self) -> u64 {
        self.season_id
    }
}

impl PagedResponse for SearchPage {
    type Item = SearchItem;
    fn into_parts(self) -> (PageInfo, Vec<SearchItem>) {
        let info = PageInfo {
            echoed: self.page,
            ..PageInfo::default()
        };
        (info, self.items)
    }
}

impl PagedResponse for AllSearchPage {
    type Item = SearchItem;
    fn into_parts(self) -> (PageInfo, Vec<SearchItem>) {
        let info = PageInfo {
            end: self.end,
            ..PageInfo::default()
        };
        (info, self.videos)
    }
}

impl PagedResponse for UserSearchPage {
    type Item = UserSearchItem;
    fn into_parts(self) -> (PageInfo, Vec<UserSearchItem>) {
        let info = PageInfo {
            num_pages: self.num_pages,
            ..PageInfo::default()
        };
        (info, self.items)
    }
}

impl PagedResponse for LiveRoomPage {
    type Item = LiveRoomItem;
    fn into_parts(self) -> (PageInfo, Vec<LiveRoomItem>) {
        let info = PageInfo {
            num_pages: self.num_pages,
            ..PageInfo::default()
        };
        (info, self.items)
    }
}

impl PagedResponse for LiveUserPage {
    type Item = LiveUserItem;
    fn into_parts(self) -> (PageInfo, Vec<LiveUserItem>) {
        let info = PageInfo {
            num_pages: self.num_pages,
            ..PageInfo::default()
        };
        (info, self.items)
    }
}

/// Live discovery batches (`pages/live_discover.rs`): the API layer
/// decides the end (`more`).
impl PagedResponse for bili_api::LiveRoomBatch {
    type Item = LiveRoomItem;
    fn into_parts(self) -> (PageInfo, Vec<LiveRoomItem>) {
        let info = PageInfo {
            end: !self.more,
            ..PageInfo::default()
        };
        (info, self.items)
    }
}

impl PagedResponse for ArticlePage {
    type Item = ArticleItem;
    fn into_parts(self) -> (PageInfo, Vec<ArticleItem>) {
        let info = PageInfo {
            num_pages: self.num_pages,
            ..PageInfo::default()
        };
        (info, self.items)
    }
}

impl PagedResponse for PgcSearchPage {
    type Item = PgcSearchItem;
    fn into_parts(self) -> (PageInfo, Vec<PgcSearchItem>) {
        let info = PageInfo {
            num_pages: self.num_pages,
            ..PageInfo::default()
        };
        (info, self.items)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    pub(in crate::pages::search) fn item(bvid: &str) -> SearchItem {
        SearchItem {
            bvid: bvid.to_owned(),
            title: String::new(),
            author: String::new(),
            mid: 0,
            cover: String::new(),
            duration: 0,
            view: 0,
            danmaku: None,
            like: None,
            pubdate: 0,
        }
    }

    fn page(no: u32, bvids: &[&str]) -> SearchPage {
        SearchPage {
            items: bvids.iter().map(|b| item(b)).collect(),
            page: no,
        }
    }

    fn video_model() -> PagedModel<SearchItem> {
        PagedModel::new(EndRule::Clamp)
    }

    #[test]
    fn begin_load_pages_and_blocks_in_flight() {
        let mut m = video_model();
        let t1 = m.begin_load().expect("idle");
        assert_eq!(t1.page, 1);
        assert!(m.begin_load().is_none(), "second begin must merge");
        m.loaded(t1, page(1, &["a"])).expect("fresh generation");
        let t2 = m.begin_load().expect("idle");
        assert_eq!(t2.page, 2);
    }

    #[test]
    fn loaded_dedups_across_pages() {
        let mut m = video_model();
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(1, &["a", "b", "a"])).expect("fresh");
        assert_eq!(
            fresh.iter().map(|i| i.bvid.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(2, &["b", "c"])).expect("fresh");
        assert_eq!(
            fresh.iter().map(|i| i.bvid.as_str()).collect::<Vec<_>>(),
            ["c"]
        );
    }

    #[test]
    fn clamped_page_ends_and_manual_continue_reclamps() {
        let mut m = video_model();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(1, &["a"])).expect("fresh");
        assert!(!m.end());
        // Request page 2; the server clamps back to page 1 but drift adds
        // one new card: the item lands, pagination ends.
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 2);
        let fresh = m.loaded(t, page(1, &["a", "b"])).expect("fresh");
        assert_eq!(fresh.len(), 1);
        assert!(m.end());
        assert!(!m.can_autofill(), "autofill stops at the clamp");
        // Manual continue after scrolling away and back retries the same
        // boundary page and is clamped again: still ended.
        let t = m.begin_load().expect("begin allowed after end");
        assert_eq!(t.page, 2, "clamped page number is retried, not skipped");
        let fresh = m.loaded(t, page(1, &["a", "b"])).expect("fresh");
        assert!(fresh.is_empty());
        assert!(m.end(), "re-clamp ends again");
    }

    #[test]
    fn three_duplicate_batches_end_and_productive_resets() {
        let mut m = video_model();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(1, &["a"])).expect("fresh");
        for i in 2..=3 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, page(i, &["a"])).expect("fresh");
            assert!(m.can_autofill(), "chain continues before three empties");
        }
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(4, &["a"])).expect("fresh");
        assert!(m.end(), "third duplicate batch ends");
        assert!(!m.can_autofill());
        // A productive batch clears the streak (and the end it caused).
        m.restart();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(1, &["a"])).expect("fresh");
        for i in 2..=3 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, page(i, &["a"])).expect("fresh");
        }
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(4, &["a", "b"])).expect("fresh");
        assert!(!m.end(), "productive batch resets the streak");
    }

    #[test]
    fn failed_allows_retry() {
        let mut m = video_model();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        let t = m.begin_load().expect("idle after failure");
        assert_eq!(t.page, 1, "failed page is retried");
        m.loaded(t, page(1, &["a"])).expect("fresh");
    }

    #[test]
    fn restart_discards_in_flight_and_seen() {
        // Filter change mid-flight: the late answer of the old query must
        // not land in the new result list.
        let mut m = video_model();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(1, &["a"])).expect("fresh");
        let stale = m.begin_load().expect("idle");
        m.restart();
        assert!(m.loaded(stale, page(2, &["z"])).is_none(), "stale dropped");
        assert!(!m.failed(stale));
        let fresh = m.begin_load().expect("idle");
        assert_eq!(fresh.page, 1);
        let again = m.loaded(fresh, page(1, &["a"])).expect("fresh");
        assert_eq!(again.len(), 1, "seen was cleared by restart");
        assert!(!m.end(), "restart clears the end state");
    }

    #[test]
    fn restart_clears_end_and_scroll_hysteresis() {
        let mut m = video_model();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(5, &["a"])).expect("clamped on page 1");
        assert!(m.end());
        assert!(m.scroll_should_load(3000.0, 2000.0, 1000.0));
        assert!(!m.scroll_should_load(3000.0, 2010.0, 1000.0), "cooled down");
        m.restart();
        assert!(
            m.scroll_should_load(3000.0, 2000.0, 1000.0),
            "restart clears the hysteresis"
        );
    }

    #[test]
    fn autofill_blocked_while_loading() {
        let mut m = video_model();
        let t = m.begin_load().expect("idle");
        assert!(!m.can_autofill());
        m.loaded(t, page(1, &["a"])).expect("fresh");
        assert!(m.can_autofill());
    }

    #[test]
    fn hold_at_bottom_after_append_does_not_retrigger() {
        // Appends must keep the shared hysteresis armed-down while the thumb
        // is held at the bottom (the storm the home feed fixed); productive
        // batches intentionally do not reset the trigger.
        let mut m = video_model();
        let page = 1000.0;
        assert!(m.scroll_should_load(3000.0, 2000.0, page));
        for (upper, value) in [(3850.0, 2842.0), (4700.0, 3691.0), (5550.0, 4540.0)] {
            assert!(!m.scroll_should_load(upper, value, page));
        }
        assert!(!m.scroll_should_load(5550.0, 4542.0, page), "jitter holds");
    }

    pub(in crate::pages::search) fn user(mid: i64) -> UserSearchItem {
        UserSearchItem {
            mid,
            official_type: 127,
            ..UserSearchItem::default()
        }
    }

    fn user_page(items: Vec<UserSearchItem>, num_pages: u32) -> UserSearchPage {
        UserSearchPage { items, num_pages }
    }

    fn user_model() -> PagedModel<UserSearchItem> {
        PagedModel::new(EndRule::EmptyOrNumPages)
    }

    #[test]
    fn user_begin_load_pages_and_blocks_in_flight() {
        let mut m = user_model();
        let t1 = m.begin_load().expect("idle");
        assert_eq!(t1.page, 1);
        assert!(m.begin_load().is_none(), "second begin must merge");
        m.loaded(t1, user_page(vec![user(1)], 50))
            .expect("fresh generation");
        let t2 = m.begin_load().expect("idle");
        assert_eq!(t2.page, 2);
    }

    #[test]
    fn user_loaded_dedups_mids_across_pages() {
        let mut m = user_model();
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(t, user_page(vec![user(1), user(2), user(1)], 50))
            .expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.mid).collect::<Vec<_>>(), [1, 2]);
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(t, user_page(vec![user(2), user(3)], 50))
            .expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.mid).collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn user_empty_result_ends_the_list() {
        // Past-the-end pages return code 0 with an empty result (no clamp);
        // that alone is the end, the echoed page number is not compared.
        let mut m = user_model();
        let t = m.begin_load().expect("idle");
        m.loaded(t, user_page(vec![user(1)], 3)).expect("fresh");
        assert!(!m.end(), "num_pages=3, page 1 loaded: more follow");
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, user_page(vec![], 3)).expect("fresh");
        assert!(fresh.is_empty());
        assert!(m.end(), "empty result is the end");
        assert!(!m.can_autofill());
        // A manual re-probe of the past-the-end page is answered empty and
        // keeps the list ended instead of erroring.
        let t = m.begin_load().expect("begin allowed after end");
        assert_eq!(t.page, 3);
        m.loaded(t, user_page(vec![], 3)).expect("fresh");
        assert!(m.end());
    }

    #[test]
    fn user_numpages_precheck_ends_after_last_page() {
        let mut m = user_model();
        let t = m.begin_load().expect("idle");
        m.loaded(t, user_page(vec![user(1)], 2)).expect("fresh");
        assert!(!m.end());
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 2);
        m.loaded(t, user_page(vec![user(2)], 2)).expect("fresh");
        assert!(m.end(), "num_pages=2 reached");
        assert!(!m.can_autofill());
        // An unknown count (0) never triggers the precheck.
        m.restart();
        let t = m.begin_load().expect("idle");
        m.loaded(t, user_page(vec![user(1)], 0)).expect("fresh");
        assert!(!m.end(), "num_pages unknown: empty result decides");
    }

    #[test]
    fn user_three_duplicate_batches_end() {
        let mut m = user_model();
        let t = m.begin_load().expect("idle");
        m.loaded(t, user_page(vec![user(1)], 0)).expect("fresh");
        for _ in 2..=3 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, user_page(vec![user(1)], 0)).expect("fresh");
            assert!(m.can_autofill(), "chain continues before three empties");
        }
        let t = m.begin_load().expect("idle");
        m.loaded(t, user_page(vec![user(1)], 0)).expect("fresh");
        assert!(m.end(), "third duplicate batch ends");
    }

    #[test]
    fn user_failed_allows_retry_of_same_page() {
        let mut m = user_model();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        let t = m.begin_load().expect("idle after failure");
        assert_eq!(t.page, 1, "failed page is retried");
    }

    #[test]
    fn user_restart_discards_in_flight_and_seen() {
        let mut m = user_model();
        let t = m.begin_load().expect("idle");
        m.loaded(t, user_page(vec![user(1)], 50)).expect("fresh");
        let stale = m.begin_load().expect("idle");
        m.restart();
        assert!(m.loaded(stale, user_page(vec![user(9)], 50)).is_none());
        assert!(!m.failed(stale));
        let fresh = m.begin_load().expect("idle");
        assert_eq!(fresh.page, 1);
        let again = m
            .loaded(fresh, user_page(vec![user(1)], 50))
            .expect("fresh");
        assert_eq!(again.len(), 1, "seen was cleared by restart");
        assert!(!m.end(), "restart clears the end state");
    }

    fn all_page(bvids: &[&str], end: bool) -> AllSearchPage {
        AllSearchPage {
            top_user: None,
            videos: bvids.iter().map(|b| item(b)).collect(),
            end,
        }
    }

    #[test]
    fn reported_end_follows_the_api_layer() {
        let mut m = PagedModel::<SearchItem>::new(EndRule::Reported);
        let t = m.begin_load().expect("idle");
        m.loaded(t, all_page(&["a", "b"], false)).expect("fresh");
        assert!(!m.end());
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 2, "no clamp comparison: pages always advance");
        let fresh = m.loaded(t, all_page(&["b", "c"], true)).expect("fresh");
        assert_eq!(fresh.len(), 1);
        assert!(m.end(), "reported end");
        // Duplicate streak still ends a looping result set.
        m.restart();
        let t = m.begin_load().expect("idle");
        m.loaded(t, all_page(&["a"], false)).expect("fresh");
        for _ in 0..3 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, all_page(&["a"], false)).expect("fresh");
        }
        assert!(m.end(), "three duplicate batches end");
    }

    #[test]
    fn live_and_article_pages_end_on_empty_or_numpages() {
        let room = |room_id| LiveRoomItem {
            room_id,
            uid: 0,
            uname: String::new(),
            title: String::new(),
            cover: String::new(),
            area: String::new(),
            online: 0,
            face: String::new(),
        };
        let mut m = PagedModel::<LiveRoomItem>::new(EndRule::EmptyOrNumPages);
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(
                t,
                LiveRoomPage {
                    items: vec![room(1), room(1), room(2)],
                    num_pages: 1,
                },
            )
            .expect("fresh");
        assert_eq!(fresh.len(), 2, "dedup by room id");
        assert!(m.end(), "num_pages=1 reached");

        let mut m = PagedModel::<ArticleItem>::new(EndRule::EmptyOrNumPages);
        let t = m.begin_load().expect("idle");
        m.loaded(
            t,
            ArticlePage {
                items: Vec::new(),
                num_pages: 0,
            },
        )
        .expect("fresh");
        assert!(m.end(), "empty page is the end");
    }

    #[test]
    fn live_user_pages_dedup_by_uid_and_end_on_empty_or_numpages() {
        let user = |uid| LiveUserItem {
            uid,
            uname: String::new(),
            face: String::new(),
            room_id: 0,
            is_live: false,
            attentions: 0,
            area: String::new(),
        };
        let mut m = PagedModel::<LiveUserItem>::new(EndRule::EmptyOrNumPages);
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(
                t,
                LiveUserPage {
                    items: vec![user(10), user(10), user(20)],
                    num_pages: 1,
                },
            )
            .expect("fresh");
        assert_eq!(fresh.len(), 2, "dedup by uid");
        assert!(m.end(), "num_pages=1 reached");
    }

    #[test]
    fn pgc_search_pages_dedup_by_season_id_and_end_on_empty_or_numpages() {
        let item = |season_id| PgcSearchItem {
            season_id,
            media_id: season_id + 1000,
            season_type: 1,
            season_type_name: "番剧".into(),
            title: format!("作品 {season_id}"),
            cover: String::new(),
            areas: String::new(),
            styles: String::new(),
            index_show: String::new(),
            desc: String::new(),
            pubtime: 0,
            fix_pubtime_str: String::new(),
            badge: String::new(),
            score: None,
            ep_size: 12,
        };
        let mut m = PagedModel::<PgcSearchItem>::new(EndRule::EmptyOrNumPages);
        let t1 = m.begin_load().expect("idle");
        let fresh = m
            .loaded(
                t1,
                PgcSearchPage {
                    items: vec![item(10), item(10), item(20)],
                    num_pages: 2,
                },
            )
            .expect("fresh");
        assert_eq!(fresh.len(), 2);
        assert!(!m.end());

        let t2 = m.begin_load().expect("p2");
        let fresh = m
            .loaded(
                t2,
                PgcSearchPage {
                    items: vec![item(20), item(30)],
                    num_pages: 2,
                },
            )
            .expect("fresh");
        assert_eq!(fresh.len(), 1);
        assert!(m.end(), "num_pages=2 reached");
    }
}
