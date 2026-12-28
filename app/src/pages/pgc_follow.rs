//! Pagination and follow-state updates for the two PGC lists on SpacePage.

use std::collections::HashSet;

use bili_api::{PGC_FOLLOW_PS, PgcFollowItem, PgcFollowPage as ApiFollowPage};

use crate::feed_model::ScrollTrigger;

const MAX_EMPTY_BATCHES: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgcFollowTicket {
    pub generation: u32,
    pub page: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgcFollowPhase {
    Idle,
    Loading,
    Failed,
}

/// Pagination model for the two PGC follow tabs in `SpacePage`.
#[derive(Debug)]
pub(crate) struct PgcFollowListModel {
    phase: PgcFollowPhase,
    next_page: u32,
    generation: u32,
    seen: HashSet<u64>,
    total: Option<u64>,
    count: Option<u64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl Default for PgcFollowListModel {
    fn default() -> Self {
        Self::new()
    }
}

impl PgcFollowListModel {
    pub fn new() -> Self {
        Self {
            phase: PgcFollowPhase::Idle,
            next_page: 1,
            generation: 0,
            seen: HashSet::new(),
            total: None,
            count: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
        }
    }

    fn past_last_page(&self) -> bool {
        self.total.is_some_and(|t| {
            u64::from(self.next_page.saturating_sub(1)) * u64::from(PGC_FOLLOW_PS) >= t
        })
    }

    pub fn loading(&self) -> bool {
        self.phase == PgcFollowPhase::Loading
    }

    pub fn end(&self) -> bool {
        self.end
    }

    pub fn count(&self) -> Option<u64> {
        self.count
    }

    pub fn begin_load(&mut self) -> Option<PgcFollowTicket> {
        if self.loading() || self.end {
            return None;
        }
        if self.past_last_page() {
            self.end = true;
            return None;
        }
        self.phase = PgcFollowPhase::Loading;
        Some(PgcFollowTicket {
            generation: self.generation,
            page: self.next_page,
        })
    }

    pub fn loaded(
        &mut self,
        ticket: PgcFollowTicket,
        page: ApiFollowPage,
    ) -> Option<Vec<PgcFollowItem>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = PgcFollowPhase::Idle;
        self.total = Some(page.total);
        if self.count.is_none() {
            self.count = Some(page.total);
        }
        self.next_page = self.next_page.saturating_add(1);
        let server_empty = page.items.is_empty();
        let mut fresh = Vec::new();
        for item in page.items {
            if self.seen.insert(item.season_id) {
                fresh.push(item);
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        let last = u64::from(ticket.page) * u64::from(PGC_FOLLOW_PS) >= page.total;
        self.end = last || server_empty || self.empty_streak >= MAX_EMPTY_BATCHES;
        Some(fresh)
    }

    pub fn failed(&mut self, ticket: PgcFollowTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = PgcFollowPhase::Failed;
        true
    }

    pub fn restart(&mut self) {
        self.phase = PgcFollowPhase::Idle;
        self.next_page = 1;
        self.generation = self.generation.wrapping_add(1);
        self.seen.clear();
        self.total = None;
        self.count = None;
        self.end = false;
        self.empty_streak = 0;
        self.scroll = ScrollTrigger::new();
    }

    /// Remove `season_id` from `seen` (so re-following can insert again) and
    /// decrement displayed count. Returns `true` if count changed.
    pub fn note_removed(&mut self, season_id: u64) -> bool {
        let was_seen = self.seen.remove(&season_id);
        if was_seen && let Some(count) = self.count.as_mut() {
            *count = count.saturating_sub(1);
        }
        was_seen
    }

    /// Insert `season_id` into `seen` when newly added elsewhere and bump
    /// displayed count. Returns `true` when the item was not already present.
    pub fn note_added(&mut self, season_id: u64) -> bool {
        if season_id == 0 || !self.seen.insert(season_id) {
            return false;
        }
        if let Some(count) = self.count.as_mut() {
            *count = count.saturating_add(1);
        } else {
            self.count = Some(1);
        }
        true
    }

    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    pub fn can_autofill(&self) -> bool {
        !self.end && !self.loading() && !self.past_last_page()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(season_id: u64, st: u32) -> PgcFollowItem {
        PgcFollowItem {
            season_id,
            media_id: season_id * 10,
            season_type: st,
            season_type_name: if st == 1 { "番剧" } else { "电影" }.into(),
            title: format!("作品 {season_id}"),
            cover: String::new(),
            badge: String::new(),
            index_show: "全12话".into(),
            progress: String::new(),
            areas: "日本".into(),
            summary: String::new(),
            is_finish: true,
            total_count: 12,
        }
    }

    #[test]
    fn list_model_tracks_total_dedup_remove_and_readd() {
        let mut m = PgcFollowListModel::new();
        let t1 = m.begin_load().expect("p1");
        assert!(m.begin_load().is_none());
        let fresh = m
            .loaded(
                t1,
                ApiFollowPage {
                    items: vec![item(10, 1), item(10, 1), item(11, 1)],
                    page: 1,
                    page_size: PGC_FOLLOW_PS,
                    total: 35,
                },
            )
            .expect("p1 loaded");
        assert_eq!(fresh.len(), 2);
        assert_eq!(m.count(), Some(35));
        assert!(!m.end());
        assert!(m.can_autofill());

        assert!(m.note_removed(10));
        assert_eq!(m.count(), Some(34));
        assert!(m.note_added(10));
        assert!(!m.note_added(10), "duplicate add ignored");
        assert_eq!(m.count(), Some(35));

        let t2 = m.begin_load().expect("p2");
        m.loaded(
            t2,
            ApiFollowPage {
                items: vec![item(12, 1)],
                page: 2,
                page_size: PGC_FOLLOW_PS,
                total: 35,
            },
        )
        .expect("p2 loaded");
        assert!(m.end());
        assert!(!m.can_autofill());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn list_model_handles_failure_restart_and_stale_ticket() {
        let mut m = PgcFollowListModel::new();
        let t1 = m.begin_load().expect("p1");
        assert!(m.failed(t1));
        assert!(!m.loading());
        let t1_retry = m.begin_load().expect("retry");
        m.restart();
        assert!(
            m.loaded(
                t1_retry,
                ApiFollowPage {
                    items: vec![item(99, 1)],
                    page: 1,
                    page_size: PGC_FOLLOW_PS,
                    total: 1,
                },
            )
            .is_none()
        );
    }
}
