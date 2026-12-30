//! Message center pure logic: the unread bookkeeping behind the rail
//! "消息" badge and the per-tab counts ([`MsgUnread`]), the action text
//! of a message row ([`action_text`], [`like_names`]), the
//! tab labels ([`tab_label`]) and one tab's paging state ([`MsgFeed`]).
//!
//! No GTK types; the shell's `msg_alert::MsgBadge` and the messages page
//! drive it.

use std::collections::HashSet;

use bili_api::{
    LikeDetailItem, LikeDetailPage, MsgCounts, MsgCursor, MsgItem, MsgKind, MsgPage, MsgUser,
    SysMsgItem, SysMsgPage,
};

use crate::dyn_alert::badge_text;
use crate::feed_model::ScrollTrigger;

/// Likers named in a like row before 「等 N 人」.
pub const LIKE_NAMES_SHOWN: usize = 2;

/// All five tabs on the messages destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MsgTab {
    Reply,
    At,
    Like,
    SysMsg,
    Whisper,
}

impl MsgTab {
    /// Shared by the page stack and the notification action target.
    pub fn key(self) -> &'static str {
        match self {
            Self::Reply => "reply",
            Self::At => "at",
            Self::Like => "like",
            Self::SysMsg => "sys_msg",
            Self::Whisper => "whisper",
        }
    }

    pub const ALL: [MsgTab; 5] = [
        MsgTab::Reply,
        MsgTab::At,
        MsgTab::Like,
        MsgTab::SysMsg,
        MsgTab::Whisper,
    ];

    pub fn as_feed_kind(self) -> Option<MsgKind> {
        match self {
            MsgTab::Reply => Some(MsgKind::Reply),
            MsgTab::At => Some(MsgKind::At),
            MsgTab::Like => Some(MsgKind::Like),
            MsgTab::SysMsg | MsgTab::Whisper => None,
        }
    }

    pub fn index(self) -> usize {
        match self {
            MsgTab::Reply => 0,
            MsgTab::At => 1,
            MsgTab::Like => 2,
            MsgTab::SysMsg => 3,
            MsgTab::Whisper => 4,
        }
    }
}

/// Unread counts from the last check, minus the tabs viewed since.
///
/// Entering one of the first four tabs clears it locally
/// ([`MsgUnread::mark_seen`]); a new msgfeed check replaces `counts` and
/// forgets the viewed set except for the tab on screen
/// ([`MsgUnread::apply_check`]).
///
/// Private messages (`MsgTab::Whisper`) follow D3 semantics: entering the
/// tab itself does NOT clear `whisper_chat`; opening an unread conversation
/// and succeeding `whisper_ack` deducts that session's normal chat
/// `unread_count` via [`MsgUnread::consume_whisper`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MsgUnread {
    counts: MsgCounts,
    /// Seen flags for the first four tabs (`Reply`, `At`, `Like`, `SysMsg`).
    seen: [bool; 4],
    /// D3 whisper chat unread (`follow_unread + unfollow_unread`).
    whisper_chat: u32,
}

impl MsgUnread {
    /// A msgfeed check landed. `visible_tab` is the tab on screen, if any.
    /// Does not clobber `whisper_chat`.
    pub fn apply_check(&mut self, counts: MsgCounts, visible_tab: Option<MsgTab>) {
        self.counts = counts;
        self.seen = [false; 4];
        if let Some(tab) = visible_tab {
            self.mark_seen(tab);
        }
    }

    /// A whisper `single_unread` check landed (D3 `chat_unread()`).
    /// Does not clobber `counts` or `seen`.
    pub fn apply_whisper(&mut self, chat_unread: u32) {
        self.whisper_chat = chat_unread;
    }

    /// The user entered `tab`: the first four tabs read 0 until the next check;
    /// `MsgTab::Whisper` is intentionally unchanged until a session is acked.
    pub fn mark_seen(&mut self, tab: MsgTab) {
        let idx = tab.index();
        if idx < self.seen.len() {
            self.seen[idx] = true;
        }
    }

    /// Deduct a single acknowledged session's normal chat unread count
    /// (excluding `biz_msg_unread_count`), saturating at 0.
    pub fn consume_whisper(&mut self, delta: u32) {
        self.whisper_chat = self.whisper_chat.saturating_sub(delta);
    }

    /// Logout / guest: back to nothing unread.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Count shown on `tab`.
    pub fn count(&self, tab: MsgTab) -> u32 {
        match tab {
            MsgTab::Whisper => self.whisper_chat,
            other => {
                if self.seen[other.index()] {
                    0
                } else {
                    match other {
                        MsgTab::Reply => self.counts.reply,
                        MsgTab::At => self.counts.at,
                        MsgTab::Like => self.counts.like,
                        MsgTab::SysMsg => self.counts.sys_msg,
                        MsgTab::Whisper => unreachable!(),
                    }
                }
            }
        }
    }

    /// Rail badge: the sum over all five tabs.
    pub fn total(&self) -> u32 {
        MsgTab::ALL
            .into_iter()
            .fold(0u32, |sum, tab| sum.saturating_add(self.count(tab)))
    }

    /// Tab to select on entering the destination: the first with unread
    /// messages (`Reply → At → Like → SysMsg → Whisper`), else `Reply`.
    pub fn default_tab(&self) -> MsgTab {
        MsgTab::ALL
            .into_iter()
            .find(|&tab| self.count(tab) > 0)
            .unwrap_or(MsgTab::Reply)
    }
}

/// What the sender did, shown after their name (replies / @), or after
/// [`like_names`] (likes). Mirrors the web message center wording.
pub fn action_text(kind: MsgKind, item: &MsgItem) -> String {
    let business = item.business.trim();
    match kind {
        MsgKind::Reply => match business {
            "" | "评论" => "回复了我的评论".to_owned(),
            "弹幕" if item.to_my_reply => "回复了我的弹幕".to_owned(),
            other => format!("对我的{other}发表了评论"),
        },
        MsgKind::At => {
            if business.is_empty() {
                "@ 了我".to_owned()
            } else {
                format!("在{business}中 @ 了我")
            }
        }
        MsgKind::Like => {
            let what = if business.is_empty() {
                "内容"
            } else {
                business
            };
            let shown = item.users.len().min(LIKE_NAMES_SHOWN);
            let total = (item.counts as usize).max(item.users.len());
            if total > shown {
                format!("等 {total} 人赞了我的{what}")
            } else {
                format!("赞了我的{what}")
            }
        }
    }
}

/// The first [`LIKE_NAMES_SHOWN`] likers, joined by 「、」.
pub fn like_names(item: &MsgItem) -> String {
    item.users
        .iter()
        .take(LIKE_NAMES_SHOWN)
        .map(|u| u.name.as_str())
        .collect::<Vec<_>>()
        .join("、")
}

/// The first two named users; retain each user's identity for click routing.
pub fn like_shown_users(item: &MsgItem) -> Vec<&MsgUser> {
    item.users
        .iter()
        .filter(|user| !user.name.trim().is_empty())
        .take(LIKE_NAMES_SHOWN)
        .collect()
}

pub fn like_more_count(item: &MsgItem) -> Option<u32> {
    let total = item
        .counts
        .max(u32::try_from(item.users.len()).unwrap_or(u32::MAX));
    (item.id > 0 && total as usize > like_shown_users(item).len()).then_some(total)
}

/// Action suffix, without the separately clickable aggregated liker count.
pub fn like_verb(item: &MsgItem) -> String {
    let business = item.business.trim();
    format!(
        "赞了我的{}",
        if business.is_empty() {
            "内容"
        } else {
            business
        }
    )
}

/// Tab title without the count.
pub fn tab_title(tab: MsgTab) -> &'static str {
    match tab {
        MsgTab::Reply => "回复我的",
        MsgTab::At => "@ 我的",
        MsgTab::Like => "收到的赞",
        MsgTab::SysMsg => "系统通知",
        MsgTab::Whisper => "私信",
    }
}

/// Tab chip label: the title, plus the unread count when non-zero
/// (`99+` above 99).
pub fn tab_label(tab: MsgTab, count: u32) -> String {
    match badge_text(count) {
        Some(n) => format!("{} {n}", tab_title(tab)),
        None => tab_title(tab).to_owned(),
    }
}

/// Text on the right of a row when the subject has no cover: my comment
/// that was replied to / liked, else the subject title, else its desc.
pub fn subject_text(item: &MsgItem) -> &str {
    let s = &item.subject;
    [&s.reply_content, &s.title, &s.desc]
        .into_iter()
        .map(|t| t.trim())
        .find(|t| !t.is_empty())
        .unwrap_or("")
}

/// Consecutive pages without a new item after which paging stops (the
/// cursor's `is_end` is the primary end signal).
const MAX_EMPTY_BATCHES: u32 = 3;

/// Identifies one in-flight page request; a late answer from an earlier
/// generation is dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsgTicket {
    pub generation: u32,
    /// `None` = first page.
    pub cursor: Option<MsgCursor>,
}

/// Paging state of one messages tab. One request at a time; nothing is
/// requested past the end (`next == None`, a stalled cursor, or
/// [`MAX_EMPTY_BATCHES`] pages without a new id).
#[derive(Debug, Default)]
pub struct MsgFeed {
    loading: bool,
    failed: bool,
    /// The first page was requested since the last [`Self::restart`].
    started: bool,
    end: bool,
    cursor: Option<MsgCursor>,
    generation: u32,
    seen: HashSet<u64>,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl MsgFeed {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the first page was requested (it may still be in flight or
    /// have failed).
    pub fn started(&self) -> bool {
        self.started
    }

    pub fn end(&self) -> bool {
        self.end
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub(crate) fn accepts(&self, ticket: MsgTicket) -> bool {
        self.loading && ticket.generation == self.generation && ticket.cursor == self.cursor
    }

    /// Begin the next page; `None` while one is in flight or at the end.
    pub fn begin_load(&mut self) -> Option<MsgTicket> {
        if self.loading || self.end {
            return None;
        }
        self.loading = true;
        self.started = true;
        Some(MsgTicket {
            generation: self.generation,
            cursor: self.cursor,
        })
    }

    /// Merge a page: drop ids already shown, advance the cursor. `None`
    /// for a stale ticket.
    pub fn loaded(&mut self, ticket: MsgTicket, page: MsgPage) -> Option<Vec<MsgItem>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.loading = false;
        self.failed = false;
        match page.next {
            Some(next) if Some(next) != ticket.cursor => self.cursor = Some(next),
            _ => self.end = true,
        }
        let fresh: Vec<MsgItem> = page
            .items
            .into_iter()
            .filter(|item| self.seen.insert(item.id))
            .collect();
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
            if self.empty_streak >= MAX_EMPTY_BATCHES {
                self.end = true;
            }
        } else {
            self.empty_streak = 0;
        }
        Some(fresh)
    }

    /// The in-flight request failed; the same cursor may be retried.
    /// `false` for a stale ticket.
    pub fn fail(&mut self, ticket: MsgTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.loading = false;
        self.failed = true;
        true
    }

    /// Back to before the first page (refresh, logout); in-flight answers
    /// become stale.
    pub fn restart(&mut self) {
        let generation = self.generation.wrapping_add(1);
        *self = Self {
            generation,
            ..Self::default()
        };
    }

    /// Near-bottom scroll trigger with hysteresis (see [`ScrollTrigger`]).
    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    /// Whether a viewport the content does not fill may pull the next
    /// page (not after a failure: retrying is the user's call).
    pub fn can_autofill(&self) -> bool {
        self.started && !self.end && !self.loading && !self.failed
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LikeDetailTicket {
    pub generation: u32,
    pub card_id: u64,
    pub pn: u32,
    pub last_mid: i64,
}

/// One open popover's paging state, with bounded duplicate-page autofill.
#[derive(Debug)]
pub struct LikeDetailFeed {
    card_id: u64,
    loading: bool,
    failed: bool,
    started: bool,
    end: bool,
    pn: u32,
    last_mid: i64,
    generation: u32,
    seen_mids: HashSet<i64>,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl Default for LikeDetailFeed {
    fn default() -> Self {
        Self {
            card_id: 0,
            loading: false,
            failed: false,
            started: false,
            end: false,
            pn: 1,
            last_mid: 0,
            generation: 0,
            seen_mids: HashSet::new(),
            empty_streak: 0,
            scroll: ScrollTrigger::default(),
        }
    }
}

impl LikeDetailFeed {
    /// `0` closes the feed and invalidates every outstanding request.
    pub fn open(&mut self, card_id: u64) {
        *self = Self {
            card_id,
            generation: self.generation.wrapping_add(1),
            ..Self::default()
        };
    }

    pub fn begin_load(&mut self) -> Option<LikeDetailTicket> {
        if self.card_id == 0 || self.loading || self.end {
            return None;
        }
        self.loading = true;
        self.started = true;
        Some(LikeDetailTicket {
            generation: self.generation,
            card_id: self.card_id,
            pn: self.pn,
            last_mid: self.last_mid,
        })
    }

    pub(crate) fn accepts(&self, ticket: LikeDetailTicket) -> bool {
        self.loading
            && ticket.generation == self.generation
            && ticket.card_id == self.card_id
            && ticket.pn == self.pn
            && ticket.last_mid == self.last_mid
    }

    pub fn loaded(
        &mut self,
        ticket: LikeDetailTicket,
        page: LikeDetailPage,
    ) -> Option<Vec<LikeDetailItem>> {
        if !self.accepts(ticket) {
            return None;
        }
        self.loading = false;
        self.failed = false;
        let fresh: Vec<_> = page
            .items
            .into_iter()
            .filter(|item| item.user.mid > 0 && self.seen_mids.insert(item.user.mid))
            .collect();
        self.empty_streak = if fresh.is_empty() {
            self.empty_streak.saturating_add(1)
        } else {
            0
        };
        self.end = page.is_end || self.empty_streak >= MAX_EMPTY_BATCHES || self.pn == u32::MAX;
        if !self.end {
            self.pn += 1;
            self.last_mid = page.last_mid;
        }
        Some(fresh)
    }

    pub fn fail(&mut self, ticket: LikeDetailTicket) -> bool {
        if !self.accepts(ticket) {
            return false;
        }
        self.loading = false;
        self.failed = true;
        true
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn end(&self) -> bool {
        self.end
    }

    pub fn can_autofill(&self) -> bool {
        self.card_id > 0 && self.started && !self.loading && !self.failed && !self.end
    }

    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }
}

/// Identifies one in-flight system notification page request; a late answer
/// from an earlier generation is dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SysMsgTicket {
    pub generation: u32,
    /// `None` = first page.
    pub cursor: Option<u64>,
    /// True for the first page after a fresh start / refresh (used to decide
    /// whether to call `sys_msg_update_cursor` once items arrive).
    pub first_page: bool,
}

/// Paging state of the system notifications tab. One request at a time;
/// nothing is requested past the end (`next_cursor == None`, a non-decreasing
/// cursor, or [`MAX_EMPTY_BATCHES`] pages without a new id).
#[derive(Debug, Default)]
pub struct SysMsgFeed {
    loading: bool,
    failed: bool,
    started: bool,
    end: bool,
    cursor: Option<u64>,
    generation: u32,
    /// `(0, id)` when `id != 0`, else `(1, cursor)` so ids and cursors never collide.
    seen: HashSet<(u8, u64)>,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl SysMsgFeed {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn started(&self) -> bool {
        self.started
    }

    pub fn end(&self) -> bool {
        self.end
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    pub(crate) fn accepts(&self, ticket: SysMsgTicket) -> bool {
        self.loading && ticket.generation == self.generation && ticket.cursor == self.cursor
    }

    /// Begin the next page; `None` while one is in flight or at the end.
    pub fn begin_load(&mut self) -> Option<SysMsgTicket> {
        if self.loading || self.end {
            return None;
        }
        self.loading = true;
        self.started = true;
        Some(SysMsgTicket {
            generation: self.generation,
            cursor: self.cursor,
            first_page: self.cursor.is_none(),
        })
    }

    /// Merge a page: drop ids already shown, advance the cursor. `None` for a
    /// stale ticket.
    pub fn loaded(&mut self, ticket: SysMsgTicket, page: SysMsgPage) -> Option<Vec<SysMsgItem>> {
        if !self.accepts(ticket) {
            return None;
        }
        self.loading = false;
        self.failed = false;
        match page.next_cursor {
            Some(next) if next > 0 && ticket.cursor.is_none_or(|prev| next < prev) => {
                self.cursor = Some(next);
            }
            _ => self.end = true,
        }
        let fresh: Vec<SysMsgItem> = page
            .items
            .into_iter()
            .filter(|item| {
                if item.id != 0 {
                    self.seen.insert((0, item.id))
                } else if item.cursor != 0 {
                    self.seen.insert((1, item.cursor))
                } else {
                    true
                }
            })
            .collect();
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
            if self.empty_streak >= MAX_EMPTY_BATCHES {
                self.end = true;
            }
        } else {
            self.empty_streak = 0;
        }
        Some(fresh)
    }

    /// The in-flight request failed; the same cursor may be retried.
    pub fn fail(&mut self, ticket: SysMsgTicket) -> bool {
        if !self.accepts(ticket) {
            return false;
        }
        self.loading = false;
        self.failed = true;
        true
    }

    /// Back to before the first page (refresh, logout); in-flight answers
    /// become stale.
    pub fn restart(&mut self) {
        let generation = self.generation.wrapping_add(1);
        *self = Self {
            generation,
            ..Self::default()
        };
    }

    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    pub fn can_autofill(&self) -> bool {
        self.started && !self.end && !self.loading && !self.failed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::{MsgOpen, MsgSubject, MsgUser};

    fn counts(reply: u32, at: u32, like: u32, sys_msg: u32) -> MsgCounts {
        MsgCounts {
            reply,
            at,
            like,
            sys_msg,
        }
    }

    fn item(business: &str, to_my_reply: bool, users: &[&str], counts: u32) -> MsgItem {
        MsgItem {
            id: 1,
            time: 0,
            users: users
                .iter()
                .enumerate()
                .map(|(i, name)| MsgUser {
                    mid: i as i64 + 1,
                    name: (*name).to_owned(),
                    face: String::new(),
                })
                .collect(),
            counts,
            item_type: "reply".to_owned(),
            business: business.to_owned(),
            business_id: 1,
            to_my_reply,
            content: String::new(),
            subject: MsgSubject::default(),
            open: MsgOpen::Unsupported,
        }
    }

    #[test]
    fn unread_sums_unseen_tabs() {
        let mut u = MsgUnread::default();
        assert_eq!(u.total(), 0);
        u.apply_check(counts(3, 1, 7, 4), None);
        assert_eq!(u.total(), 15);
        u.mark_seen(MsgTab::Like);
        assert_eq!(u.count(MsgTab::Like), 0);
        assert_eq!(u.count(MsgTab::Reply), 3);
        assert_eq!(u.count(MsgTab::SysMsg), 4);
        assert_eq!(u.total(), 8);
        u.mark_seen(MsgTab::Like);
        assert_eq!(u.total(), 8, "idempotent");
        u.mark_seen(MsgTab::SysMsg);
        assert_eq!(u.count(MsgTab::SysMsg), 0);
        assert_eq!(u.total(), 4);
    }

    #[test]
    fn new_check_forgets_seen_except_visible_tab() {
        let mut u = MsgUnread::default();
        u.apply_check(counts(3, 1, 7, 2), None);
        u.mark_seen(MsgTab::Reply);
        u.mark_seen(MsgTab::At);
        u.mark_seen(MsgTab::SysMsg);
        u.apply_check(counts(2, 5, 1, 6), Some(MsgTab::At));
        assert_eq!(u.count(MsgTab::Reply), 2, "seen set reset");
        assert_eq!(u.count(MsgTab::At), 0, "visible tab reads 0");
        assert_eq!(u.count(MsgTab::Like), 1);
        assert_eq!(u.count(MsgTab::SysMsg), 6);
        assert_eq!(u.total(), 9);
        u.apply_check(counts(1, 0, 0, 3), Some(MsgTab::SysMsg));
        assert_eq!(u.count(MsgTab::SysMsg), 0, "visible sys tab reads 0");
        assert_eq!(u.total(), 1);
        u.clear();
        assert_eq!(u.total(), 0);
        assert_eq!(u, MsgUnread::default());
    }

    #[test]
    fn total_saturates() {
        let mut u = MsgUnread::default();
        u.apply_check(counts(u32::MAX, 1, 1, 1), None);
        assert_eq!(u.total(), u32::MAX);
    }

    #[test]
    fn default_tab_is_first_unread_else_reply() {
        let mut u = MsgUnread::default();
        assert_eq!(u.default_tab(), MsgTab::Reply);
        u.apply_whisper(3);
        assert_eq!(u.default_tab(), MsgTab::Whisper);
        u.apply_check(counts(0, 0, 0, 5), None);
        assert_eq!(u.default_tab(), MsgTab::SysMsg);
        u.apply_check(counts(0, 0, 4, 5), None);
        assert_eq!(u.default_tab(), MsgTab::Like);
        u.apply_check(counts(0, 2, 4, 5), None);
        assert_eq!(u.default_tab(), MsgTab::At);
        u.mark_seen(MsgTab::At);
        assert_eq!(u.default_tab(), MsgTab::Like, "seen tabs skipped");
        u.mark_seen(MsgTab::Like);
        assert_eq!(u.default_tab(), MsgTab::SysMsg);
        u.mark_seen(MsgTab::SysMsg);
        assert_eq!(u.default_tab(), MsgTab::Whisper);
        u.consume_whisper(3);
        assert_eq!(u.default_tab(), MsgTab::Reply);
        u.apply_check(counts(1, 2, 4, 5), None);
        assert_eq!(u.default_tab(), MsgTab::Reply);
    }

    #[test]
    fn whisper_d3_unread_not_cleared_on_tab_enter_and_deducts_saturating() {
        let mut u = MsgUnread::default();
        u.apply_check(counts(1, 0, 0, 2), None);
        u.apply_whisper(5);
        assert_eq!(u.count(MsgTab::Whisper), 5);
        assert_eq!(u.total(), 8);

        // Entering Whisper tab must NOT clear whisper_chat.
        u.mark_seen(MsgTab::Whisper);
        assert_eq!(u.count(MsgTab::Whisper), 5);
        assert_eq!(u.total(), 8);

        // New msgfeed check while on Whisper preserves whisper_chat.
        u.apply_check(counts(0, 1, 0, 0), Some(MsgTab::Whisper));
        assert_eq!(u.count(MsgTab::Whisper), 5);
        assert_eq!(u.count(MsgTab::At), 1);
        assert_eq!(u.total(), 6);

        // Session ack deducts exact chat unread_count and saturates at 0.
        u.consume_whisper(2);
        assert_eq!(u.count(MsgTab::Whisper), 3);
        assert_eq!(u.total(), 4);
        u.consume_whisper(10);
        assert_eq!(u.count(MsgTab::Whisper), 0);
        assert_eq!(u.total(), 1);

        // apply_whisper does not clobber msgfeed counts or seen flags.
        u.mark_seen(MsgTab::At);
        u.apply_whisper(4);
        assert_eq!(u.count(MsgTab::At), 0);
        assert_eq!(u.count(MsgTab::Whisper), 4);
        assert_eq!(u.total(), 4);
    }

    #[test]
    fn reply_action_text_follows_web_wording() {
        let reply = |b, t| action_text(MsgKind::Reply, &item(b, t, &["A"], 1));
        assert_eq!(reply("评论", true), "回复了我的评论");
        assert_eq!(reply("", true), "回复了我的评论");
        assert_eq!(reply("视频", false), "对我的视频发表了评论");
        assert_eq!(reply("动态", false), "对我的动态发表了评论");
        assert_eq!(reply("专栏", false), "对我的专栏发表了评论");
        assert_eq!(reply("弹幕", true), "回复了我的弹幕");
        assert_eq!(reply("弹幕", false), "对我的弹幕发表了评论");
    }

    #[test]
    fn at_action_text_names_the_business() {
        let at = |b| action_text(MsgKind::At, &item(b, false, &["A"], 1));
        assert_eq!(at("动态"), "在动态中 @ 了我");
        assert_eq!(at("评论"), "在评论中 @ 了我");
        assert_eq!(at(" "), "@ 了我");
    }

    #[test]
    fn like_names_two_and_action_counts_the_rest() {
        let like = |it: &MsgItem| action_text(MsgKind::Like, it);
        let one = item("评论", false, &["A"], 1);
        assert_eq!(like_names(&one), "A");
        assert_eq!(like(&one), "赞了我的评论");

        let two = item("视频", false, &["A", "B"], 2);
        assert_eq!(like_names(&two), "A、B");
        assert_eq!(like(&two), "赞了我的视频");

        let many = item("评论", false, &["A", "B", "C"], 5);
        assert_eq!(like_names(&many), "A、B");
        assert_eq!(like(&many), "等 5 人赞了我的评论");

        let short_count = item("动态", false, &["A", "B", "C"], 1);
        assert_eq!(
            like(&short_count),
            "等 3 人赞了我的动态",
            "count never below the users shown"
        );

        let nobody = item("", false, &[], 4);
        assert_eq!(like_names(&nobody), "");
        assert_eq!(like(&nobody), "等 4 人赞了我的内容");
    }

    #[test]
    fn like_detail_shown_names_keep_independent_identities_and_skip_blanks() {
        let mut it = item("评论", false, &[" ", "A", "", "B", "C"], 10);
        let shown = like_shown_users(&it);
        assert_eq!(shown.iter().map(|u| u.mid).collect::<Vec<_>>(), [2, 4]);
        assert_eq!(like_more_count(&it), Some(10));
        assert_eq!(like_verb(&it), "赞了我的评论");
        it.id = 0;
        assert_eq!(like_more_count(&it), None);
        it = item("", false, &["A", "B"], 1);
        assert_eq!(like_more_count(&it), None);
        assert_eq!(like_verb(&it), "赞了我的内容");
    }

    fn detail_page(mids: &[i64], is_end: bool) -> LikeDetailPage {
        LikeDetailPage {
            items: mids
                .iter()
                .map(|&mid| LikeDetailItem {
                    user: MsgUser {
                        mid,
                        ..Default::default()
                    },
                    like_time: 1,
                })
                .collect(),
            last_mid: mids.last().copied().unwrap_or(0),
            is_end,
        }
    }

    #[test]
    fn like_detail_pages_deduplicate_and_stop_at_end() {
        let mut feed = LikeDetailFeed::default();
        assert!(feed.begin_load().is_none());
        feed.open(7);
        assert!(!feed.can_autofill());
        let first = feed.begin_load().unwrap();
        assert_eq!((first.card_id, first.pn, first.last_mid), (7, 1, 0));
        assert!(feed.begin_load().is_none());
        assert_eq!(
            feed.loaded(first, detail_page(&[10, 11], false))
                .unwrap()
                .len(),
            2
        );
        assert!(feed.can_autofill());
        let next = feed.begin_load().unwrap();
        assert_eq!((next.pn, next.last_mid), (2, 11));
        let fresh = feed.loaded(next, detail_page(&[11, 12], true)).unwrap();
        assert_eq!(fresh[0].user.mid, 12);
        assert!(feed.end());
        assert!(feed.begin_load().is_none());
        assert!(feed.loaded(next, detail_page(&[13], true)).is_none());
    }

    #[test]
    fn like_detail_three_duplicate_pages_end() {
        let mut feed = LikeDetailFeed::default();
        feed.open(1);
        let ticket = feed.begin_load().unwrap();
        feed.loaded(ticket, detail_page(&[10], false)).unwrap();
        for n in 1..=3 {
            let ticket = feed.begin_load().unwrap();
            assert!(
                feed.loaded(ticket, detail_page(&[10], false))
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(feed.end(), n == 3);
        }
    }

    #[test]
    fn like_detail_failure_retries_same_page_and_reopen_drops_stale_answers() {
        let mut feed = LikeDetailFeed::default();
        feed.open(1);
        let ticket = feed.begin_load().unwrap();
        feed.loaded(ticket, detail_page(&[10], false)).unwrap();
        let ticket = feed.begin_load().unwrap();
        assert!(feed.fail(ticket));
        assert!(!feed.can_autofill());
        assert_eq!(feed.begin_load(), Some(ticket));
        feed.open(2);
        let current = feed.begin_load().unwrap();
        assert!(feed.loaded(ticket, detail_page(&[11], true)).is_none());
        assert!(!feed.fail(ticket));
        assert!(feed.loading());
        feed.loaded(current, detail_page(&[10], true)).unwrap();
        feed.open(0);
        assert!(feed.begin_load().is_none());
        assert!(feed.loaded(current, detail_page(&[12], false)).is_none());
    }

    fn with_id(id: u64) -> MsgItem {
        MsgItem {
            id,
            ..item("评论", false, &["A"], 1)
        }
    }

    fn page(ids: &[u64], next: Option<(u64, i64)>) -> MsgPage {
        MsgPage {
            items: ids.iter().copied().map(with_id).collect(),
            next: next.map(|(id, time)| MsgCursor { id, time }),
        }
    }

    fn ids(items: &[MsgItem]) -> Vec<u64> {
        items.iter().map(|i| i.id).collect()
    }

    #[test]
    fn tab_label_shows_nonzero_counts() {
        assert_eq!(tab_label(MsgTab::Reply, 0), "回复我的");
        assert_eq!(tab_label(MsgTab::At, 3), "@ 我的 3");
        assert_eq!(tab_label(MsgTab::Like, 99), "收到的赞 99");
        assert_eq!(tab_label(MsgTab::Like, 100), "收到的赞 99+");
        assert_eq!(tab_label(MsgTab::SysMsg, 0), "系统通知");
        assert_eq!(tab_label(MsgTab::SysMsg, 12), "系统通知 12");
        assert_eq!(tab_label(MsgTab::Whisper, 0), "私信");
        assert_eq!(tab_label(MsgTab::Whisper, 7), "私信 7");
    }

    #[test]
    fn subject_text_prefers_my_comment_then_title_then_desc() {
        let mut it = item("评论", false, &["A"], 1);
        assert_eq!(subject_text(&it), "");
        it.subject.desc = "desc".into();
        assert_eq!(subject_text(&it), "desc");
        it.subject.title = " title ".into();
        assert_eq!(subject_text(&it), "title");
        it.subject.reply_content = "mine".into();
        assert_eq!(subject_text(&it), "mine");
        it.subject.reply_content = "  ".into();
        assert_eq!(subject_text(&it), "title", "blank skipped");
    }

    #[test]
    fn feed_pages_with_the_cursor_and_blocks_in_flight() {
        let mut f = MsgFeed::new();
        assert!(!f.started());
        assert!(!f.can_autofill(), "nothing before the first page");
        let t = f.begin_load().expect("first page");
        assert_eq!(t.cursor, None);
        assert!(f.started());
        assert!(f.begin_load().is_none(), "one request at a time");
        let fresh = f.loaded(t, page(&[3, 2], Some((2, 20)))).expect("fresh");
        assert_eq!(ids(&fresh), [3, 2]);
        assert!(f.can_autofill());
        let t = f.begin_load().expect("second page");
        assert_eq!(t.cursor, Some(MsgCursor { id: 2, time: 20 }));
        let fresh = f.loaded(t, page(&[2, 1], None)).expect("fresh");
        assert_eq!(ids(&fresh), [1], "duplicate id dropped");
        assert!(f.end());
        assert!(f.begin_load().is_none(), "nothing past the end");
        assert!(!f.can_autofill());
    }

    #[test]
    fn feed_stalled_cursor_ends() {
        let mut f = MsgFeed::new();
        let t = f.begin_load().unwrap();
        f.loaded(t, page(&[3], Some((3, 30)))).unwrap();
        let t = f.begin_load().unwrap();
        f.loaded(t, page(&[2], Some((3, 30)))).unwrap();
        assert!(f.end(), "same cursor again is the end");
    }

    #[test]
    fn feed_three_duplicate_pages_end() {
        let mut f = MsgFeed::new();
        let t = f.begin_load().unwrap();
        f.loaded(t, page(&[1], Some((1, 1)))).unwrap();
        for i in 2..=3 {
            let t = f.begin_load().unwrap();
            f.loaded(t, page(&[1], Some((i, i as i64)))).unwrap();
            assert!(!f.end(), "streak {i}");
        }
        let t = f.begin_load().unwrap();
        f.loaded(t, page(&[1], Some((9, 9)))).unwrap();
        assert!(f.end());
    }

    #[test]
    fn feed_failure_retries_the_same_cursor_without_autofill() {
        let mut f = MsgFeed::new();
        let t = f.begin_load().unwrap();
        f.loaded(t, page(&[5], Some((5, 50)))).unwrap();
        let t = f.begin_load().unwrap();
        assert!(f.fail(t));
        assert!(!f.can_autofill(), "no automatic retry");
        let retry = f.begin_load().expect("retry allowed");
        assert_eq!(retry.cursor, t.cursor);
        f.loaded(retry, page(&[4], Some((4, 40)))).unwrap();
        assert!(f.can_autofill(), "success clears the failure");
    }

    #[test]
    fn feed_restart_drops_late_answers_and_forgets_ids() {
        let mut f = MsgFeed::new();
        let stale = f.begin_load().unwrap();
        f.restart();
        assert!(!f.started() && f.begin_load().is_some());
        f.restart();
        assert!(f.loaded(stale, page(&[1], None)).is_none());
        assert!(!f.fail(stale));
        let t = f.begin_load().unwrap();
        assert_ne!(t.generation, stale.generation);
        assert_eq!(t.cursor, None);
        let fresh = f.loaded(t, page(&[1], None)).unwrap();
        assert_eq!(ids(&fresh), [1]);
        f.restart();
        let t = f.begin_load().unwrap();
        assert_eq!(
            ids(&f.loaded(t, page(&[1], None)).unwrap()),
            [1],
            "seen cleared"
        );
    }

    fn sys_item(id: u64, cursor: u64) -> SysMsgItem {
        SysMsgItem {
            id,
            cursor,
            title: "通知".into(),
            text: "正文".into(),
            spans: vec![],
            time_at: "2026-12-22 10:00:00".into(),
        }
    }

    fn sys_page(ids: &[(u64, u64)], next_cursor: Option<u64>) -> SysMsgPage {
        SysMsgPage {
            items: ids.iter().map(|&(id, c)| sys_item(id, c)).collect(),
            next_cursor,
        }
    }

    #[test]
    fn sys_feed_pages_dedups_and_tracks_first_page() {
        let mut f = SysMsgFeed::new();
        assert!(!f.started());
        assert!(!f.can_autofill());
        let t1 = f.begin_load().expect("first page");
        assert!(t1.first_page);
        assert_eq!(t1.cursor, None);
        assert!(f.begin_load().is_none());
        let fresh = f
            .loaded(t1, sys_page(&[(10, 500), (9, 400)], Some(400)))
            .expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.id).collect::<Vec<_>>(), [10, 9]);
        assert!(f.can_autofill());
        let t2 = f.begin_load().expect("second page");
        assert!(!t2.first_page);
        assert_eq!(t2.cursor, Some(400));
        let fresh = f
            .loaded(t2, sys_page(&[(9, 400), (8, 300)], None))
            .expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.id).collect::<Vec<_>>(), [8]);
        assert!(f.end());
        assert!(f.begin_load().is_none());
    }

    #[test]
    fn sys_feed_non_decreasing_cursor_and_empty_streak_stop() {
        let mut f = SysMsgFeed::new();
        let t1 = f.begin_load().unwrap();
        f.loaded(t1, sys_page(&[(1, 500)], Some(500))).unwrap();
        let t2 = f.begin_load().unwrap();
        f.loaded(t2, sys_page(&[(2, 500)], Some(500))).unwrap();
        assert!(f.end(), "non-decreasing cursor ends");

        let mut f = SysMsgFeed::new();
        let t1 = f.begin_load().unwrap();
        f.loaded(t1, sys_page(&[(1, 1000)], Some(900))).unwrap();
        for (i, next) in [800u64, 700, 600].into_iter().enumerate() {
            let t = f.begin_load().unwrap();
            assert!(
                f.loaded(t, sys_page(&[(1, next)], Some(next)))
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(f.end(), i == 2);
        }
    }

    #[test]
    fn sys_feed_failure_retries_first_page_and_restart_drops_stale() {
        let mut f = SysMsgFeed::new();
        let t1 = f.begin_load().unwrap();
        assert!(t1.first_page);
        assert!(f.fail(t1));
        assert!(!f.can_autofill());
        let retry = f.begin_load().unwrap();
        assert!(retry.first_page);
        assert_eq!(retry.cursor, None);
        f.restart();
        assert!(f.loaded(retry, sys_page(&[(1, 100)], None)).is_none());
        assert!(!f.fail(retry));
        let t2 = f.begin_load().unwrap();
        assert_ne!(t2.generation, retry.generation);
        assert!(t2.first_page);
    }

    #[test]
    fn sys_feed_dedups_zero_id_items_by_cursor_without_colliding_with_ids() {
        let mut f = SysMsgFeed::new();
        let t1 = f.begin_load().unwrap();
        let fresh = f
            .loaded(t1, sys_page(&[(500, 900), (0, 500), (0, 500)], Some(400)))
            .unwrap();
        assert_eq!(fresh.len(), 2);
        assert_eq!(fresh[0].id, 500);
        assert_eq!(fresh[1].id, 0);
        assert_eq!(fresh[1].cursor, 500);
    }
}
