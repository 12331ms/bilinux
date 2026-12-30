//! Pure private-message (whisper) state machines and formatting helpers.
//!
//! No GTK widgets live here: `WhisperSessionListModel` manages left-column
//! session paging, deduplication, pinned-first sorting and user-card caching;
//! `WhisperChatModel` manages right-column conversation history paging,
//! generation guards and read-ack deduplication.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use bili_api::{
    WhisperBody, WhisperFetchCursor, WhisperMsg, WhisperMsgPage, WhisperSession,
    WhisperSessionFilter, WhisperSessionPage, WhisperUserCard,
};
use gtk4::glib;

use crate::feed_model::ScrollTrigger;

/// Consecutive pages without any unseen session after which paging stops.
const MAX_EMPTY_BATCHES: u32 = 3;

/// Minimum timestamp gap (seconds) between consecutive messages before showing
/// a centered time divider.
pub const TIME_DIVIDER_GAP_SECS: i64 = 300;

/// Server window (seconds) during which the sender can withdraw a message.
pub const WHISPER_WITHDRAW_WINDOW_SECS: i64 = 120;

const MAX_API_ERROR_CHARS: usize = 120;

/// Map a `bili_api::Error` from whisper write/management calls to concise
/// Chinese user-facing toast text.
pub fn whisper_write_error_text(err: &bili_api::Error) -> String {
    match err {
        bili_api::Error::NotLoggedIn => "请先登录".to_owned(),
        bili_api::Error::CsrfInvalid { .. } => "登录状态已失效，请重新登录".to_owned(),
        bili_api::Error::RateLimited { .. } => "操作过于频繁，请稍后再试".to_owned(),
        bili_api::Error::Blocked { .. } | bili_api::Error::RiskVerification { .. } => {
            "触发安全风控，请稍后再试或到网页端确认".to_owned()
        }
        bili_api::Error::Api { code, message, .. } => match *code {
            -800 | 21_015 | 23_009 => "需要先绑定手机号才能发送私信".to_owned(),
            21_007 => "消息内容过长，请精简后再试".to_owned(),
            21_020 => "发送过于频繁，请稍后再试".to_owned(),
            21_026 => "不能给自己发送私信".to_owned(),
            21_037 => "图片地址无效，请重新上传后再试".to_owned(),
            21_041 => "发送超过 2 分钟，无法撤回".to_owned(),
            21_042 => "该消息已撤回".to_owned(),
            21_046 => "24 小时内发送次数已达上限".to_owned(),
            21_047 => "对方回复前最多发送 1 条消息".to_owned(),
            25_003 => "对方隐私设置限制，无法发送私信".to_owned(),
            25_005 => "已将对方加入黑名单，无法发送私信".to_owned(),
            1_600_001 => "触发安全验证，请前往网页或 APP 确认".to_owned(),
            _ => {
                let trimmed = message.trim();
                if trimmed.is_empty() {
                    "操作失败，请稍后重试".to_owned()
                } else {
                    let mut chars = trimmed.chars();
                    let head: String = chars.by_ref().take(MAX_API_ERROR_CHARS).collect();
                    if chars.next().is_some() {
                        format!("{head}…")
                    } else {
                        head
                    }
                }
            }
        },
        other if other.is_timeout() => "请求超时，请稍后重试".to_owned(),
        _ => "操作失败，请稍后重试".to_owned(),
    }
}

/// Resolved display profile for a whisper session (either an official assistant
/// from `account_info` or a normal user enriched via `user/cards`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionProfile {
    pub name: String,
    pub avatar_url: String,
    pub is_official: bool,
    pub official_type: i32,
    pub official_title: String,
    pub vip_nickname_color: String,
    pub can_open_space: bool,
}

/// Resolve display metadata for `session` given cached user cards and the set
/// of already-queried normal user uids.
pub fn resolve_profile(
    session: &WhisperSession,
    cards: &HashMap<u64, WhisperUserCard>,
    queried_uids: &HashSet<u64>,
) -> SessionProfile {
    if let Some(info) = &session.account_info {
        let name = if info.name.trim().is_empty() {
            format!("官方助手 {}", session.talker_id)
        } else {
            info.name.clone()
        };
        return SessionProfile {
            name,
            avatar_url: info.pic_url.clone(),
            is_official: true,
            official_type: 1,
            official_title: String::new(),
            vip_nickname_color: String::new(),
            can_open_space: false,
        };
    }
    if let Some(card) = cards.get(&session.talker_id) {
        let name = if card.name.trim().is_empty() {
            format!("用户 {}", session.talker_id)
        } else {
            card.name.clone()
        };
        let vip_nickname_color = if card.vip_status == 1 {
            card.vip_nickname_color.clone()
        } else {
            String::new()
        };
        return SessionProfile {
            name,
            avatar_url: card.face.clone(),
            is_official: card.official_role > 0 || card.official_type >= 0,
            official_type: card.official_type,
            official_title: card.official_title.clone(),
            vip_nickname_color,
            can_open_space: session.talker_id > 0 && i64::try_from(session.talker_id).is_ok(),
        };
    }
    if session.system_msg_type != 0 {
        return SessionProfile {
            name: format!("系统消息 {}", session.talker_id),
            avatar_url: String::new(),
            is_official: true,
            official_type: 1,
            official_title: String::new(),
            vip_nickname_color: String::new(),
            can_open_space: false,
        };
    }
    if queried_uids.contains(&session.talker_id) {
        return SessionProfile {
            name: "已注销用户".to_owned(),
            avatar_url: String::new(),
            is_official: false,
            official_type: -1,
            official_title: String::new(),
            vip_nickname_color: String::new(),
            can_open_space: false,
        };
    }
    SessionProfile {
        name: format!("用户 {}", session.talker_id),
        avatar_url: String::new(),
        is_official: false,
        official_type: -1,
        official_title: String::new(),
        vip_nickname_color: String::new(),
        can_open_space: false,
    }
}

/// Canonical sidebar ordering: pinned (`top_ts > 0`) first ordered by `top_ts`
/// descending, then `session_ts` descending, then `talker_id` ascending for
/// deterministic tie-breaking.
pub fn session_sort_cmp(a: &WhisperSession, b: &WhisperSession) -> Ordering {
    let a_pinned = a.top_ts > 0;
    let b_pinned = b.top_ts > 0;
    b_pinned
        .cmp(&a_pinned)
        .then_with(|| b.top_ts.cmp(&a.top_ts))
        .then_with(|| b.session_ts.cmp(&a.session_ts))
        .then_with(|| a.talker_id.cmp(&b.talker_id))
}

/// Identifies one in-flight `get_sessions` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WhisperSessionTicket {
    pub generation: u32,
    pub filter: WhisperSessionFilter,
    pub end_ts: Option<u64>,
}

/// Left-column whisper session list paging, deduplication and user-card cache.
#[derive(Debug, Default)]
pub struct WhisperSessionListModel {
    filter: WhisperSessionFilter,
    generation: u32,
    loading: bool,
    refreshing_top: bool,
    failed: bool,
    started: bool,
    end: bool,
    end_ts: Option<u64>,
    seen_talkers: HashSet<u64>,
    ephemeral_talkers: HashSet<u64>,
    empty_streak: u32,
    scroll: ScrollTrigger,
    cards: HashMap<u64, WhisperUserCard>,
    queried_uids: HashSet<u64>,
    sessions: Vec<WhisperSession>,
}

impl WhisperSessionListModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn filter(&self) -> WhisperSessionFilter {
        self.filter
    }

    pub fn started(&self) -> bool {
        self.started
    }

    pub fn loading(&self) -> bool {
        self.loading
    }

    pub fn end(&self) -> bool {
        self.end
    }

    pub fn sessions(&self) -> &[WhisperSession] {
        &self.sessions
    }

    #[cfg(test)]
    pub fn cards(&self) -> &HashMap<u64, WhisperUserCard> {
        &self.cards
    }

    #[cfg(test)]
    pub fn queried_uids(&self) -> &HashSet<u64> {
        &self.queried_uids
    }

    /// Snapshot of already-queried user uids for worker-side card prefetching.
    pub fn queried_uids_snapshot(&self) -> HashSet<u64> {
        self.queried_uids.clone()
    }

    /// Switch `All` / `Unfollow` filter; resets paging while preserving the
    /// user-card cache. Returns `true` if the filter actually changed.
    pub fn set_filter(&mut self, filter: WhisperSessionFilter) -> bool {
        if self.filter == filter {
            return false;
        }
        self.filter = filter;
        self.restart();
        true
    }

    pub fn accepts(&self, ticket: WhisperSessionTicket) -> bool {
        self.loading
            && ticket.generation == self.generation
            && ticket.filter == self.filter
            && ticket.end_ts == self.end_ts
    }

    /// Begin fetching the next page of sessions.
    pub fn begin_load(&mut self) -> Option<WhisperSessionTicket> {
        if self.loading || self.end {
            return None;
        }
        self.loading = true;
        self.started = true;
        Some(WhisperSessionTicket {
            generation: self.generation,
            filter: self.filter,
            end_ts: self.end_ts,
        })
    }

    /// Merge a fetched page: deduplicates by `talker_id`, guards against
    /// non-decreasing `end_ts`, caps consecutive empty batches, and maintains
    /// pinned-first sorted order in `self.sessions`. Returns newly added
    /// sessions (or `None` if `ticket` is stale).
    pub fn loaded(
        &mut self,
        ticket: WhisperSessionTicket,
        page: WhisperSessionPage,
    ) -> Option<Vec<WhisperSession>> {
        if !self.accepts(ticket) {
            return None;
        }
        self.loading = false;
        self.failed = false;
        match page.next_end_ts {
            Some(next) if page.has_more && next > 0 && ticket.end_ts.is_none_or(|p| next < p) => {
                self.end_ts = Some(next);
            }
            _ => self.end = true,
        }
        let mut fresh: Vec<WhisperSession> = Vec::new();
        for s in page.sessions {
            if s.talker_id == 0 {
                continue;
            }
            if self.ephemeral_talkers.remove(&s.talker_id) {
                if let Some(slot) = self
                    .sessions
                    .iter_mut()
                    .find(|x| x.talker_id == s.talker_id)
                {
                    *slot = s.clone();
                } else {
                    self.sessions.push(s.clone());
                }
                self.seen_talkers.insert(s.talker_id);
                fresh.push(s);
            } else if self.seen_talkers.insert(s.talker_id) {
                self.sessions.push(s.clone());
                fresh.push(s);
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
            if self.empty_streak >= MAX_EMPTY_BATCHES {
                self.end = true;
            }
        } else {
            self.empty_streak = 0;
            self.sessions.sort_by(session_sort_cmp);
        }
        Some(fresh)
    }

    /// Refresh page one independently of the older-page cursor. A regular
    /// first page in flight already covers this request.
    pub fn begin_refresh_top(&mut self) -> Option<WhisperSessionTicket> {
        if !self.started || self.refreshing_top || (self.loading && self.end_ts.is_none()) {
            return None;
        }
        self.refreshing_top = true;
        Some(WhisperSessionTicket {
            generation: self.generation,
            filter: self.filter,
            end_ts: None,
        })
    }

    /// Return the user IDs needing cards. Even a failed request releases its
    /// own guard, but never a newer filter or identity's guard.
    pub fn finish_refresh_top(
        &mut self,
        ticket: WhisperSessionTicket,
        page: Option<WhisperSessionPage>,
    ) -> Option<Vec<u64>> {
        if !self.refreshing_top
            || self.generation != ticket.generation
            || self.filter != ticket.filter
        {
            return None;
        }
        self.refreshing_top = false;
        let page = page?;
        let missing = self.missing_card_uids(&page.sessions);
        for mut incoming in page.sessions {
            let id = incoming.talker_id;
            if id == 0 {
                continue;
            }
            if let Some(current) = self.session_by_id(id) {
                // A chat append or ack can win the race against get_sessions.
                if current.max_seqno > incoming.max_seqno {
                    incoming.max_seqno = current.max_seqno;
                    incoming.session_ts = current.session_ts;
                    incoming.last_msg.clone_from(&current.last_msg);
                }
                if current.ack_seqno > incoming.ack_seqno && current.ack_seqno >= incoming.max_seqno
                {
                    incoming.ack_seqno = current.ack_seqno;
                    incoming.unread_count = 0;
                    incoming.biz_msg_unread_count = 0;
                }
            }
            self.replace_session(incoming, false);
        }
        self.sessions.sort_by(session_sort_cmp);
        Some(missing)
    }

    /// Mark the in-flight page request failed so the same cursor can be retried.
    pub fn fail(&mut self, ticket: WhisperSessionTicket) -> bool {
        if !self.accepts(ticket) {
            return false;
        }
        self.loading = false;
        self.failed = true;
        true
    }

    /// Reset paging state and loaded sessions (refresh / filter switch) while
    /// keeping cached user cards.
    pub fn restart(&mut self) {
        self.refreshing_top = false;
        self.generation = self.generation.wrapping_add(1);
        self.loading = false;
        self.failed = false;
        self.started = false;
        self.end = false;
        self.end_ts = None;
        self.seen_talkers.clear();
        self.ephemeral_talkers.clear();
        self.empty_streak = 0;
        self.scroll = ScrollTrigger::default();
        self.sessions.clear();
    }

    /// Full reset on logout or account switch, including user-card cache.
    pub fn clear_identity(&mut self) {
        let generation = self.generation.wrapping_add(1);
        *self = Self {
            generation,
            ..Self::default()
        };
    }

    /// Normal user uids in `batch` that still need a `whisper_user_cards` lookup.
    /// Lightweight hints inserted by [`Self::seed_profile_hint`] are not marked
    /// in `queried_uids`, so they still enrich with full avatar / verified data.
    pub fn missing_card_uids(&self, batch: &[WhisperSession]) -> Vec<u64> {
        let mut seen = HashSet::new();
        batch
            .iter()
            .filter(|s| {
                s.talker_id > 0
                    && s.system_msg_type == 0
                    && s.account_info.is_none()
                    && !self.queried_uids.contains(&s.talker_id)
                    && seen.insert(s.talker_id)
            })
            .map(|s| s.talker_id)
            .collect()
    }

    /// Store fetched user cards and mark every requested uid as queried (so
    /// deleted/missing accounts are not re-fetched). Returns the set of loaded
    /// session `talker_id`s whose display profile should be refreshed.
    pub fn record_cards(
        &mut self,
        requested: &[u64],
        fetched: HashMap<u64, WhisperUserCard>,
    ) -> HashSet<u64> {
        let mut affected = HashSet::new();
        for &uid in requested {
            self.queried_uids.insert(uid);
            if self.seen_talkers.contains(&uid) {
                affected.insert(uid);
            }
        }
        for (mid, card) in fetched {
            self.queried_uids.insert(mid);
            self.cards.insert(mid, card);
            if self.seen_talkers.contains(&mid) {
                affected.insert(mid);
            }
        }
        affected
    }

    /// Resolve profile for a session using this model's card cache.
    pub fn profile_of(&self, session: &WhisperSession) -> SessionProfile {
        resolve_profile(session, &self.cards, &self.queried_uids)
    }

    /// Look up one loaded session by `talker_id`.
    pub fn session_by_id(&self, talker_id: u64) -> Option<&WhisperSession> {
        self.sessions.iter().find(|s| s.talker_id == talker_id)
    }

    /// Clear unread counters on `talker_id` after `whisper_ack` succeeds.
    /// Returns the previous `(unread_count, biz_msg_unread_count)` if found.
    pub fn clear_session_unread(&mut self, talker_id: u64, ack_seqno: u64) -> Option<(u32, u32)> {
        let s = self
            .sessions
            .iter_mut()
            .find(|s| s.talker_id == talker_id)?;
        if s.max_seqno > ack_seqno {
            return Some((0, 0));
        }
        s.ack_seqno = s.ack_seqno.max(ack_seqno);
        let prev = (s.unread_count, s.biz_msg_unread_count);
        s.unread_count = 0;
        s.biz_msg_unread_count = 0;
        Some(prev)
    }

    /// Whether `talker_id` currently represents a locally-synthesized
    /// unsent conversation (from space page "发私信" when never chatted).
    pub fn is_ephemeral(&self, talker_id: u64) -> bool {
        self.ephemeral_talkers.contains(&talker_id)
    }

    /// Seed a lightweight user profile hint (e.g. from space page metadata)
    /// when no user card is cached yet so the session row renders immediately
    /// without flickering a numeric uid fallback.
    pub fn seed_profile_hint(&mut self, talker_id: u64, name: String, face: String) {
        let trimmed = name.trim();
        if talker_id == 0 || trimmed.is_empty() || self.cards.contains_key(&talker_id) {
            return;
        }
        self.cards.insert(
            talker_id,
            WhisperUserCard {
                mid: talker_id,
                name: trimmed.to_owned(),
                face,
                official_type: -1,
                ..WhisperUserCard::default()
            },
        );
    }

    /// Insert or update a session by `talker_id`, track or clear its ephemeral
    /// flag, and maintain pinned-first sorted order.
    pub fn upsert_session(&mut self, session: WhisperSession, ephemeral: bool) -> bool {
        let id = session.talker_id;
        if id == 0 {
            return false;
        }
        self.replace_session(session, ephemeral);
        self.sessions.sort_by(session_sort_cmp);
        true
    }

    fn replace_session(&mut self, session: WhisperSession, ephemeral: bool) {
        let id = session.talker_id;
        if ephemeral {
            self.ephemeral_talkers.insert(id);
        } else {
            self.ephemeral_talkers.remove(&id);
        }
        if self.seen_talkers.insert(id) {
            self.sessions.push(session);
        } else if let Some(slot) = self.sessions.iter_mut().find(|s| s.talker_id == id) {
            *slot = session;
        } else {
            self.sessions.push(session);
        }
    }

    /// Apply a pin/unpin mutation and re-sort the session list.
    pub fn apply_top(&mut self, talker_id: u64, pinned: bool, now_us: u64) -> bool {
        let Some(s) = self.sessions.iter_mut().find(|s| s.talker_id == talker_id) else {
            return false;
        };
        s.top_ts = if pinned { now_us.max(1) } else { 0 };
        self.sessions.sort_by(session_sort_cmp);
        true
    }

    /// Apply a do-not-disturb toggle to an existing session.
    pub fn apply_dnd(&mut self, talker_id: u64, dnd: bool) -> bool {
        let Some(s) = self.sessions.iter_mut().find(|s| s.talker_id == talker_id) else {
            return false;
        };
        s.is_dnd = dnd;
        true
    }

    /// Restore an absent session in canonical pinned-first order.
    pub fn restore_session(&mut self, session: WhisperSession) -> bool {
        if !self.seen_talkers.insert(session.talker_id) {
            return false;
        }
        self.sessions.push(session);
        self.sessions.sort_by(session_sort_cmp);
        true
    }

    /// Return the removed session to reconcile unread badges and active selection.
    pub fn remove_session(&mut self, talker_id: u64) -> Option<WhisperSession> {
        let pos = self
            .sessions
            .iter()
            .position(|s| s.talker_id == talker_id)?;
        let removed = self.sessions.remove(pos);
        self.seen_talkers.remove(&talker_id);
        self.ephemeral_talkers.remove(&talker_id);
        Some(removed)
    }

    /// A parallel sidebar refresh may already have the exact timestamp
    /// or a newer preview. Only advance it for a message missing there.
    pub fn on_chat_append(&mut self, talker_id: u64, last: &WhisperMsg) -> bool {
        let Some(session) = self.session_by_id(talker_id) else {
            return false;
        };
        if last.msg_seqno < session.max_seqno
            || (last.msg_seqno == session.max_seqno && session.last_msg.is_some())
        {
            return false;
        }
        let ts = (last.timestamp.max(0) as u64).saturating_mul(1_000_000);
        self.on_session_sent(talker_id, last.clone(), ts)
    }

    /// Update a session after sending a message: promote ephemeral sessions,
    /// advance `session_ts`, refresh `last_msg`, and re-sort.
    pub fn on_session_sent(&mut self, talker_id: u64, last_msg: WhisperMsg, now_us: u64) -> bool {
        let Some(s) = self.sessions.iter_mut().find(|s| s.talker_id == talker_id) else {
            return false;
        };
        s.session_ts = now_us.max(s.session_ts);
        if last_msg.msg_seqno > s.max_seqno {
            s.max_seqno = last_msg.msg_seqno;
        }
        s.last_msg = Some(last_msg);
        self.ephemeral_talkers.remove(&talker_id);
        self.sessions.sort_by(session_sort_cmp);
        true
    }

    /// Update a session's `last_msg` preview in-place when that message is
    /// withdrawn, discarding the original text/image body.
    pub fn update_last_msg_recalled(&mut self, talker_id: u64, msg_key: u64) -> bool {
        if msg_key == 0 {
            return false;
        }
        let Some(s) = self.sessions.iter_mut().find(|s| s.talker_id == talker_id) else {
            return false;
        };
        let Some(last) = s.last_msg.as_mut() else {
            return false;
        };
        if last.msg_key != msg_key {
            return false;
        }
        last.msg_status = 1;
        last.body = WhisperBody::Recalled;
        true
    }

    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    pub fn can_autofill(&self) -> bool {
        self.started && !self.end && !self.loading && !self.failed
    }
}

/// Identifies one in-flight `fetch_session_msgs` request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WhisperChatTicket {
    pub generation: u32,
    pub talker_id: u64,
    pub cursor: WhisperFetchCursor,
}

/// Cached snapshot of a loaded conversation for instant re-opening.
#[derive(Debug, Clone)]
pub struct WhisperChatSnapshot {
    pub messages: Vec<WhisperMsg>,
    pub older_cursor: Option<u64>,
    pub max_seqno: Option<u64>,
    pub has_more_older: bool,
    pub acked_seqno: Option<u64>,
}

impl WhisperChatSnapshot {
    pub fn from_initial_page(page: WhisperMsgPage) -> Self {
        let mut seen = HashSet::new();
        let messages = page
            .messages
            .into_iter()
            .filter(|m| m.msg_seqno == 0 || seen.insert(m.msg_seqno))
            .collect();
        let has_more_older = page.has_more && page.min_seqno.is_some();
        Self {
            messages,
            older_cursor: page.min_seqno,
            max_seqno: page.max_seqno,
            has_more_older,
            acked_seqno: None,
        }
    }
}

/// Right-column conversation history state machine: generation guard against
/// cross-session races, `msg_seqno` deduplication, upward history pagination
/// anti-loop guard, and `update_ack` deduplication.
#[derive(Debug, Default)]
pub struct WhisperChatModel {
    talker_id: Option<u64>,
    generation: u32,
    loading_initial: bool,
    loading_older: bool,
    failed_initial: bool,
    older_cursor: Option<u64>,
    max_seqno: Option<u64>,
    has_more_older: bool,
    seen_seqnos: HashSet<u64>,
    acked_seqno: Option<u64>,
    messages: Vec<WhisperMsg>,
}

impl WhisperChatModel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn talker_id(&self) -> Option<u64> {
        self.talker_id
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    pub fn loading_initial(&self) -> bool {
        self.loading_initial
    }

    pub fn failed_initial(&self) -> bool {
        self.failed_initial
    }

    pub fn loading_older(&self) -> bool {
        self.loading_older
    }

    pub fn has_more_older(&self) -> bool {
        self.has_more_older
    }

    pub fn messages(&self) -> &[WhisperMsg] {
        &self.messages
    }

    #[cfg(test)]
    pub fn older_cursor(&self) -> Option<u64> {
        self.older_cursor
    }

    /// Whether `msg` can currently be withdrawn by the signed-in user
    /// (own normal text/image message within [`WHISPER_WITHDRAW_WINDOW_SECS`]).
    pub fn can_withdraw_msg(msg: &WhisperMsg, self_uid: Option<u64>, now_secs: i64) -> bool {
        Some(msg.sender_uid) == self_uid
            && msg.msg_status == 0
            && msg.msg_key > 0
            && matches!(
                msg.body,
                WhisperBody::Text { .. } | WhisperBody::Image { .. }
            )
            && msg.timestamp > 0
            && now_secs.saturating_sub(msg.timestamp) <= WHISPER_WITHDRAW_WINDOW_SECS
    }

    /// Open (or re-open) `talker_id`: bumps `generation`, clears previous
    /// conversation state, and returns the initial-load ticket.
    pub fn open(&mut self, talker_id: u64) -> WhisperChatTicket {
        let generation = self.generation.wrapping_add(1);
        *self = Self {
            talker_id: Some(talker_id),
            generation,
            loading_initial: true,
            ..Self::default()
        };
        WhisperChatTicket {
            generation,
            talker_id,
            cursor: WhisperFetchCursor::Initial,
        }
    }

    /// Close the active conversation (logout / deselect) and invalidate any
    /// in-flight fetches.
    pub fn close(&mut self) {
        let generation = self.generation.wrapping_add(1);
        *self = Self {
            generation,
            ..Self::default()
        };
    }

    /// Refresh the currently open conversation, if any.
    pub fn refresh(&mut self) -> Option<WhisperChatTicket> {
        let talker_id = self.talker_id?;
        Some(self.open(talker_id))
    }

    /// Begin loading an older history page above the current top message.
    pub fn begin_older(&mut self) -> Option<WhisperChatTicket> {
        if self.loading_initial || self.loading_older || !self.has_more_older {
            return None;
        }
        let talker_id = self.talker_id?;
        let end_seqno = self.older_cursor?;
        self.loading_older = true;
        Some(WhisperChatTicket {
            generation: self.generation,
            talker_id,
            cursor: WhisperFetchCursor::OlderThan(end_seqno),
        })
    }

    /// Begin fetching messages newer than `max_seqno` (or `Initial` if the
    /// session had no messages yet, e.g. right after sending the first message
    /// in a new/ephemeral conversation).
    pub fn begin_fetch_newer(&mut self) -> Option<WhisperChatTicket> {
        if self.loading_initial {
            return None;
        }
        let talker_id = self.talker_id?;
        let cursor = match self.max_seqno {
            Some(seq) => WhisperFetchCursor::NewerThan(seq),
            None => WhisperFetchCursor::Initial,
        };
        Some(WhisperChatTicket {
            generation: self.generation,
            talker_id,
            cursor,
        })
    }

    pub fn accepts(&self, ticket: WhisperChatTicket) -> bool {
        if ticket.generation != self.generation || self.talker_id != Some(ticket.talker_id) {
            return false;
        }
        match ticket.cursor {
            WhisperFetchCursor::Initial => self.loading_initial,
            WhisperFetchCursor::OlderThan(seq) => {
                self.loading_older && self.older_cursor == Some(seq)
            }
            WhisperFetchCursor::NewerThan(_) => true,
        }
    }

    /// Complete the initial conversation fetch. Returns unseen messages in
    /// chronological ascending order, or `None` if `ticket` is stale.
    pub fn finish_initial(
        &mut self,
        ticket: WhisperChatTicket,
        page: WhisperMsgPage,
    ) -> Option<Vec<WhisperMsg>> {
        if ticket.cursor != WhisperFetchCursor::Initial || !self.accepts(ticket) {
            return None;
        }
        self.loading_initial = false;
        self.failed_initial = false;
        self.max_seqno = page.max_seqno;
        self.older_cursor = page.min_seqno;
        self.has_more_older = page.has_more && page.min_seqno.is_some();
        let fresh: Vec<WhisperMsg> = page
            .messages
            .into_iter()
            .filter(|m| m.msg_seqno == 0 || self.seen_seqnos.insert(m.msg_seqno))
            .collect();
        self.messages = fresh.clone();
        Some(fresh)
    }

    /// Complete an upward older-history fetch. Guards against non-decreasing
    /// `min_seqno` so paging always terminates.
    pub fn finish_older(
        &mut self,
        ticket: WhisperChatTicket,
        page: WhisperMsgPage,
    ) -> Option<Vec<WhisperMsg>> {
        let WhisperFetchCursor::OlderThan(prev) = ticket.cursor else {
            return None;
        };
        if !self.accepts(ticket) {
            return None;
        }
        self.loading_older = false;
        match page.min_seqno {
            Some(next) if page.has_more && next > 0 && next < prev => {
                self.older_cursor = Some(next);
                self.has_more_older = true;
            }
            _ => {
                self.older_cursor = None;
                self.has_more_older = false;
            }
        }
        if let Some(max) = page.max_seqno
            && self.max_seqno.is_none_or(|cur| max > cur)
        {
            self.max_seqno = Some(max);
        }
        let fresh: Vec<WhisperMsg> = page
            .messages
            .into_iter()
            .filter(|m| m.msg_seqno == 0 || self.seen_seqnos.insert(m.msg_seqno))
            .collect();
        if !fresh.is_empty() {
            self.messages.splice(0..0, fresh.iter().cloned());
        }
        Some(fresh)
    }

    /// Apply a newer-messages fetch started by [`Self::begin_fetch_newer`]:
    /// deduplicates by `msg_seqno`, appends in ascending order, and updates
    /// `max_seqno` / `older_cursor`. Returns `None` if `ticket` is stale.
    pub fn apply_newer_page(
        &mut self,
        ticket: WhisperChatTicket,
        page: WhisperMsgPage,
    ) -> Option<Vec<WhisperMsg>> {
        if ticket.generation != self.generation || self.talker_id != Some(ticket.talker_id) {
            return None;
        }
        if matches!(ticket.cursor, WhisperFetchCursor::OlderThan(_)) {
            return None;
        }
        let was_empty = self.messages.is_empty();
        let mut fresh: Vec<WhisperMsg> = page
            .messages
            .into_iter()
            .filter(|m| m.msg_seqno == 0 || self.seen_seqnos.insert(m.msg_seqno))
            .collect();
        fresh.sort_by_key(|m| m.msg_seqno);
        if let Some(max) = page
            .max_seqno
            .or_else(|| fresh.iter().map(|m| m.msg_seqno).filter(|&s| s > 0).max())
            && self.max_seqno.is_none_or(|cur| max > cur)
        {
            self.max_seqno = Some(max);
        }
        if let Some(min) = page
            .min_seqno
            .or_else(|| fresh.iter().map(|m| m.msg_seqno).filter(|&s| s > 0).min())
            && self.older_cursor.is_none_or(|cur| min < cur)
        {
            self.older_cursor = Some(min);
        }
        if was_empty && ticket.cursor == WhisperFetchCursor::Initial {
            self.has_more_older = page.has_more && self.older_cursor.is_some();
        }
        if !fresh.is_empty() {
            self.messages.extend(fresh.iter().cloned());
        }
        Some(fresh)
    }

    /// Mark the loaded message matching `msg_key` as withdrawn in-place,
    /// dropping its original content and returning `(index, updated_msg)`.
    pub fn apply_recalled(&mut self, msg_key: u64) -> Option<(usize, WhisperMsg)> {
        if msg_key == 0 {
            return None;
        }
        let pos = self.messages.iter().position(|m| m.msg_key == msg_key)?;
        let msg = &mut self.messages[pos];
        msg.msg_status = 1;
        msg.body = WhisperBody::Recalled;
        Some((pos, msg.clone()))
    }

    /// Mark an in-flight request failed. Returns `false` for stale tickets.
    pub fn fail(&mut self, ticket: WhisperChatTicket) -> bool {
        if !self.accepts(ticket) {
            return false;
        }
        match ticket.cursor {
            WhisperFetchCursor::Initial => {
                self.loading_initial = false;
                self.failed_initial = true;
            }
            WhisperFetchCursor::OlderThan(_) => {
                self.loading_older = false;
            }
            WhisperFetchCursor::NewerThan(_) => {}
        }
        true
    }

    /// Snapshot the currently loaded conversation if it is settled and valid.
    pub fn snapshot(&self) -> Option<(u64, WhisperChatSnapshot)> {
        if self.loading_initial || self.failed_initial {
            return None;
        }
        let talker_id = self.talker_id?;
        Some((
            talker_id,
            WhisperChatSnapshot {
                messages: self.messages.clone(),
                older_cursor: self.older_cursor,
                max_seqno: self.max_seqno,
                has_more_older: self.has_more_older,
                acked_seqno: self.acked_seqno,
            },
        ))
    }

    /// Restore a cached conversation snapshot immediately without entering the
    /// initial loading state. Bumps `generation` to cancel stale requests.
    pub fn restore(&mut self, talker_id: u64, snap: WhisperChatSnapshot) -> u32 {
        let generation = self.generation.wrapping_add(1);
        let seen_seqnos = snap
            .messages
            .iter()
            .map(|m| m.msg_seqno)
            .filter(|&s| s > 0)
            .collect();
        *self = Self {
            talker_id: Some(talker_id),
            generation,
            loading_initial: false,
            loading_older: false,
            failed_initial: false,
            older_cursor: snap.older_cursor,
            max_seqno: snap.max_seqno,
            has_more_older: snap.has_more_older,
            seen_seqnos,
            acked_seqno: snap.acked_seqno,
            messages: snap.messages,
        };
        generation
    }

    /// Called only for a visible conversation with unread messages. An old
    /// snapshot must wait for the newer messages before it can be acknowledged.
    pub fn ack_target(&self, session_max: u64) -> Option<u64> {
        if self.messages.is_empty() || (self.messages.len() == 1 && self.messages[0].msg_type == 18)
        {
            return None;
        }
        let seq = self.max_seqno?;
        if seq < session_max || self.acked_seqno.is_some_and(|prev| seq <= prev) {
            return None;
        }
        Some(seq)
    }

    pub fn take_ack_target(&mut self, session_max: u64) -> Option<u64> {
        let seq = self.ack_target(session_max)?;
        self.acked_seqno = Some(seq);
        Some(seq)
    }
}

/// Whether a centered time divider should appear above a message at `curr_ts`.
pub fn should_show_time_divider(prev_ts: Option<i64>, curr_ts: i64) -> bool {
    curr_ts > 0 && prev_ts.is_none_or(|prev| curr_ts.saturating_sub(prev) >= TIME_DIVIDER_GAP_SECS)
}

/// Format a microsecond session timestamp for the left sidebar:
/// today → `HH:MM`, this year → `MM-DD`, earlier years → `YYYY-MM-DD`.
pub fn format_session_time(ts_micros: u64, now_secs: i64) -> String {
    format_session_time_in(ts_micros, now_secs, &glib::TimeZone::local())
}

fn format_session_time_in(ts_micros: u64, now_secs: i64, tz: &glib::TimeZone) -> String {
    let ts_secs = (ts_micros / 1_000_000) as i64;
    if ts_secs <= 0 {
        return String::new();
    }
    let (Some(then), Some(today)) = (datetime_in(ts_secs, tz), datetime_in(now_secs, tz)) else {
        return String::new();
    };
    let pattern = if then.ymd() == today.ymd() {
        "%H:%M"
    } else if then.year() == today.year() {
        "%m-%d"
    } else {
        "%Y-%m-%d"
    };
    then.format(pattern)
        .map(|s| s.to_string())
        .unwrap_or_default()
}

/// Format a second-precision message timestamp for a centered divider:
/// today → `HH:MM`, yesterday → `昨天 HH:MM`, this year → `MM-DD HH:MM`,
/// earlier years → `YYYY-MM-DD HH:MM`.
pub fn format_msg_time(ts_secs: i64, now_secs: i64) -> String {
    format_msg_time_in(ts_secs, now_secs, &glib::TimeZone::local())
}

fn format_msg_time_in(ts_secs: i64, now_secs: i64, tz: &glib::TimeZone) -> String {
    if ts_secs <= 0 {
        return String::new();
    }
    let (Some(then), Some(today)) = (datetime_in(ts_secs, tz), datetime_in(now_secs, tz)) else {
        return String::new();
    };
    let fmt = |p: &str| then.format(p).map(|s| s.to_string()).unwrap_or_default();
    if then.ymd() == today.ymd() {
        fmt("%H:%M")
    } else if today.add_days(-1).is_ok_and(|y| y.ymd() == then.ymd()) {
        format!("昨天 {}", fmt("%H:%M"))
    } else if then.year() == today.year() {
        fmt("%m-%d %H:%M")
    } else {
        fmt("%Y-%m-%d %H:%M")
    }
}

fn datetime_in(ts_secs: i64, tz: &glib::TimeZone) -> Option<glib::DateTime> {
    glib::DateTime::from_unix_utc(ts_secs)
        .ok()
        .and_then(|d| d.to_timezone(tz).ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::{WhisperAccountInfo, WhisperBody, WhisperTipSpan};

    fn make_session(talker_id: u64, session_ts: u64, top_ts: u64) -> WhisperSession {
        WhisperSession {
            talker_id,
            session_type: 1,
            top_ts,
            is_follow: true,
            is_dnd: false,
            session_ts,
            ack_seqno: 0,
            max_seqno: 10,
            unread_count: 2,
            biz_msg_unread_count: 1,
            system_msg_type: 0,
            account_info: None,
            last_msg: None,
            live_status: 0,
        }
    }

    fn make_msg(seqno: u64, msg_type: i32, ts: i64) -> WhisperMsg {
        WhisperMsg {
            msg_key: seqno * 100,
            msg_seqno: seqno,
            sender_uid: 100,
            receiver_id: 200,
            receiver_type: 1,
            msg_type,
            msg_status: 0,
            timestamp: ts,
            msg_source: 0,
            body: if msg_type == 18 {
                WhisperBody::SystemTip(vec![WhisperTipSpan {
                    text: "tip".into(),
                    target: None,
                }])
            } else {
                WhisperBody::Text {
                    text: format!("msg {seqno}"),
                    spans: vec![],
                }
            },
        }
    }

    #[test]
    fn session_sort_pins_first_then_session_ts_then_talker_id() {
        let mut sessions = [
            make_session(10, 500, 0),
            make_session(20, 100, 900),
            make_session(30, 800, 0),
            make_session(40, 200, 950),
            make_session(5, 500, 0),
        ];
        sessions.sort_by(session_sort_cmp);
        let ids: Vec<u64> = sessions.iter().map(|s| s.talker_id).collect();
        assert_eq!(ids, [40, 20, 30, 5, 10]);
    }

    #[test]
    fn resolve_profile_handles_official_card_deleted_and_unfetched() {
        let mut cards = HashMap::new();
        cards.insert(
            100,
            WhisperUserCard {
                mid: 100,
                name: "测试用户".into(),
                face: "https://i0.hdslb.com/a.jpg".into(),
                official_role: 1,
                official_type: 0,
                official_title: "认证".into(),
                vip_status: 1,
                vip_type: 2,
                vip_nickname_color: "#FB7299".into(),
            },
        );
        let queried: HashSet<u64> = [100, 200].into_iter().collect();

        // Official session with account_info.
        let mut official = make_session(844424930131966, 100, 0);
        official.system_msg_type = 7;
        official.account_info = Some(WhisperAccountInfo {
            name: "UP主小助手".into(),
            pic_url: "https://i0.hdslb.com/helper.png".into(),
        });
        let p_off = resolve_profile(&official, &cards, &queried);
        assert_eq!(p_off.name, "UP主小助手");
        assert!(p_off.is_official);
        assert!(!p_off.can_open_space);

        // Normal user with card.
        let p_card = resolve_profile(&make_session(100, 100, 0), &cards, &queried);
        assert_eq!(p_card.name, "测试用户");
        assert_eq!(p_card.vip_nickname_color, "#FB7299");
        assert!(p_card.can_open_space);

        // Queried but absent from cards -> deleted account fallback.
        let p_del = resolve_profile(&make_session(200, 100, 0), &cards, &queried);
        assert_eq!(p_del.name, "已注销用户");
        assert!(!p_del.can_open_space);

        // Not queried yet -> numeric fallback.
        let p_pending = resolve_profile(&make_session(300, 100, 0), &cards, &queried);
        assert_eq!(p_pending.name, "用户 300");
        assert!(!p_pending.can_open_space);
    }

    #[test]
    fn refresh_top_merges_previews_preserving_cards_and_older_paging() {
        let mut m = WhisperSessionListModel::new();
        for id in [1, 2] {
            let ticket = m.begin_load().unwrap();
            m.loaded(
                ticket,
                WhisperSessionPage {
                    sessions: vec![make_session(id, 500 - id, 0)],
                    has_more: true,
                    next_end_ts: Some(500 - id),
                },
            )
            .unwrap();
        }
        m.record_cards(
            &[1],
            HashMap::from([(
                1,
                WhisperUserCard {
                    mid: 1,
                    name: "甲".into(),
                    ..Default::default()
                },
            )]),
        );
        m.upsert_session(make_session(3, 100, 0), true);
        let older = m.begin_load().unwrap();
        let top = m.begin_refresh_top().unwrap();
        assert!(m.begin_refresh_top().is_none());
        let mut updated = make_session(1, 700, 0);
        updated.unread_count = 5;
        updated.is_dnd = true;
        updated.max_seqno = 11;
        updated.last_msg = Some(make_msg(11, 1, 700));
        let missing = m
            .finish_refresh_top(
                top,
                Some(WhisperSessionPage {
                    sessions: vec![
                        updated.clone(),
                        make_session(3, 600, 0),
                        make_session(4, 400, 900),
                    ],
                    ..Default::default()
                }),
            )
            .unwrap();
        assert_eq!(missing, [3, 4]);
        assert_eq!(
            m.sessions().iter().map(|s| s.talker_id).collect::<Vec<_>>(),
            [4, 1, 3, 2]
        );
        assert_eq!(m.session_by_id(1), Some(&updated));
        assert_eq!(m.profile_of(&updated).name, "甲");
        assert!(!m.is_ephemeral(3));
        assert_eq!(older.end_ts, Some(498));
        assert!(m.accepts(older));
        assert!(!m.end());

        let stale = m.begin_refresh_top().unwrap();
        m.set_filter(WhisperSessionFilter::Unfollow);
        assert!(
            m.finish_refresh_top(stale, Some(WhisperSessionPage::default()))
                .is_none()
        );
        assert!(m.sessions().is_empty());
    }

    #[test]
    fn refresh_top_cannot_rewind_newer_messages_or_acks() {
        let mut model = WhisperSessionListModel::new();
        let initial = model.begin_load().unwrap();
        let old_page = WhisperSessionPage {
            sessions: vec![make_session(1, 10, 0)],
            ..Default::default()
        };
        model.loaded(initial, old_page.clone()).unwrap();
        let refresh = model.begin_refresh_top().unwrap();
        let latest = make_msg(11, 1, 123);
        assert!(model.on_chat_append(1, &latest));
        assert_eq!(model.clear_session_unread(1, 10), Some((0, 0)));
        assert_eq!(model.clear_session_unread(1, 11), Some((2, 1)));
        model.finish_refresh_top(refresh, Some(old_page)).unwrap();
        assert!(!model.on_chat_append(1, &make_msg(10, 1, 122)));
        let row = model.session_by_id(1).unwrap();
        assert_eq!(row.last_msg.as_ref(), Some(&latest));
        assert_eq!(row.max_seqno, 11);
        assert_eq!(row.session_ts, 123_000_000);
        assert_eq!((row.unread_count, row.biz_msg_unread_count), (0, 0));
    }

    #[test]
    fn session_list_model_pages_dedups_caches_cards_and_clears_unread() {
        let mut m = WhisperSessionListModel::new();
        assert_eq!(m.filter(), WhisperSessionFilter::All);
        assert!(!m.started());

        let t1 = m.begin_load().expect("page 1");
        assert!(m.begin_load().is_none(), "one request at a time");
        let fresh1 = m
            .loaded(
                t1,
                WhisperSessionPage {
                    sessions: vec![make_session(1, 500, 0), make_session(2, 400, 900)],
                    has_more: true,
                    next_end_ts: Some(400),
                },
            )
            .expect("loaded 1");
        assert_eq!(fresh1.len(), 2);
        // Stored sessions sorted pinned-first.
        assert_eq!(m.sessions()[0].talker_id, 2);
        assert_eq!(m.sessions()[1].talker_id, 1);
        assert_eq!(m.missing_card_uids(&fresh1), vec![1, 2]);

        let mut fetched = HashMap::new();
        fetched.insert(
            1,
            WhisperUserCard {
                mid: 1,
                name: "甲".into(),
                ..Default::default()
            },
        );
        let affected = m.record_cards(&[1, 2], fetched);
        assert!(affected.contains(&1) && affected.contains(&2));
        // Both uid 1 (cached) and uid 2 (queried-missing) are no longer missing.
        assert!(m.missing_card_uids(&fresh1).is_empty());

        // Clear unread on session 1 returns (unread_count=2, biz_msg_unread_count=1).
        assert_eq!(m.clear_session_unread(1, 10), Some((2, 1)));
        assert_eq!(m.session_by_id(1).unwrap().unread_count, 0);
        assert_eq!(m.session_by_id(1).unwrap().biz_msg_unread_count, 0);

        // Filter switch resets paging but keeps user-card cache.
        assert!(!m.set_filter(WhisperSessionFilter::All));
        assert!(m.set_filter(WhisperSessionFilter::Unfollow));
        assert!(!m.started());
        assert!(m.sessions().is_empty());
        assert!(m.cards().contains_key(&1));

        // Logout clears card cache too.
        m.clear_identity();
        assert!(m.cards().is_empty());
        assert!(m.queried_uids().is_empty());
    }

    #[test]
    fn session_list_model_stops_on_stalled_cursor_and_empty_streak() {
        let mut m = WhisperSessionListModel::new();
        let t1 = m.begin_load().unwrap();
        m.loaded(
            t1,
            WhisperSessionPage {
                sessions: vec![make_session(1, 500, 0)],
                has_more: true,
                next_end_ts: Some(500),
            },
        )
        .unwrap();
        // Same end_ts -> ends immediately.
        let t2 = m.begin_load().unwrap();
        m.loaded(
            t2,
            WhisperSessionPage {
                sessions: vec![make_session(2, 500, 0)],
                has_more: true,
                next_end_ts: Some(500),
            },
        )
        .unwrap();
        assert!(m.end());

        // Three consecutive duplicate-only pages end paging.
        let mut m = WhisperSessionListModel::new();
        let t1 = m.begin_load().unwrap();
        m.loaded(
            t1,
            WhisperSessionPage {
                sessions: vec![make_session(1, 1000, 0)],
                has_more: true,
                next_end_ts: Some(900),
            },
        )
        .unwrap();
        for (idx, next) in [800u64, 700, 600].into_iter().enumerate() {
            let t = m.begin_load().unwrap();
            let fresh = m
                .loaded(
                    t,
                    WhisperSessionPage {
                        sessions: vec![make_session(1, next, 0)],
                        has_more: true,
                        next_end_ts: Some(next),
                    },
                )
                .unwrap();
            assert!(fresh.is_empty());
            assert_eq!(m.end(), idx == 2);
        }
    }

    #[test]
    fn chat_model_handles_generation_guard_older_paging_anti_loop_and_ack() {
        let mut chat = WhisperChatModel::new();
        let stale = chat.open(100);
        let active = chat.open(200);
        assert_ne!(stale.generation, active.generation);

        let initial_page = WhisperMsgPage {
            messages: vec![make_msg(10, 1, 1000), make_msg(11, 1, 1200)],
            has_more: true,
            min_seqno: Some(10),
            max_seqno: Some(11),
        };
        assert!(chat.finish_initial(stale, initial_page.clone()).is_none());
        let msgs = chat.finish_initial(active, initial_page.clone()).unwrap();
        assert_eq!(msgs.len(), 2);
        assert!(chat.has_more_older());
        assert_eq!(chat.older_cursor(), Some(10));

        // Ack fires once for seq 11 when session has unread.
        assert_eq!(chat.take_ack_target(12), None);
        assert_eq!(chat.take_ack_target(11), Some(11));
        assert_eq!(chat.take_ack_target(11), None, "deduplicated");

        // Single msg_type=18 page skips ack.
        let tip_only = WhisperMsgPage {
            messages: vec![make_msg(20, 18, 2000)],
            has_more: false,
            min_seqno: Some(20),
            max_seqno: Some(20),
        };
        let mut tips = WhisperChatModel::new();
        let ticket = tips.open(1);
        tips.finish_initial(ticket, tip_only).unwrap();
        assert_eq!(tips.take_ack_target(20), None);

        // Older history paging: dedups overlap and stops when min_seqno does not decrease.
        let older1 = chat.begin_older().expect("older 1");
        assert_eq!(older1.cursor, WhisperFetchCursor::OlderThan(10));
        assert!(chat.begin_older().is_none(), "already loading older");
        let fresh_older = chat
            .finish_older(
                older1,
                WhisperMsgPage {
                    messages: vec![make_msg(8, 1, 800), make_msg(10, 1, 1000)],
                    has_more: true,
                    min_seqno: Some(8),
                    max_seqno: Some(10),
                },
            )
            .unwrap();
        assert_eq!(
            fresh_older.iter().map(|m| m.msg_seqno).collect::<Vec<_>>(),
            [8]
        );
        assert!(chat.has_more_older());
        assert_eq!(chat.older_cursor(), Some(8));

        // Stalled min_seqno == 8 terminates older paging.
        let older2 = chat.begin_older().expect("older 2");
        chat.finish_older(
            older2,
            WhisperMsgPage {
                messages: vec![],
                has_more: true,
                min_seqno: Some(8),
                max_seqno: Some(8),
            },
        )
        .unwrap();
        assert!(!chat.has_more_older());
        assert!(chat.begin_older().is_none());

        // Close invalidates conversation.
        chat.close();
        assert_eq!(chat.talker_id(), None);
        assert!(!chat.failed_initial());
        assert!(chat.refresh().is_none());

        // Initial failure sets `failed_initial`, and re-opening clears it.
        let fail_ticket = chat.open(300);
        assert!(chat.loading_initial());
        assert!(!chat.failed_initial());
        assert!(chat.fail(fail_ticket));
        assert!(!chat.loading_initial());
        assert!(chat.failed_initial());
        let retry_ticket = chat.open(300);
        assert!(!chat.failed_initial());
        assert!(chat.finish_initial(retry_ticket, initial_page).is_some());
        assert!(!chat.failed_initial());
    }

    #[test]
    fn time_divider_and_formatters_work_across_day_and_year_boundaries() {
        assert!(!should_show_time_divider(None, 0));
        assert!(should_show_time_divider(None, 1000));
        assert!(!should_show_time_divider(Some(1000), 1299));
        assert!(should_show_time_divider(Some(1000), 1300));

        let utc = glib::TimeZone::utc();
        // 2026-12-22 15:30:00 UTC
        let now = glib::DateTime::from_utc(2026, 12, 22, 15, 30, 0.0)
            .unwrap()
            .to_unix();
        let today = glib::DateTime::from_utc(2026, 12, 22, 9, 5, 0.0)
            .unwrap()
            .to_unix();
        let yesterday = glib::DateTime::from_utc(2026, 12, 21, 21, 15, 0.0)
            .unwrap()
            .to_unix();
        let earlier_this_year = glib::DateTime::from_utc(2026, 3, 4, 8, 20, 0.0)
            .unwrap()
            .to_unix();
        let last_year = glib::DateTime::from_utc(2025, 11, 9, 14, 0, 0.0)
            .unwrap()
            .to_unix();

        assert_eq!(
            format_session_time_in((today as u64) * 1_000_000, now, &utc),
            "09:05"
        );
        assert_eq!(
            format_session_time_in((earlier_this_year as u64) * 1_000_000, now, &utc),
            "03-04"
        );
        assert_eq!(
            format_session_time_in((last_year as u64) * 1_000_000, now, &utc),
            "2025-11-09"
        );
        assert_eq!(format_session_time_in(0, now, &utc), "");

        assert_eq!(format_msg_time_in(today, now, &utc), "09:05");
        assert_eq!(format_msg_time_in(yesterday, now, &utc), "昨天 21:15");
        assert_eq!(
            format_msg_time_in(earlier_this_year, now, &utc),
            "03-04 08:20"
        );
        assert_eq!(format_msg_time_in(last_year, now, &utc), "2025-11-09 14:00");
        assert_eq!(format_msg_time_in(0, now, &utc), "");
    }

    #[test]
    fn whisper_write_error_text_maps_all_known_codes_and_fallbacks() {
        use bili_api::Error;

        assert_eq!(whisper_write_error_text(&Error::NotLoggedIn), "请先登录");
        assert_eq!(
            whisper_write_error_text(&Error::CsrfInvalid { op: "send" }),
            "登录状态已失效，请重新登录"
        );
        assert_eq!(
            whisper_write_error_text(&Error::RateLimited { op: "send" }),
            "操作过于频繁，请稍后再试"
        );
        assert_eq!(
            whisper_write_error_text(&Error::Blocked { op: "send" }),
            "触发安全风控，请稍后再试或到网页端确认"
        );
        assert_eq!(
            whisper_write_error_text(&Error::RiskVerification { op: "send" }),
            "触发安全风控，请稍后再试或到网页端确认"
        );

        let api = |code: i64, msg: &str| Error::Api {
            op: "whisper_send_text",
            code,
            message: msg.to_owned(),
        };
        for code in [-800, 21_015, 23_009] {
            assert_eq!(
                whisper_write_error_text(&api(code, "")),
                "需要先绑定手机号才能发送私信"
            );
        }
        assert_eq!(
            whisper_write_error_text(&api(21_007, "")),
            "消息内容过长，请精简后再试"
        );
        assert_eq!(
            whisper_write_error_text(&api(21_020, "")),
            "发送过于频繁，请稍后再试"
        );
        assert_eq!(
            whisper_write_error_text(&api(21_026, "")),
            "不能给自己发送私信"
        );
        assert_eq!(
            whisper_write_error_text(&api(21_037, "")),
            "图片地址无效，请重新上传后再试"
        );
        assert_eq!(
            whisper_write_error_text(&api(21_041, "")),
            "发送超过 2 分钟，无法撤回"
        );
        assert_eq!(whisper_write_error_text(&api(21_042, "")), "该消息已撤回");
        assert_eq!(
            whisper_write_error_text(&api(21_046, "")),
            "24 小时内发送次数已达上限"
        );
        assert_eq!(
            whisper_write_error_text(&api(21_047, "")),
            "对方回复前最多发送 1 条消息"
        );
        assert_eq!(
            whisper_write_error_text(&api(25_003, "")),
            "对方隐私设置限制，无法发送私信"
        );
        assert_eq!(
            whisper_write_error_text(&api(25_005, "")),
            "已将对方加入黑名单，无法发送私信"
        );
        assert_eq!(
            whisper_write_error_text(&api(1_600_001, "")),
            "触发安全验证，请前往网页或 APP 确认"
        );

        // Unknown API code keeps trimmed server message, capped at MAX_API_ERROR_CHARS.
        assert_eq!(
            whisper_write_error_text(&api(99_999, "  服务端自定义提示  ")),
            "服务端自定义提示"
        );
        let long_msg = "啊".repeat(MAX_API_ERROR_CHARS + 10);
        let capped = whisper_write_error_text(&api(99_999, &long_msg));
        assert!(capped.ends_with('…'));
        assert_eq!(capped.chars().count(), MAX_API_ERROR_CHARS + 1);

        // Empty API message and non-API errors fall back cleanly.
        assert_eq!(
            whisper_write_error_text(&api(99_999, "   ")),
            "操作失败，请稍后重试"
        );
        assert_eq!(
            whisper_write_error_text(&Error::Http {
                op: "send",
                status: 500
            }),
            "操作失败，请稍后重试"
        );
    }

    #[test]
    fn session_list_model_mutations_pin_dnd_remove_ephemeral_and_recall() {
        let mut m = WhisperSessionListModel::new();

        // seed_profile_hint ignores uid=0 and blank names, sets official_type=-1,
        // and does not overwrite an existing card.
        m.seed_profile_hint(0, "无效".into(), String::new());
        m.seed_profile_hint(42, "   ".into(), String::new());
        assert!(m.cards().is_empty());

        m.seed_profile_hint(42, "  新朋友  ".into(), "https://i0.hdslb.com/f.jpg".into());
        let seeded = m.cards().get(&42).expect("hint card");
        assert_eq!(seeded.name, "新朋友");
        assert_eq!(seeded.official_type, -1);
        let p = m.profile_of(&make_session(42, 100, 0));
        assert_eq!(p.name, "新朋友");
        assert!(!p.is_official);
        assert!(p.can_open_space);
        // Existing card is preserved.
        m.seed_profile_hint(42, "覆盖名".into(), String::new());
        assert_eq!(m.cards().get(&42).unwrap().name, "新朋友");
        // Lightweight hint still allows full user-card enrichment once.
        let s42 = make_session(42, 300, 0);
        assert_eq!(m.missing_card_uids(std::slice::from_ref(&s42)), [42]);
        let mut full_cards = HashMap::new();
        full_cards.insert(
            42,
            WhisperUserCard {
                mid: 42,
                name: "新朋友（认证）".into(),
                face: "https://i0.hdslb.com/f-real.jpg".into(),
                official_type: 0,
                ..WhisperUserCard::default()
            },
        );
        m.record_cards(&[42], full_cards);
        assert!(m.missing_card_uids(std::slice::from_ref(&s42)).is_empty());
        assert!(m.profile_of(&s42).is_official);

        // upsert_session: ephemeral & formal, pinned-first sorting.
        assert!(!m.upsert_session(make_session(0, 100, 0), true));
        assert!(m.upsert_session(make_session(10, 500, 0), false));
        assert!(m.upsert_session(make_session(42, 300, 0), true));
        assert!(m.is_ephemeral(42));
        assert!(!m.is_ephemeral(10));
        assert_eq!(
            m.sessions().iter().map(|s| s.talker_id).collect::<Vec<_>>(),
            [10, 42]
        );

        // Pin session 42 -> moves ahead of session 10.
        assert!(!m.apply_top(999, true, 1000));
        assert!(m.apply_top(42, true, 1000));
        assert_eq!(m.sessions()[0].talker_id, 42);
        assert_eq!(m.sessions()[0].top_ts, 1000);
        // Unpin -> back behind session 10.
        assert!(m.apply_top(42, false, 2000));
        assert_eq!(m.sessions()[0].talker_id, 10);
        assert_eq!(m.session_by_id(42).unwrap().top_ts, 0);

        // Toggle DND.
        assert!(!m.apply_dnd(999, true));
        assert!(m.apply_dnd(42, true));
        assert!(m.session_by_id(42).unwrap().is_dnd);
        assert!(m.apply_dnd(42, false));
        assert!(!m.session_by_id(42).unwrap().is_dnd);

        // on_session_sent promotes ephemeral session, updates last_msg/ts and sorts it to top.
        let sent_msg = make_msg(25, 1, 1_700_000_000);
        assert!(!m.on_session_sent(999, sent_msg.clone(), 900));
        assert!(m.on_session_sent(42, sent_msg.clone(), 900));
        assert!(!m.is_ephemeral(42));
        assert_eq!(m.sessions()[0].talker_id, 42);
        assert_eq!(m.sessions()[0].session_ts, 900);
        assert_eq!(m.sessions()[0].max_seqno, 25);
        assert_eq!(
            m.sessions()[0].last_msg.as_ref().map(|x| x.msg_key),
            Some(2500)
        );

        // update_last_msg_recalled strips original body when msg_key matches.
        assert!(!m.update_last_msg_recalled(42, 0));
        assert!(!m.update_last_msg_recalled(42, 9999));
        assert!(m.update_last_msg_recalled(42, 2500));
        let last = m.session_by_id(42).unwrap().last_msg.as_ref().unwrap();
        assert_eq!(last.msg_status, 1);
        assert_eq!(last.body, WhisperBody::Recalled);

        // remove_session returns removed session and cleans up seen/ephemeral.
        assert!(m.remove_session(999).is_none());
        let removed = m.remove_session(42).expect("removed");
        assert_eq!(removed.talker_id, 42);
        assert!(m.session_by_id(42).is_none());
        assert!(!m.is_ephemeral(42));
        assert!(m.restore_session(removed.clone()));
        assert_eq!(m.sessions()[0].talker_id, 42);
        assert!(!m.restore_session(removed));
        assert_eq!(m.sessions().iter().filter(|s| s.talker_id == 42).count(), 1);

        // Filter switch clears ephemeral talkers.
        assert!(m.upsert_session(make_session(77, 100, 0), true));
        assert!(m.is_ephemeral(77));
        assert!(m.set_filter(WhisperSessionFilter::Unfollow));
        assert!(!m.is_ephemeral(77));
    }

    #[test]
    fn chat_model_withdraw_eligibility_recalled_and_fetch_newer() {
        let now = 1_700_000_200;
        let own_text = make_msg(10, 1, now - 120);
        assert!(WhisperChatModel::can_withdraw_msg(
            &own_text,
            Some(100),
            now
        ));
        // 121 seconds old -> expired.
        assert!(!WhisperChatModel::can_withdraw_msg(
            &own_text,
            Some(100),
            now + 1
        ));
        // Other user's message or logged-out -> false.
        assert!(!WhisperChatModel::can_withdraw_msg(
            &own_text,
            Some(200),
            now
        ));
        assert!(!WhisperChatModel::can_withdraw_msg(&own_text, None, now));
        // System tip -> false.
        let tip = make_msg(11, 18, now);
        assert!(!WhisperChatModel::can_withdraw_msg(&tip, Some(100), now));
        // Own image -> true.
        let mut own_img = make_msg(12, 2, now - 10);
        own_img.body = WhisperBody::Image {
            url: "https://i0.hdslb.com/a.jpg".into(),
            width: 100,
            height: 100,
            is_sticker: false,
            expired: false,
        };
        assert!(WhisperChatModel::can_withdraw_msg(&own_img, Some(100), now));
        // Already recalled or zero msg_key -> false.
        let mut recalled = own_text.clone();
        recalled.msg_status = 1;
        assert!(!WhisperChatModel::can_withdraw_msg(
            &recalled,
            Some(100),
            now
        ));
        let mut zero_key = own_text.clone();
        zero_key.msg_key = 0;
        assert!(!WhisperChatModel::can_withdraw_msg(
            &zero_key,
            Some(100),
            now
        ));

        // Empty session: begin_fetch_newer uses Initial, then transitions to NewerThan.
        let mut chat = WhisperChatModel::new();
        assert!(chat.begin_fetch_newer().is_none());
        let t_init = chat.open(500);
        // While initial is still loading, begin_fetch_newer waits.
        assert!(chat.begin_fetch_newer().is_none());
        let empty = chat
            .finish_initial(t_init, WhisperMsgPage::default())
            .expect("empty initial");
        assert!(empty.is_empty());

        let t_first = chat.begin_fetch_newer().expect("first newer uses Initial");
        assert_eq!(t_first.cursor, WhisperFetchCursor::Initial);
        let appended = chat
            .apply_newer_page(
                t_first,
                WhisperMsgPage {
                    messages: vec![make_msg(2, 1, 200), make_msg(1, 1, 100)],
                    has_more: false,
                    min_seqno: Some(1),
                    max_seqno: Some(2),
                },
            )
            .expect("applied first");
        assert_eq!(
            appended.iter().map(|m| m.msg_seqno).collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(chat.older_cursor(), Some(1));

        // Next fetch_newer uses NewerThan(2), deduplicates seq 2, appends seq 3.
        let t_next = chat.begin_fetch_newer().expect("newer than 2");
        assert_eq!(t_next.cursor, WhisperFetchCursor::NewerThan(2));
        let more = chat
            .apply_newer_page(
                t_next,
                WhisperMsgPage {
                    messages: vec![make_msg(2, 1, 200), make_msg(3, 1, 300)],
                    has_more: false,
                    min_seqno: Some(2),
                    max_seqno: Some(3),
                },
            )
            .expect("applied newer");
        assert_eq!(more.iter().map(|m| m.msg_seqno).collect::<Vec<_>>(), [3]);
        assert_eq!(chat.messages().len(), 3);

        // apply_recalled updates msg 2 (index 1, msg_key 200) in-place.
        assert!(chat.apply_recalled(0).is_none());
        assert!(chat.apply_recalled(9999).is_none());
        let (idx, updated) = chat.apply_recalled(200).expect("recalled msg 2");
        assert_eq!(idx, 1);
        assert_eq!(updated.msg_status, 1);
        assert_eq!(updated.body, WhisperBody::Recalled);
        assert_eq!(chat.messages()[1].body, WhisperBody::Recalled);

        // Switching conversations invalidates in-flight newer tickets.
        let stale_newer = chat.begin_fetch_newer().expect("stale");
        let _ = chat.open(600);
        assert!(
            chat.apply_newer_page(stale_newer, WhisperMsgPage::default())
                .is_none()
        );
    }

    #[test]
    fn chat_snapshot_round_trip_and_ack_target_cached() {
        let mut chat = WhisperChatModel::new();
        assert!(chat.snapshot().is_none());

        let snap = WhisperChatSnapshot::from_initial_page(WhisperMsgPage {
            messages: vec![
                make_msg(1, 1, 100),
                make_msg(2, 1, 200),
                make_msg(2, 1, 200),
            ],
            has_more: true,
            min_seqno: Some(1),
            max_seqno: Some(2),
        });
        assert_eq!(snap.messages.len(), 2);
        assert!(snap.has_more_older);
        assert_eq!(snap.older_cursor, Some(1));
        assert_eq!(snap.max_seqno, Some(2));
        assert_eq!(snap.acked_seqno, None);

        let gen1 = chat.restore(42, snap);
        assert_eq!(chat.talker_id(), Some(42));
        assert!(!chat.loading_initial());
        assert!(!chat.failed_initial());
        assert_eq!(chat.messages().len(), 2);
        assert_eq!(chat.take_ack_target(3), None);
        assert_eq!(chat.take_ack_target(2), Some(2));
        assert_eq!(chat.take_ack_target(2), None);

        let (saved_id, saved) = chat.snapshot().expect("snapshot");
        assert_eq!(saved_id, 42);
        assert_eq!(saved.acked_seqno, Some(2));

        let gen2 = chat.restore(42, saved);
        assert_ne!(gen1, gen2);
        assert_eq!(chat.take_ack_target(2), None);

        // Single system-tip message (msg_type == 18) must never be acked.
        let tip_snap = WhisperChatSnapshot::from_initial_page(WhisperMsgPage {
            messages: vec![make_msg(5, 18, 300)],
            has_more: false,
            min_seqno: Some(5),
            max_seqno: Some(5),
        });
        chat.restore(99, tip_snap);
        assert_eq!(chat.take_ack_target(2), None);
    }
}
