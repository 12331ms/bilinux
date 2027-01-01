//! Comments panel: the main list (hot / time sort) and, over it, the
//!「评论详情」thread of one root comment shown as a reply tree, plus an
//! image viewer covering the panel and the composer under it. Both lists
//! recycle rows. Writes (vote / post / delete) go through
//! [`ReplyActions`]; their confirmed results update the lists in place.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use bili_api::{
    Client, MentionUser, Reply, ReplyAction, ReplyChildPage, ReplyPage, ReplySort, ReplyTarget,
    ThreadAnchor,
};
use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::feed_model::{ScrollTrigger, content_shorter_than_viewport};
use crate::link_open::RichLink;
use crate::panels::read_job::ReadJob;
use crate::panels::{DetailCtx, Panel, on_first_map};
use crate::reply_actions::{NewPost, ReplyActions, confirm_delete, draft_for};
use crate::reply_model::{Edits, Placeholder, ReplyTree, Row, Splice, Vote, vote_after};
use crate::runtime;
use crate::theme;
use crate::widgets::emote_picker::EmotePicker;
use crate::widgets::image_viewer::ImageViewer;
use crate::widgets::mention_popup::{MentionPopup, mention_sections};
use crate::widgets::reply_composer::{
    Availability, BackGuard, EmoteTokens, ReplyComposer, ReplyTo,
};
use crate::widgets::reply_row::{ReplyKind, ReplyObject, ReplyRow, RowAction};
use crate::widgets::reply_toggle;

const MAX_EMPTY_BATCHES: u32 = 3;

/// What the panel needs from the page around it.
pub trait CommentsHost {
    fn client(&self) -> &Client;
    fn cache(&self) -> &Rc<CoverCache>;
    /// Late responses from an older generation are dropped. The panel does
    /// not recover by itself: a host that bumps this while the panel stays
    /// in use must also restart it ([`Panel::on_video_changed`] or
    /// [`CommentsPanel::reload_target`]).
    fn generation(&self) -> u32;
    /// Comment subject; `None` shows the unavailable status.
    fn target(&self) -> Option<ReplyTarget>;
    /// Reading a target never implies authorization to write to it.
    fn write_allowed(&self) -> bool {
        true
    }
    fn toast(&self, message: &str);
    /// A toast with a button running `on_click`; hosts without one fall
    /// back to a plain toast.
    fn toast_with_button(&self, message: &str, label: &str, on_click: Box<dyn Fn()>) {
        let _ = (label, on_click);
        self.toast(message);
    }
    /// A comment author's avatar / name was clicked.
    fn open_space(&self, mid: i64, name: String);
    /// An @ / link / timestamp in a comment was clicked. The default only
    /// follows @ mentions.
    fn open_link(&self, link: &RichLink) {
        if let RichLink::User { mid, name } = link {
            self.open_space(*mid, name.clone());
        }
    }
    /// Timestamps in comments are clickable ([`RichLink::Seek`]): only the
    /// player page's comments. Read when the panel builds its rows.
    fn time_links(&self) -> bool {
        false
    }
    /// Whether this host can open playable comment links in a background tab.
    fn supports_link_background(&self) -> bool {
        false
    }
    /// Open a playable comment link (video / PGC / live) in a background tab.
    fn open_link_background(&self, _spec: crate::player_tabs::TabSpec) {}
}

impl CommentsHost for DetailCtx {
    fn client(&self) -> &Client {
        &self.client
    }

    fn cache(&self) -> &Rc<CoverCache> {
        &self.cache
    }

    fn generation(&self) -> u32 {
        self.generation.get()
    }

    fn target(&self) -> Option<ReplyTarget> {
        let content = self.content.borrow();
        match &*content {
            crate::vod::VodContent::Archive(info) => Some(ReplyTarget::archive(info.aid)),
            crate::vod::VodContent::Pgc { .. } => {
                content.pgc_target().map(|t| ReplyTarget::archive(t.aid()))
            }
        }
    }

    fn write_allowed(&self) -> bool {
        let content = self.content.borrow();
        match &*content {
            crate::vod::VodContent::Archive(_) => true,
            crate::vod::VodContent::Pgc { .. } => content.pgc_target().is_some(),
        }
    }

    fn toast(&self, message: &str) {
        DetailCtx::toast(self, message);
    }

    fn toast_with_button(&self, message: &str, label: &str, on_click: Box<dyn Fn()>) {
        crate::toasts::show_with_button(&self.toasts, message, label, on_click);
    }

    fn open_space(&self, mid: i64, name: String) {
        (self.open_space)(mid, name);
    }

    /// Timestamps seek this video; a video link switches to it in place
    /// (like a related video); the rest goes to the shell's router.
    fn open_link(&self, link: &RichLink) {
        match link {
            RichLink::User { mid, name } => (self.open_space)(*mid, name.clone()),
            RichLink::Seek(secs) => self.seek(f64::from(*secs)),
            RichLink::Open(target) => {
                if let Some(target) = in_place_pgc(target) {
                    self.switch(target);
                    return;
                }
                match in_place_video(target) {
                    // `switch` ignores the playing video silently; say so.
                    Some(bvid)
                        if self
                            .content
                            .borrow()
                            .archive()
                            .is_some_and(|info| bvid == info.bvid) =>
                    {
                        DetailCtx::toast(self, "正在播放这个视频")
                    }
                    Some(bvid) => self.switch(crate::panels::PlayTarget::Video { bvid, cid: None }),
                    None => self.router.open(link),
                }
            }
        }
    }

    fn time_links(&self) -> bool {
        true
    }

    fn supports_link_background(&self) -> bool {
        self.open_tab_bg.is_some()
    }

    fn open_link_background(&self, spec: crate::player_tabs::TabSpec) {
        if let Some(open) = &self.open_tab_bg {
            open(spec);
        }
    }
}

fn in_place_pgc(target: &bili_api::RichTarget) -> Option<crate::panels::PlayTarget> {
    let bili_api::RichTarget::Url(url) = target else {
        return None;
    };
    let bili_api::ParsedInput::Pgc(intent) = bili_api::parse_input(url)? else {
        return None;
    };
    let season_id = match intent.id {
        bili_api::pgc::PgcId::Season(ss) => Some(ss),
        bili_api::pgc::PgcId::Episode(_) => None,
    };
    Some(crate::panels::PlayTarget::Pgc { season_id, intent })
}

/// A BV watch link (no part / start time named) the player page can switch
/// to in place.
fn in_place_video(target: &bili_api::RichTarget) -> Option<String> {
    let bili_api::RichTarget::Url(url) = target else {
        return None;
    };
    match bili_api::parse_input(url)? {
        bili_api::ParsedInput::Video(bili_api::VideoRef {
            id: bili_api::VideoId::Bvid(bvid),
            page: 1,
            start: None,
        }) => Some(bvid),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ticket {
    generation: u32,
    first: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Loading,
    Failed,
    Closed,
}

/// Emote picker data of the panel: requested the first time the picker
/// opens, kept for the panel's life, dropped when the viewer changes.
enum EmoteState {
    Idle,
    Loading,
    Ready,
    Failed,
}

/// One accepted main-list page.
struct Loaded {
    top: Vec<Reply>,
    items: Vec<Reply>,
    total: Option<u64>,
    upper_mid: u64,
    input_disabled: bool,
    pictures_hidden: bool,
}

fn sort_index(sort: ReplySort) -> usize {
    match sort {
        ReplySort::Hot => 0,
        ReplySort::Time => 1,
    }
}

struct SortLane {
    phase: Phase,
    offset: Option<String>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
    loaded: bool,
    scroll_pos: f64,
}

impl Default for SortLane {
    fn default() -> Self {
        Self {
            phase: Phase::Idle,
            offset: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
            loaded: false,
            scroll_pos: 0.0,
        }
    }
}

struct CommentsModel {
    generation: u32,
    sort: ReplySort,
    lanes: [SortLane; 2],
}

impl CommentsModel {
    fn new() -> Self {
        Self {
            generation: 0,
            sort: ReplySort::Hot,
            lanes: Default::default(),
        }
    }

    fn active(&self) -> &SortLane {
        &self.lanes[sort_index(self.sort)]
    }

    fn active_mut(&mut self) -> &mut SortLane {
        &mut self.lanes[sort_index(self.sort)]
    }

    fn begin_load(&mut self) -> Option<Ticket> {
        let lane = self.active_mut();
        if matches!(lane.phase, Phase::Loading | Phase::Closed) || lane.end {
            return None;
        }
        lane.phase = Phase::Loading;
        let first = lane.offset.is_none();
        Some(Ticket {
            generation: self.generation,
            first,
        })
    }

    fn loaded(&mut self, ticket: Ticket, page: ReplyPage) -> Option<Loaded> {
        if ticket.generation != self.generation {
            return None;
        }
        let lane = self.active_mut();
        lane.loaded = true;
        lane.phase = Phase::Idle;
        lane.offset = page.next_offset.clone();
        if page.is_end || page.next_offset.is_none() {
            lane.end = true;
        }
        let n = page.top.len() + page.items.len();
        if n == 0 {
            lane.empty_streak += 1;
            if lane.empty_streak >= MAX_EMPTY_BATCHES {
                lane.end = true;
            }
        } else {
            lane.empty_streak = 0;
        }
        Some(Loaded {
            top: page.top,
            items: page.items,
            total: page.total,
            upper_mid: page.upper_mid,
            input_disabled: page.input_disabled,
            pictures_hidden: page.pictures_hidden,
        })
    }

    fn failed(&mut self, ticket: Ticket, empty: bool) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        let lane = self.active_mut();
        lane.phase = Phase::Failed;
        lane.loaded = !empty;
        true
    }

    fn closed(&mut self, ticket: Ticket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        let lane = self.active_mut();
        lane.phase = Phase::Closed;
        lane.loaded = true;
        lane.end = true;
        true
    }

    fn no_target(&mut self) {
        self.restart();
        for lane in &mut self.lanes {
            lane.phase = Phase::Closed;
            lane.end = true;
        }
    }

    fn restart(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.lanes = Default::default();
    }

    fn set_sort(&mut self, sort: ReplySort, scroll_pos: f64) -> bool {
        if self.sort == sort {
            return false;
        }
        let old = self.active_mut();
        old.scroll_pos = scroll_pos;
        if old.phase == Phase::Loading {
            old.phase = Phase::Idle;
        }
        self.generation = self.generation.wrapping_add(1);
        self.sort = sort;
        if !self.active().loaded {
            *self.active_mut() = SortLane::default();
        }
        true
    }

    fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.active_mut().scroll.on_scroll(upper, value, page)
    }

    fn can_autofill(&self) -> bool {
        let lane = self.active();
        !lane.end && lane.phase == Phase::Idle
    }
}

/// One in-flight thread page; `session` is the thread opening it belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ThreadTicket {
    session: u32,
    page: u32,
}

/// One accepted thread page.
#[derive(Debug)]
struct ThreadLoaded {
    edits: Edits,
    /// Tree row to scroll to (the focused reply, page 1 only).
    scroll_to: Option<u32>,
    /// Auto-deepened focus into a deep branch on page 1.
    focused: bool,
    highlight: u64,
}

/// Paging state of the「评论详情」panel: one root comment and its child
/// replies (`x/v2/reply/reply`, time ascending, 20 per page) as a tree.
struct ThreadModel {
    session: u32,
    root_rpid: i64,
    root_reply: Reply,
    root_pinned: bool,
    focus_stack: Vec<u64>,
    /// Root `rcount`, shown until a page reports `page.count`.
    root_count: u32,
    tree: ReplyTree,
    upper_mid: u64,
    /// Last non-zero `page.count`.
    total: u32,
    next_page: u32,
    loading: bool,
    end: bool,
    /// A page came back empty while fewer than `total` were loaded (the
    /// logged-out limit): stop and say so.
    login_hint: bool,
    closed: bool,
    error: Option<String>,
    /// Reply to scroll to once page 1 lands; 0 = none.
    focus: u64,
    /// Highlighted reply (the focus, if page 1 had it); 0 = none.
    highlight: u64,
    scroll: ScrollTrigger,
}

impl ThreadModel {
    fn new(session: u32, root: &Reply, pinned: bool, upper_mid: u64, focus: u64) -> Self {
        Self {
            session,
            root_rpid: root.rpid,
            root_reply: root.clone(),
            root_pinned: pinned,
            focus_stack: Vec::new(),
            root_count: root.reply_count,
            tree: ReplyTree::new(root.rpid),
            upper_mid,
            total: 0,
            next_page: 1,
            loading: false,
            end: false,
            login_hint: false,
            closed: false,
            error: None,
            focus,
            highlight: 0,
            scroll: ScrollTrigger::new(),
        }
    }

    fn is_focused(&self) -> bool {
        !self.focus_stack.is_empty()
    }

    fn focused_rpid(&self) -> Option<u64> {
        self.focus_stack.last().copied()
    }

    fn push_focus(&mut self, rpid: u64) -> bool {
        if self.focused_rpid() != Some(rpid) && self.tree.set_focus(Some(rpid)) {
            self.focus_stack.push(rpid);
            true
        } else {
            false
        }
    }

    fn pop_focus(&mut self) -> Option<u64> {
        let popped = self.focus_stack.pop()?;
        self.tree.set_focus(self.focus_stack.last().copied());
        Some(popped)
    }

    fn reset_focus(&mut self) -> Option<u64> {
        let first = self.focus_stack.first().copied()?;
        self.focus_stack.clear();
        self.tree.set_focus(None);
        Some(first)
    }

    fn focus_to_show(&mut self, target_rpid: u64) -> bool {
        let Some(path) = self.tree.focus_path_for(target_rpid) else {
            return false;
        };
        if path.len() > self.focus_stack.len() && path.starts_with(&self.focus_stack) {
            self.tree.set_focus(path.last().copied());
            self.focus_stack = path;
            true
        } else {
            false
        }
    }

    fn active_root(&self) -> (Reply, Option<Placeholder>, bool) {
        if let Some(fid) = self.focused_rpid()
            && let Some(reply) = self.tree.get(fid)
        {
            return (reply.clone(), self.tree.node_placeholder(fid), false);
        }
        (self.root_reply.clone(), None, self.root_pinned)
    }

    fn focused_count(&self) -> u32 {
        self.focused_rpid()
            .map_or_else(|| self.count(), |fid| self.tree.descendant_count(fid))
    }

    fn default_reply_target(&self) -> Option<ReplyTo> {
        let fid = self.focused_rpid()?;
        if self.tree.node_placeholder(fid).is_some() {
            return None;
        }
        let reply = self.tree.get(fid)?;
        let root = if reply.root != 0 {
            reply.root
        } else {
            u64::try_from(self.root_rpid).unwrap_or(0)
        };
        Some(ReplyTo {
            rpid: reply.rpid,
            root,
            name: reply.author.name.clone(),
            mid: reply.author.mid,
            face: reply.author.face.clone(),
        })
    }

    fn record_vote(&mut self, rpid: i64, action: ReplyAction, like: u64) {
        if rpid == self.root_rpid {
            self.root_reply.action = action;
            self.root_reply.like = like;
        } else if let Ok(id) = u64::try_from(rpid) {
            self.tree.set_vote(id, action, like);
        }
    }

    fn apply_vote(&mut self, rpid: i64, vote: Vote) {
        let current = if rpid == self.root_rpid {
            Some((self.root_reply.action, self.root_reply.like))
        } else {
            u64::try_from(rpid)
                .ok()
                .and_then(|id| self.tree.get(id))
                .map(|r| (r.action, r.like))
        };
        if let Some((action, like)) = current {
            let (next_action, next_like) = vote_after(action, like, vote);
            self.record_vote(rpid, next_action, next_like);
        }
    }

    fn begin_load(&mut self) -> Option<ThreadTicket> {
        if self.loading || self.end {
            return None;
        }
        self.loading = true;
        Some(ThreadTicket {
            session: self.session,
            page: self.next_page,
        })
    }

    fn accepts(&self, ticket: ThreadTicket) -> bool {
        ticket.session == self.session && self.loading
    }

    fn loaded(&mut self, ticket: ThreadTicket, page: ReplyChildPage) -> Option<ThreadLoaded> {
        if !self.accepts(ticket) {
            return None;
        }
        self.loading = false;
        self.error = None;
        if page.upper_mid != 0 {
            self.upper_mid = page.upper_mid;
        }
        // Logged-out pages ≥ 2 come back with `page` all zero: keep the
        // count from page 1.
        if page.total > 0 {
            self.total = page.total;
        }
        let n = page.items.len();
        let edits = self.tree.insert_page(page.items);
        self.next_page = ticket.page.saturating_add(1);
        let loaded = self.loaded_count();
        if n == 0 {
            self.end = true;
            self.login_hint = loaded < self.total;
        } else if page.is_end || (self.total > 0 && loaded >= self.total) {
            self.end = true;
        }
        let mut scroll_to = None;
        let mut focused = false;
        if ticket.page == 1 && self.focus != 0 {
            let focus = std::mem::take(&mut self.focus);
            scroll_to = self.tree.position(focus);
            if scroll_to.is_some() {
                self.highlight = focus;
            } else if self.focus_to_show(focus) {
                focused = true;
                self.highlight = focus;
                scroll_to = self.tree.position(focus);
            }
        }
        Some(ThreadLoaded {
            edits,
            scroll_to,
            focused,
            highlight: self.highlight,
        })
    }

    fn failed(&mut self, ticket: ThreadTicket, message: &str) -> bool {
        if !self.accepts(ticket) {
            return false;
        }
        self.loading = false;
        self.error = Some(message.to_owned());
        true
    }

    fn closed(&mut self, ticket: ThreadTicket) -> bool {
        if !self.accepts(ticket) {
            return false;
        }
        self.loading = false;
        self.closed = true;
        self.end = true;
        true
    }

    fn loaded_count(&self) -> u32 {
        u32::try_from(self.tree.len()).unwrap_or(u32::MAX)
    }

    /// 「相关回复共 N 条」.
    fn count(&self) -> u32 {
        if self.total > 0 {
            self.total
        } else {
            self.root_count
        }
    }

    /// Bottom status line; `None` hides it.
    fn status(&self) -> Option<String> {
        if self.loading {
            Some("加载中…".to_owned())
        } else if self.closed {
            Some("评论区已关闭".to_owned())
        } else if let Some(e) = &self.error {
            Some(format!("评论加载失败：{e}"))
        } else if self.login_hint {
            Some("登录后可查看更多回复".to_owned())
        } else if self.is_focused() {
            if !self.end {
                Some("仅显示已加载回复，返回全部回复可继续加载".to_owned())
            } else if !self.tree.has_rows() {
                Some("暂无回复".to_owned())
            } else {
                Some("没有更多了".to_owned())
            }
        } else if self.end && self.tree.is_empty() {
            Some("暂无回复".to_owned())
        } else if self.end {
            Some("没有更多了".to_owned())
        } else {
            None
        }
    }

    fn can_autofill(&self) -> bool {
        !self.is_focused() && !self.loading && !self.end && self.error.is_none()
    }
}

/// `splice` shifted past the `offset` items in front of the tree rows
/// (the root comment at store position 0).
/// Toast when an anchored thread's root comment is gone.
const ANCHOR_GONE: &str = "这条评论已不可见";

/// Comment code `12022`: the comment has been deleted.
const CODE_REPLY_DELETED: i64 = 12022;

/// An anchored open only applies to the comment area it was made for.
fn anchor_applies(current: Option<ReplyTarget>, anchor: &ThreadAnchor) -> bool {
    current == Some(anchor.target) && anchor.root > 0
}

/// Page 1 of an anchored thread: its root comment (which must be the
/// anchor's) and the page, or the toast to show instead.
fn anchor_page(
    result: bili_api::Result<ReplyChildPage>,
    root: i64,
) -> Result<(Reply, ReplyChildPage), String> {
    match result {
        Ok(mut page) => match page.root.take() {
            Some(reply) if reply.rpid == root => Ok((reply, page)),
            _ => Err(ANCHOR_GONE.to_owned()),
        },
        Err(bili_api::Error::CommentsClosed { .. }) => Err("评论区已关闭".to_owned()),
        Err(bili_api::Error::Api {
            code: CODE_REPLY_DELETED,
            ..
        }) => Err(ANCHOR_GONE.to_owned()),
        Err(e) => Err(format!("评论加载失败：{e}")),
    }
}

fn offset_splice(splice: Splice, offset: u32) -> Splice {
    Splice {
        pos: splice.pos.saturating_add(offset),
        ..splice
    }
}

/// An open thread: its paging model and the store the thread list shows.
struct ThreadView {
    model: ThreadModel,
    store: gio::ListStore,
    /// Viewer mid for new items (0 = logged out).
    viewer: i64,
    /// New items of a comment with a vote in flight start busy.
    actions: Rc<ReplyActions>,
    /// Blank item after the rows (always the store's last item) while the
    /// view needs bottom slack; see [`CommentsPanel::set_slack`].
    slack: Option<ReplyObject>,
}

/// New content of an updated item whose placeholder state changed (a
/// `Missing` placeholder filled by its reply, a reply marked deleted).
type Content = (Reply, Option<Placeholder>);

/// Store edits for tree edits: splices (position, removals, new items),
/// then in-place updates (store position, kind, new content). Built under
/// the thread borrow, applied after it is released.
struct StoreOps {
    splices: Vec<(u32, u32, Vec<ReplyObject>)>,
    updates: Vec<(u32, ReplyKind, Option<Content>)>,
    /// Whether the root comment (item 0) draws its line to the tree.
    root_has_kids: bool,
}

impl ThreadView {
    fn ops(&self, edits: Edits) -> StoreOps {
        let splices = edits
            .splices
            .into_iter()
            .map(|s| offset_splice(s, 1))
            .map(|s| {
                let objects = s.add.iter().filter_map(|row| self.object(row)).collect();
                (s.pos, s.remove, objects)
            })
            .collect();
        // Placeholder state of the items now in the store (positions in
        // `edits.updates` are after the splices, so match by rpid).
        let shown: std::collections::HashMap<u64, Option<Placeholder>> = if edits.updates.is_empty()
        {
            Default::default()
        } else {
            (1..self.store.n_items())
                .filter_map(|i| self.store.item(i).and_downcast::<ReplyObject>())
                .filter(|o| !matches!(o.kind(), ReplyKind::Slack { .. } | ReplyKind::More { .. }))
                .filter_map(|o| Some((u64::try_from(o.rpid()).ok()?, o.placeholder())))
                .collect()
        };
        let updates = edits
            .updates
            .iter()
            .map(|(pos, row)| {
                let content = (!row.more)
                    .then(|| {
                        shown
                            .get(&row.rpid)
                            .filter(|&&now| now != row.placeholder)
                            .and_then(|_| self.model.tree.get(row.rpid))
                            .map(|reply| (reply.clone(), row.placeholder))
                    })
                    .flatten();
                (pos.saturating_add(1), ReplyKind::node(row), content)
            })
            .collect();
        StoreOps {
            splices,
            updates,
            root_has_kids: self.model.tree.has_rows(),
        }
    }

    fn object(&self, row: &Row) -> Option<ReplyObject> {
        let reply = self.model.tree.get(row.rpid)?.clone();
        let obj = ReplyObject::new(reply, ReplyKind::node(row), false, self.model.upper_mid);
        if !row.more {
            obj.set_placeholder(row.placeholder);
            obj.set_viewer(self.viewer);
            obj.set_write_allowed(self.actions.host_write_allowed());
            obj.set_busy(self.actions.is_busy(obj.rpid()));
            obj.set_highlight(row.rpid == self.model.highlight);
        }
        Some(obj)
    }
}

/// Apply `ops` to the thread store. Surviving items (the root at 0, and
/// every updated row) are never removed: the `ListView` keeps its scroll
/// anchor and focus item only while that item object stays in the model.
fn apply_store_ops(store: &gio::ListStore, ops: StoreOps) {
    for (pos, remove, objects) in ops.splices {
        store.splice(pos, remove, &objects);
    }
    for (pos, kind, content) in ops.updates {
        if let Some(obj) = store.item(pos).and_downcast::<ReplyObject>() {
            obj.set_kind(kind);
            if let Some((reply, placeholder)) = content {
                obj.replace_content(reply, placeholder);
            }
        }
    }
    if let Some(root) = store.item(0).and_downcast::<ReplyObject>() {
        root.set_kind(ReplyKind::Root {
            has_kids: ops.root_has_kids,
        });
    }
}

/// Which point of a row a [`ViewAnchor`] holds in place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// The collapse toggle's top.
    Toggle,
    /// The row's top.
    Top,
}

/// A point of a row held at viewport y `y` through the layout passes of
/// the next frame (see [`CommentsPanel::hold_anchor`]).
struct ViewAnchor {
    epoch: u32,
    row: glib::WeakRef<ReplyRow>,
    item: ReplyObject,
    probe: Probe,
    y: f32,
    /// A toggle may grow the bottom slack; a page load only shrinks it.
    grow: bool,
    /// Correction passes so far (bounded, the frame clock allows 4 layout
    /// passes per frame).
    passes: u8,
}

/// Correction passes per frame; with GTK's own pass this stays within the
/// frame clock's 4 layout passes.
const MAX_REANCHOR_PASSES: u8 = 3;

/// Viewport y of `row`'s probe point; `None` when the row is not laid out
/// in view (a `ListView` neither allocates nor maps rows off screen).
fn probe_y(row: &ReplyRow, probe: Probe, target: &impl IsA<gtk4::Widget>) -> Option<f32> {
    if !row.is_mapped() {
        return None;
    }
    match probe {
        Probe::Toggle => row.toggle_y(target),
        Probe::Top => row
            .compute_point(target, &gtk4::graphene::Point::zero())
            .map(|p| p.y()),
    }
}

/// Bottom slack (px) under the thread rows that makes scroll value
/// `target` reachable over `content` px of rows in a `page` px viewport.
fn slack_for(target: f64, page: f64, content: f64) -> i32 {
    (target + page - content).max(0.0).ceil() as i32
}

/// Slack after the user scrolled to `value`: the part of it still in view,
/// never more than `current`.
fn slack_after_scroll(current: i32, value: f64, page: f64, content: f64) -> i32 {
    slack_for(value, page, content).min(current)
}

/// The thread scroll state after a layout: adjustment `value` / `upper` /
/// `page`, and the slack height that layout included (`laid`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Geometry {
    value: f64,
    upper: f64,
    page: f64,
    laid: i32,
}

impl Geometry {
    fn new(value: f64, upper: f64, page: f64, laid: i32) -> Self {
        Self {
            value,
            upper,
            page,
            laid,
        }
    }

    /// Height of the rows without the slack.
    fn content(&self) -> f64 {
        self.upper - f64::from(self.laid)
    }
}

/// What one re-anchoring pass does.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Plan {
    /// The probe is in place and the slack is what it should be.
    Done,
    /// Set the slack to `slack` and (when the probe moved) the scroll value
    /// to `value`; the next layout pass checks again.
    Adjust { slack: i32, value: Option<f64> },
}

/// Re-anchoring after a layout moved the probe from viewport y `was` to
/// `now`: scroll it back, growing the slack (only when `grow`, i.e. for a
/// toggle) when the end of the rows would clamp the scroll, and shrinking
/// it when the rows grew under it.
fn reanchor_plan(g: Geometry, current: i32, was: f32, now: f32, grow: bool) -> Plan {
    let delta = f64::from(now - was);
    let moved = delta.abs() >= 0.5;
    let target = if moved { g.value + delta } else { g.value };
    let want = slack_for(target, g.page, g.content());
    let slack = if grow { want } else { want.min(current) };
    if !moved && slack == current {
        Plan::Done
    } else {
        Plan::Adjust {
            slack,
            value: moved.then_some(target),
        }
    }
}

pub struct CommentsPanel {
    widget: gtk4::Widget,
    overlay: gtk4::Overlay,
    stack: gtk4::Stack,
    main_header: gtk4::Box,
    main_title: gtk4::Label,
    main_count: gtk4::Label,
    in_tabs: Cell<bool>,
    has_main_count: Cell<bool>,
    main_stack: gtk4::Stack,
    status: adw::StatusPage,
    stores: [gio::ListStore; 2],
    main_selection: gtk4::NoSelection,
    restoring_scroll: Cell<Option<f64>>,
    vadj: gtk4::Adjustment,
    model: RefCell<CommentsModel>,
    main_list: gtk4::ListView,
    thread_back: gtk4::Button,
    thread_title: gtk4::Label,
    thread_reset: gtk4::Button,
    thread_list: gtk4::ListView,
    thread_selection: gtk4::NoSelection,
    thread_scroll: gtk4::ScrolledWindow,
    thread_vadj: gtk4::Adjustment,
    thread_count: gtk4::Label,
    thread_status: gtk4::Label,
    thread: RefCell<Option<ThreadView>>,
    /// Bumped on every thread open / close; late thread pages drop.
    thread_session: Cell<u32>,
    /// Bumped on thread open / close and every focus switch; guards
    /// `pending_scroll` and `view_anchor`.
    view_epoch: Cell<u32>,
    /// Store position to scroll to after the thread list's next layout
    /// (`epoch`, `pos`): `scroll_to` right after a splice would read the
    /// new rows' unallocated (zero-height) geometry and not scroll.
    pending_scroll: Cell<Option<(u32, u32)>>,
    /// Row point held in place during the next frame's layout, and the
    /// frame clock `layout` / `after-paint` handlers doing it.
    view_anchor: RefCell<Option<ViewAnchor>>,
    anchor_hook: RefCell<Option<(gdk::FrameClock, [glib::SignalHandlerId; 2])>>,
    viewer: Rc<ImageViewer>,
    composer: Rc<ReplyComposer>,
    composer_spacer: gtk4::Box,
    emotes: Rc<EmotePicker>,
    emote_state: RefCell<EmoteState>,
    /// Bumped when the viewer changes; a late panel response drops.
    emote_epoch: Cell<u32>,
    /// A mention suggestion request is in flight (at most one).
    mention_in_flight: Cell<bool>,
    /// Keyword the composer wants suggestions for (`None`: none typed).
    mention_wanted: RefCell<Option<String>>,
    actions: Rc<ReplyActions>,
    /// Logged-in viewer's mid (0 = logged out), read on every reload.
    viewer_mid: Cell<i64>,
    /// `data.control.input_disable` of the current main list.
    input_disabled: Cell<bool>,
    /// Uploader mid of the current subject (`UP` tag on posted comments).
    upper_mid: Cell<u64>,
    /// Main-list position to scroll to after its next layout (`generation`
    /// of the main model, `pos`): a just posted root comment.
    main_pending_scroll: Cell<Option<(u32, u32)>>,
    mapped: Cell<bool>,
    torn_down: Cell<bool>,
    main_job: ReadJob,
    thread_job: ReadJob,
    anchor_job: ReadJob,
    emote_job: ReadJob,
    mention_job: ReadJob,
    host: Rc<dyn CommentsHost>,
    slf: RefCell<Option<Weak<Self>>>,
}

impl CommentsPanel {
    pub fn new(host: Rc<dyn CommentsHost>) -> Rc<Self> {
        let this = Rc::new_cyclic(|weak: &Weak<Self>| Self::build(host, weak.clone()));
        *this.slf.borrow_mut() = Some(Rc::downgrade(&this));
        this.connect_signals();
        this
    }

    fn build(host: Rc<dyn CommentsHost>, weak: Weak<Self>) -> Self {
        let stores = std::array::from_fn(|_| gio::ListStore::new::<ReplyObject>());
        let hot = gtk4::ToggleButton::builder()
            .label("热度")
            .active(true)
            .focus_on_click(false)
            .css_classes([theme::SEGMENTED_BTN])
            .build();
        let time = gtk4::ToggleButton::builder()
            .label("时间")
            .focus_on_click(false)
            .css_classes([theme::SEGMENTED_BTN])
            .build();
        time.set_group(Some(&hot));
        {
            let weak = weak.clone();
            hot.connect_toggled(move |btn| {
                if btn.is_active()
                    && let Some(this) = weak.upgrade()
                {
                    this.set_sort(ReplySort::Hot);
                }
            });
        }
        {
            let weak = weak.clone();
            time.connect_toggled(move |btn| {
                if btn.is_active()
                    && let Some(this) = weak.upgrade()
                {
                    this.set_sort(ReplySort::Time);
                }
            });
        }
        let sort = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(2)
            .valign(gtk4::Align::Center)
            .css_classes([theme::SEGMENTED])
            .build();
        sort.append(&hot);
        sort.append(&time);

        let main_title = gtk4::Label::builder()
            .label("评论")
            .xalign(0.0)
            .valign(gtk4::Align::Center)
            .css_classes([theme::PANEL_TITLE])
            .build();
        let main_count = gtk4::Label::builder()
            .xalign(0.0)
            .valign(gtk4::Align::Center)
            .css_classes([theme::PANEL_COUNT, "dim-label"])
            .visible(false)
            .build();
        let main_spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        main_spacer.set_hexpand(true);
        let main_header = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .hexpand(true)
            .css_classes([theme::PANEL_HEADER])
            .build();
        main_header.append(&main_title);
        main_header.append(&main_count);
        main_header.append(&main_spacer);
        main_header.append(&sort);

        let main_selection =
            gtk4::NoSelection::new(Some(stores[sort_index(ReplySort::Hot)].clone()));
        let list = build_list(&main_selection, host.cache(), &weak, false);
        list.set_single_click_activate(true);
        {
            let weak = weak.clone();
            list.connect_activate(move |list, pos| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if let Some(obj) = list
                    .model()
                    .and_then(|m| m.item(pos))
                    .and_downcast::<ReplyObject>()
                {
                    this.open_thread(&obj, 0);
                }
            });
        }
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vexpand(true)
            .hexpand(true)
            .child(&list)
            .build();
        crate::widgets::smooth_scroll::install(&scroll);
        let vadj = scroll.vadjustment();
        let status = adw::StatusPage::builder()
            .title("评论")
            .css_classes([theme::STATUS_PAGE])
            .build();
        status.set_description(Some("加载中…"));
        let main_stack = gtk4::Stack::new();
        main_stack.set_transition_type(gtk4::StackTransitionType::None);
        main_stack.set_vhomogeneous(false);
        main_stack.set_hhomogeneous(false);
        main_stack.set_vexpand(true);
        main_stack.set_hexpand(true);
        main_stack.add_named(&scroll, Some("list"));
        main_stack.add_named(&status, Some("status"));
        main_stack.set_visible_child_name("status");
        let main_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        main_box.append(&main_header);
        main_box.append(&main_stack);

        // Thread page: header, tree list, status line under the list.
        let back = gtk4::Button::builder()
            .icon_name(crate::icons::CHEVRON_LEFT)
            .tooltip_text("返回")
            .focus_on_click(false)
            .valign(gtk4::Align::Center)
            .css_classes(["flat", theme::ICON_BTN])
            .build();
        {
            let weak = weak.clone();
            back.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.back();
                }
            });
        }
        let title = gtk4::Label::builder()
            .label("评论详情")
            .valign(gtk4::Align::Center)
            .css_classes([theme::PANEL_TITLE])
            .build();
        let thread_reset = gtk4::Button::builder()
            .label("全部回复")
            .focus_on_click(false)
            .valign(gtk4::Align::Center)
            .css_classes(["flat"])
            .visible(false)
            .build();
        {
            let weak = weak.clone();
            thread_reset.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.reset_focus();
                }
            });
        }
        let thread_count = gtk4::Label::builder()
            .hexpand(true)
            .xalign(1.0)
            .valign(gtk4::Align::Center)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["caption", "dim-label"])
            .build();
        let header = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .hexpand(true)
            .css_classes([theme::PANEL_HEADER])
            .build();
        header.append(&back);
        header.append(&title);
        header.append(&thread_reset);
        header.append(&thread_count);
        let thread_selection = gtk4::NoSelection::new(None::<gio::ListModel>);
        let thread_list = build_list(&thread_selection, host.cache(), &weak, true);
        let thread_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vexpand(true)
            .hexpand(true)
            .child(&thread_list)
            .build();
        crate::widgets::smooth_scroll::install(&thread_scroll);
        let thread_vadj = thread_scroll.vadjustment();
        let thread_status = gtk4::Label::builder()
            .margin_top(8)
            .margin_bottom(8)
            .wrap(true)
            .css_classes(["caption", "dim-label"])
            .visible(false)
            .build();
        let thread_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        thread_box.append(&header);
        thread_box.append(&thread_scroll);
        thread_box.append(&thread_status);

        let stack = gtk4::Stack::new();
        stack.set_transition_type(gtk4::StackTransitionType::None);
        stack.set_vhomogeneous(false);
        stack.set_hhomogeneous(false);
        stack.add_named(&main_box, Some("main"));
        stack.add_named(&thread_box, Some("thread"));
        stack.set_visible_child_name("main");

        // The viewer covers the entire comments panel (mounted above the
        // floating composer on `outer`). `overlay` stays separate from the
        // composer so Esc inside the composer never closes the thread, and
        // acts as the neutral focus sink so Space bubbles up to the player.
        let viewer = ImageViewer::new(host.client().clone());
        let overlay = gtk4::Overlay::builder()
            .child(&stack)
            .focusable(true)
            .css_classes([theme::REPLY_OVERLAY])
            .build();
        {
            // Capture phase: Esc-to-leave-thread wins over focused children
            // inside the lists; only while focus is inside `overlay`.
            let keys = gtk4::EventControllerKey::new();
            keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let weak = weak.clone();
            keys.connect_key_pressed(move |_, key, _, state| match weak.upgrade() {
                Some(this) => this.on_key(key, state),
                None => glib::Propagation::Proceed,
            });
            overlay.add_controller(keys);
        }
        {
            // Capture phase on the viewer overlay itself (sits above the
            // floating composer in `outer`).
            let keys = gtk4::EventControllerKey::new();
            keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let viewer_weak = Rc::downgrade(&viewer);
            keys.connect_key_pressed(move |_, key, _, state| match viewer_weak.upgrade() {
                Some(v) => v.on_key(key, state),
                None => glib::Propagation::Proceed,
            });
            viewer.widget().add_controller(keys);
        }

        // The composer sits under the lists (outside the stack: it stays
        // while the thread or the status page shows).
        let composer = ReplyComposer::new();
        {
            let weak = weak.clone();
            composer.set_on_send(move || {
                if let Some(this) = weak.upgrade() {
                    this.send();
                }
            });
        }
        let emotes = EmotePicker::new(Rc::clone(host.cache()));
        composer.set_emote_popover(emotes.popover());
        {
            let composer = Rc::downgrade(&composer);
            emotes.set_on_pick(move |text| {
                if let Some(composer) = composer.upgrade() {
                    composer.insert_text(text);
                }
            });
        }
        {
            let composer = Rc::downgrade(&composer);
            emotes.set_on_backspace(move || {
                if let Some(composer) = composer.upgrade() {
                    composer.backspace();
                }
            });
        }
        {
            let weak = weak.clone();
            emotes.set_on_load(move || {
                if let Some(this) = weak.upgrade() {
                    this.load_emotes();
                }
            });
        }
        composer.set_mention_popup(MentionPopup::new(Rc::clone(host.cache())));
        {
            let weak = weak.clone();
            composer.set_on_picture(move |id, bytes, mime| {
                if let Some(this) = weak.upgrade() {
                    this.upload_picture(id, bytes, mime);
                }
            });
        }
        {
            let host = Rc::downgrade(&host);
            composer.set_on_notice(move |text| {
                if let Some(host) = host.upgrade() {
                    host.toast(text);
                }
            });
        }
        {
            let weak = weak.clone();
            composer.set_on_mention(move |keyword| {
                if let Some(this) = weak.upgrade() {
                    this.want_mentions(keyword);
                }
            });
        }
        overlay.set_vexpand(true);
        let composer_spacer = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .height_request(crate::widgets::reply_composer::DEFAULT_COLLAPSED_HEIGHT)
            .can_target(false)
            .focusable(false)
            .build();
        composer
            .widget()
            .bind_property("visible", &composer_spacer, "visible")
            .sync_create()
            .build();
        composer.widget().set_halign(gtk4::Align::Fill);
        composer.widget().set_valign(gtk4::Align::End);
        let column = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .build();
        column.append(&overlay);
        column.append(&composer_spacer);

        let outer = gtk4::Overlay::builder()
            .child(&column)
            .css_classes([theme::PANEL_SURFACE])
            .build();
        outer.add_overlay(composer.widget());
        outer.set_measure_overlay(composer.widget(), false);
        outer.add_overlay(viewer.widget());
        outer.set_measure_overlay(viewer.widget(), false);
        let actions = Rc::new(ReplyActions::new(Rc::clone(&host)));

        Self {
            widget: outer.upcast(),
            overlay,
            stack,
            main_header,
            main_title,
            main_count,
            in_tabs: Cell::new(false),
            has_main_count: Cell::new(false),
            main_stack,
            status,
            stores,
            main_selection,
            restoring_scroll: Cell::new(None),
            vadj,
            model: RefCell::new(CommentsModel::new()),
            main_list: list,
            thread_back: back,
            thread_title: title,
            thread_reset,
            thread_list,
            thread_selection,
            thread_scroll,
            thread_vadj,
            thread_count,
            thread_status,
            thread: RefCell::new(None),
            thread_session: Cell::new(0),
            view_epoch: Cell::new(0),
            pending_scroll: Cell::new(None),
            view_anchor: RefCell::new(None),
            anchor_hook: RefCell::new(None),
            viewer,
            composer,
            composer_spacer,
            emotes,
            emote_state: RefCell::new(EmoteState::Idle),
            emote_epoch: Cell::new(0),
            mention_in_flight: Cell::new(false),
            mention_wanted: RefCell::new(None),
            actions,
            viewer_mid: Cell::new(0),
            input_disabled: Cell::new(false),
            upper_mid: Cell::new(0),
            main_pending_scroll: Cell::new(None),
            mapped: Cell::new(false),
            torn_down: Cell::new(false),
            main_job: ReadJob::default(),
            thread_job: ReadJob::default(),
            anchor_job: ReadJob::default(),
            emote_job: ReadJob::default(),
            mention_job: ReadJob::default(),
            host,
            slf: RefCell::new(None),
        }
    }

    fn connect_signals(self: &Rc<Self>) {
        {
            let weak = Rc::downgrade(self);
            self.vadj.connect_value_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.on_scroll();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.vadj.connect_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.restore_sort_scroll(true);
                    this.scroll_main_pending();
                    this.autofill_if_short();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.thread_vadj.connect_value_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.shrink_slack();
                    this.on_thread_scroll();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.thread_vadj.connect_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.scroll_pending();
                    this.autofill_thread();
                }
            });
        }
        {
            let main_header = self.main_header.downgrade();
            let weak = Rc::downgrade(self);
            self.widget.connect_notify_local(Some("root"), move |w, _| {
                if w.root().is_none() {
                    return;
                }
                let (Some(main_header), Some(this)) = (main_header.upgrade(), weak.upgrade())
                else {
                    return;
                };
                let in_tabs = crate::panels::is_in_tabs(w);
                this.in_tabs.set(in_tabs);
                this.sync_main_header();
                if in_tabs {
                    main_header.add_css_class(theme::PANEL_HEADER_COMPACT);
                } else {
                    main_header.remove_css_class(theme::PANEL_HEADER_COMPACT);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.composer.widget().connect_map(move |_| {
                let weak = weak.clone();
                glib::idle_add_local_once(move || {
                    if let Some(this) = weak.upgrade() {
                        this.sync_composer_spacer();
                    }
                });
            });
        }
        {
            let weak = Rc::downgrade(self);
            on_first_map(&self.widget, move || {
                if let Some(this) = weak.upgrade() {
                    this.mapped.set(true);
                    if !this.model.borrow().active().end || this.host.target().is_none() {
                        this.reload();
                    }
                }
            });
        }
    }

    /// Whether a mouse back button should be intercepted to protect an active
    /// comment draft or focused input.
    pub fn back_guard(&self) -> BackGuard {
        if self.torn_down.get() {
            BackGuard::Allow
        } else {
            self.composer.back_guard()
        }
    }

    /// The host's target became available or changed: start over. Before the
    /// first map this only resets, and the first map does the loading.
    pub fn reload_target(self: &Rc<Self>) {
        if self.torn_down.get() {
            return;
        }
        self.close_thread();
        self.reset_composer();
        self.reload();
    }

    fn items(&self) -> &gio::ListStore {
        &self.stores[sort_index(self.model.borrow().sort)]
    }

    fn reset_main(&self) {
        self.main_job.cancel();
        self.main_pending_scroll.set(None);
        self.restoring_scroll.set(None);
        self.set_main_count(None);
        self.upper_mid.set(0);
        self.input_disabled.set(false);
        self.composer.set_pictures_hidden(false);
        for store in &self.stores {
            store.remove_all();
        }
        self.vadj.set_value(0.0);
    }

    fn sync_main_header(&self) {
        self.main_title.set_visible(show_main_title(
            self.in_tabs.get(),
            self.has_main_count.get(),
        ));
    }

    fn set_main_count(&self, total: Option<u64>) {
        let text = total.map(format_comment_count).unwrap_or_default();
        if self.main_count.label().as_str() != text {
            self.main_count.set_label(&text);
        }
        if self.has_main_count.replace(total.is_some()) != total.is_some() {
            self.main_count.set_visible(total.is_some());
            self.sync_main_header();
        }
    }

    fn set_sort(self: &Rc<Self>, sort: ReplySort) {
        if self.torn_down.get() {
            return;
        }
        let pos = self
            .restoring_scroll
            .get()
            .unwrap_or_else(|| self.vadj.value());
        if !self.model.borrow_mut().set_sort(sort, pos) {
            return;
        }
        self.close_thread();
        self.main_job.cancel();
        self.main_pending_scroll.set(None);
        if self.current_viewer() != self.viewer_mid.get() || self.host.target().is_none() {
            self.main_selection.set_model(Some(self.items()));
            self.reload();
            return;
        }
        let (loaded, closed, pos) = {
            let model = self.model.borrow();
            let lane = model.active();
            (lane.loaded, lane.phase == Phase::Closed, lane.scroll_pos)
        };
        self.restoring_scroll.set(Some(pos));
        self.main_selection.set_model(Some(self.items()));
        if !loaded {
            self.vadj.set_value(0.0);
            self.restoring_scroll.set(None);
            self.show_status("评论", Some("加载中…"));
            self.load_page();
            return;
        }
        if closed || self.items().n_items() == 0 {
            self.restoring_scroll.set(None);
            self.show_status(
                if closed {
                    "评论区已关闭"
                } else {
                    "暂无评论"
                },
                None,
            );
        } else {
            self.show_main("list");
            self.restore_sort_scroll(false);
        }
        self.schedule_autofill();
    }

    // A newly attached ListView may not have its new scroll range until layout.
    fn restore_sort_scroll(&self, after_layout: bool) {
        if let Some(pos) = self.restoring_scroll.get() {
            self.vadj.set_value(pos);
            if (self.vadj.value() - pos).abs() <= 0.5
                || (after_layout
                    && self.vadj.page_size() > 0.0
                    && self.vadj.upper() > self.vadj.page_size())
            {
                self.restoring_scroll.set(None);
            }
        }
    }

    fn thread_visible(&self) -> bool {
        self.stack.visible_child_name().as_deref() == Some("thread")
    }

    /// Switch the main page; while the thread is open it only takes effect
    /// when the thread closes.
    fn show_main(&self, name: &'static str) {
        self.main_stack.set_visible_child_name(name);
    }

    fn show_status(&self, title: &str, description: Option<&str>) {
        self.status.set_title(title);
        self.status.set_description(description);
        self.show_main("status");
    }

    fn current_viewer(&self) -> i64 {
        let client = self.host.client();
        client
            .viewer_mid()
            .filter(|_| client.has_cookie("bili_jct"))
            .unwrap_or(0)
    }

    fn reload(self: &Rc<Self>) {
        if self.torn_down.get() {
            return;
        }
        let viewer = self.current_viewer();
        if self.viewer_mid.replace(viewer) != viewer {
            self.reset_emotes();
            self.composer.clear_pictures();
        }
        if self.host.target().is_none() {
            self.show_no_target();
            return;
        }
        self.model.borrow_mut().restart();
        self.reset_main();
        self.refresh_composer();
        self.show_status("评论", Some("加载中…"));
        self.load_page();
    }

    fn load_page(self: &Rc<Self>) {
        if self.torn_down.get() || !self.mapped.get() {
            return;
        }
        let Some(target) = self.host.target() else {
            self.show_no_target();
            return;
        };
        let Some(ticket) = self.model.borrow_mut().begin_load() else {
            return;
        };
        let client = self.host.client().clone();
        let sort = self.model.borrow().sort;
        let offset = self.model.borrow().active().offset.clone();
        let ticket_gen = self.host.generation();
        let job =
            runtime::spawn(async move { client.replies(target, sort, offset.as_deref()).await });
        let instance = self.main_job.start(job.abort_handle());
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = job.await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if !this.main_job.finish(instance)
                || this.torn_down.get()
                || this.host.generation() != ticket_gen
                || this.host.target() != Some(target)
            {
                return;
            }
            match result {
                Ok(Ok(page)) => this.on_loaded(ticket, page),
                Ok(Err(bili_api::Error::CommentsClosed { .. })) => this.on_closed(ticket),
                Ok(Err(e)) => this.on_failed(ticket, &e.to_string()),
                Err(e) => this.on_failed(ticket, &format!("comments join: {e}")),
            }
        });
    }

    fn on_loaded(self: &Rc<Self>, ticket: Ticket, page: ReplyPage) {
        let Some(Loaded {
            top,
            items,
            total,
            upper_mid,
            input_disabled,
            pictures_hidden,
        }) = self.model.borrow_mut().loaded(ticket, page)
        else {
            return;
        };
        let viewer = self.viewer_mid.get();
        let object = |reply, pinned| {
            let obj = ReplyObject::new(reply, ReplyKind::Main, pinned, upper_mid);
            obj.set_viewer(viewer);
            obj.set_busy(self.actions.is_busy(obj.rpid()));
            obj.set_write_allowed(self.host.write_allowed());
            obj
        };
        if total.is_some() {
            self.set_main_count(total);
        }
        if ticket.first {
            self.upper_mid.set(upper_mid);
            self.input_disabled.set(input_disabled);
            self.composer.set_pictures_hidden(pictures_hidden);
            self.refresh_composer();
            let mut seen = std::collections::HashSet::new();
            for reply in top {
                seen.insert(reply.rpid);
                self.items().append(&object(reply, true));
            }
            for reply in items {
                if seen.contains(&reply.rpid) {
                    continue;
                }
                self.items().append(&object(reply, false));
            }
        } else {
            for reply in items {
                self.items().append(&object(reply, false));
            }
        }
        if self.items().n_items() > 0 {
            self.show_main("list");
        } else if self.model.borrow().active().end {
            self.show_status("暂无评论", None);
            return;
        }
        self.schedule_autofill();
    }

    fn schedule_autofill(self: &Rc<Self>) {
        if self.model.borrow().can_autofill() {
            let generation = self.model.borrow().generation;
            let weak = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = weak.upgrade()
                    && this.model.borrow().generation == generation
                {
                    this.autofill_if_short();
                }
            });
        }
    }

    fn show_no_target(&self) {
        self.model.borrow_mut().no_target();
        self.reset_main();
        self.refresh_composer();
        self.show_status("评论区不可用", None);
    }

    fn on_closed(&self, ticket: Ticket) {
        if self.model.borrow_mut().closed(ticket) {
            self.show_status("评论区已关闭", None);
        }
    }

    fn on_failed(&self, ticket: Ticket, message: &str) {
        let empty = self.items().n_items() == 0;
        if !self.model.borrow_mut().failed(ticket, empty) {
            return;
        }
        if empty {
            self.show_status("评论加载失败", Some(message));
        } else {
            self.host.toast(message);
        }
    }

    fn on_scroll(self: &Rc<Self>) {
        if self.restoring_scroll.get().is_some() || !self.model.borrow().active().loaded {
            return;
        }
        let upper = self.vadj.upper();
        let value = self.vadj.value();
        let page = self.vadj.page_size();
        if self
            .model
            .borrow_mut()
            .scroll_should_load(upper, value, page)
        {
            self.load_page();
        }
    }

    fn autofill_if_short(self: &Rc<Self>) {
        if !self.model.borrow().active().loaded || !self.model.borrow().can_autofill() {
            return;
        }
        if content_shorter_than_viewport(self.vadj.upper(), self.vadj.page_size()) {
            self.load_page();
        }
    }

    // ---- 「评论详情」 thread ----

    /// Open the thread of `obj` (a main-list item). `focus` (non-zero) is a
    /// preview line's rpid: scrolled to and highlighted if page 1 has it.
    fn open_thread(self: &Rc<Self>, obj: &ReplyObject, focus: u64) {
        self.open_thread_with(obj, focus, None);
    }

    /// Open the thread of `anchor.root` (a message's comment) without it
    /// being on the main list: fetch its page 1 for the root comment, then
    /// open the thread on that page, highlighting `anchor.focus` if the
    /// page has it. Another target, or any thread open / close (another
    /// thread, sort, reload, switch) before the page lands, drops it; a
    /// gone root or a failure stays on the main list and toasts.
    pub fn open_anchor(self: &Rc<Self>, anchor: ThreadAnchor) {
        if self.torn_down.get() {
            return;
        }
        let current = self.host.target();
        if !anchor_applies(current, &anchor) {
            tracing::debug!(
                current = ?current.map(|t| t.kind),
                anchor = anchor.target.kind,
                "comment anchor: other target, main list only"
            );
            return;
        }
        // Bumps the thread session: later opens / closes bump it again.
        self.close_thread();
        let session = self.thread_session.get();
        let host_gen = self.host.generation();
        let client = self.host.client().clone();
        let (target, root) = (anchor.target, anchor.root);
        let focus = u64::try_from(anchor.focus).unwrap_or(0);
        tracing::debug!(root, "comment anchor fetch");
        let this = Rc::downgrade(self);
        let job = runtime::spawn(async move { client.reply_children(target, root, 1).await });
        let instance = self.anchor_job.start(job.abort_handle());
        glib::spawn_future_local(async move {
            let result = job.await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if !this.anchor_job.finish(instance)
                || this.torn_down.get()
                || this.host.generation() != host_gen
                || this.host.target() != Some(target)
                || this.thread_session.get() != session
            {
                tracing::debug!(root, "comment anchor dropped");
                return;
            }
            let result = match result {
                Ok(result) => anchor_page(result, root),
                Err(e) => Err(format!("评论加载失败：comments join: {e}")),
            };
            match result {
                Ok((reply, page)) => {
                    let obj = ReplyObject::new(reply, ReplyKind::Main, false, page.upper_mid);
                    obj.set_viewer(this.viewer_mid.get());
                    obj.set_write_allowed(this.host.write_allowed());
                    this.open_thread_with(&obj, focus, Some(page));
                }
                Err(message) => {
                    tracing::debug!(root, "comment anchor not opened");
                    this.host.toast(&message);
                }
            }
        });
    }

    /// `first`: page 1, already fetched (anchored opens).
    fn open_thread_with(
        self: &Rc<Self>,
        obj: &ReplyObject,
        focus: u64,
        first: Option<ReplyChildPage>,
    ) {
        if self.torn_down.get() || self.host.target().is_none() {
            return;
        }
        self.close_thread();
        let session = self.thread_session.get();
        let mut root = obj.reply().clone();
        // Carry votes confirmed since the main-list page into `ThreadModel`.
        root.action = obj.action();
        root.like = obj.like();
        let store = gio::ListStore::new::<ReplyObject>();
        let root_obj = ReplyObject::new(
            root.clone(),
            ReplyKind::Root { has_kids: false },
            obj.pinned(),
            obj.upper_mid(),
        );
        root_obj.set_viewer(self.viewer_mid.get());
        root_obj.set_write_allowed(self.host.write_allowed());
        // The main-list item may carry votes confirmed since its page.
        root_obj.set_vote(obj.action(), obj.like());
        root_obj.set_busy(obj.busy());
        store.append(&root_obj);
        let model = ThreadModel::new(session, &root, obj.pinned(), obj.upper_mid(), focus);
        tracing::debug!(
            root = root.rpid,
            focus,
            count = root.reply_count,
            "comment thread open"
        );
        self.thread_selection.set_model(Some(&store));
        *self.thread.borrow_mut() = Some(ThreadView {
            model,
            store,
            viewer: self.viewer_mid.get(),
            actions: Rc::clone(&self.actions),
            slack: None,
        });
        self.thread_vadj.set_value(0.0);
        let had_focus = self.has_focus_within();
        let composer_focused = self.composer_has_focus();
        self.stack.set_visible_child_name("thread");
        // Replies cannot carry images.
        self.composer.set_thread_open(true);
        // Park focus on the neutral overlay so Esc reaches `on_key` without
        // Space activating `thread_back` or being eaten by the list. Keep
        // focus untouched on anchored opens (`first.is_some()`) and when the
        // composer already holds focus.
        if had_focus || (first.is_none() && !composer_focused) {
            self.park_panel_focus();
        }
        self.refresh_thread_status();
        match first {
            Some(page) => {
                let ticket = self
                    .thread
                    .borrow_mut()
                    .as_mut()
                    .and_then(|view| view.model.begin_load());
                if let Some(ticket) = ticket {
                    self.on_thread_loaded(ticket, page);
                }
            }
            None => self.load_thread_page(),
        }
    }

    /// Rebuild the thread store around the current focus root (`None`
    /// keeps scroll at 0; `Some(id)` scrolls to and highlights nothing extra,
    /// returning viewport to that node after popping).
    fn rebuild_thread_view(self: &Rc<Self>, scroll_to_rpid: Option<u64>) {
        self.release_anchor();
        self.pending_scroll.set(None);
        let epoch = self.view_epoch.get().wrapping_add(1);
        self.view_epoch.set(epoch);
        let had_focus = self.has_focus_within();
        let (store, scroll_pos, default_name, autofill) = {
            let mut thread = self.thread.borrow_mut();
            let Some(view) = thread.as_mut() else {
                return;
            };
            view.slack = None;
            if !view.model.is_focused() {
                view.model.scroll = ScrollTrigger::new();
            }
            let store = gio::ListStore::new::<ReplyObject>();
            let (root, root_ph, pinned) = view.model.active_root();
            let root_obj = ReplyObject::new(
                root,
                ReplyKind::Root {
                    has_kids: view.model.tree.has_rows(),
                },
                pinned,
                view.model.upper_mid,
            );
            root_obj.set_placeholder(root_ph);
            root_obj.set_viewer(view.viewer);
            root_obj.set_write_allowed(self.host.write_allowed());
            root_obj.set_busy(view.actions.is_busy(root_obj.rpid()));
            store.append(&root_obj);
            for row in view.model.tree.rows() {
                if let Some(obj) = view.object(&row) {
                    store.append(&obj);
                }
            }
            view.store = store.clone();
            let scroll_pos = scroll_to_rpid.and_then(|id| view.model.tree.position(id));
            let default_name = (view.model.is_focused() && root_ph.is_none())
                .then(|| root_obj.reply().author.name.clone())
                .filter(|s| !s.is_empty());
            (store, scroll_pos, default_name, view.model.can_autofill())
        };
        self.thread_selection.set_model(Some(&store));
        self.composer.set_target(None);
        self.composer.set_default_reply(default_name.as_deref());
        self.refresh_thread_status();
        if let Some(pos) = scroll_pos {
            self.pending_scroll.set(Some((epoch, pos + 1)));
            // Also fire from an idle once in case the new view's total
            // height equals the previous one so `vadj::changed` does not fire.
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.scroll_pending();
                }
            });
        } else {
            self.thread_vadj.set_value(0.0);
        }
        if had_focus {
            self.park_panel_focus();
        }
        if autofill {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_thread();
                }
            });
        }
    }

    /// Focus the thread view on depth-3 branch `rpid`.
    fn push_focus(self: &Rc<Self>, rpid: u64) {
        let pushed = {
            let mut thread = self.thread.borrow_mut();
            let Some(view) = thread.as_mut() else {
                return;
            };
            if !view.model.push_focus(rpid) {
                return;
            }
            (view.model.root_rpid, view.model.focused_count())
        };
        tracing::debug!(
            root = pushed.0,
            focus = rpid,
            count = pushed.1,
            "comment branch focus"
        );
        self.rebuild_thread_view(None);
    }

    /// Pop one focus level; returns `false` if already at the top-level root.
    fn pop_focus(self: &Rc<Self>) -> bool {
        let popped = {
            let mut thread = self.thread.borrow_mut();
            let Some(view) = thread.as_mut() else {
                return false;
            };
            let Some(popped) = view.model.pop_focus() else {
                return false;
            };
            (view.model.root_rpid, popped, view.model.focused_rpid())
        };
        tracing::debug!(
            root = popped.0,
            popped = popped.1,
            focus = ?popped.2,
            "comment branch pop"
        );
        self.rebuild_thread_view(Some(popped.1));
        true
    }

    /// Return directly to the top-level root comment (`全部回复`).
    fn reset_focus(self: &Rc<Self>) {
        let first = {
            let mut thread = self.thread.borrow_mut();
            let Some(view) = thread.as_mut() else {
                return;
            };
            let Some(first) = view.model.reset_focus() else {
                return;
            };
            (view.model.root_rpid, first)
        };
        tracing::debug!(root = first.0, first = first.1, "comment branch reset");
        self.rebuild_thread_view(Some(first.1));
    }

    /// Back button / Esc: the viewer first, then pop focus, then close thread.
    fn back(self: &Rc<Self>) {
        if self.viewer.is_open() {
            self.viewer.close();
        } else if !self.pop_focus() {
            self.close_thread();
        }
    }

    /// Close the viewer and the thread (if open) and drop the thread's
    /// store; late thread pages are discarded. Idempotent.
    fn close_thread(&self) {
        self.thread_job.cancel();
        self.anchor_job.cancel();
        self.viewer.close();
        // The default target changes (thread root ↔ root comment).
        self.composer.set_default_reply(None);
        self.composer.set_target(None);
        self.composer.set_thread_open(false);
        self.thread_session
            .set(self.thread_session.get().wrapping_add(1));
        self.view_epoch.set(self.view_epoch.get().wrapping_add(1));
        self.pending_scroll.set(None);
        self.release_anchor();
        let view = self.thread.borrow_mut().take();
        self.thread_selection.set_model(None::<&gio::ListModel>);
        if let Some(view) = view {
            tracing::debug!(
                root = view.model.root_rpid,
                loaded = view.model.loaded_count(),
                "comment thread closed"
            );
        }
        self.thread_reset.set_visible(false);
        self.thread_status.set_visible(false);
        if self.thread_visible() {
            let had_focus = self.has_focus_within();
            self.stack.set_visible_child_name("main");
            if had_focus {
                self.park_panel_focus();
            }
        }
    }

    /// Park focus on the neutral comment-area overlay so Esc stays inside the
    /// panel while Space / arrows / Enter bubble up to the player.
    fn park_panel_focus(&self) {
        if self.torn_down.get() {
            return;
        }
        self.overlay.set_focusable(true);
        self.overlay.grab_focus();
    }

    /// Keep the bottom spacer matched to the composer's collapsed single-line
    /// border-box height (including CSS border/padding, e.g. under font scaling)
    /// without resizing during expansion.
    fn sync_composer_spacer(&self) {
        let composer = self.composer.widget();
        if self.torn_down.get() || self.composer.is_expanded() || !composer.is_mapped() {
            return;
        }
        let for_width = self.widget.width();
        let (min_h, _, _, _) = composer.measure(
            gtk4::Orientation::Vertical,
            if for_width > 0 { for_width } else { -1 },
        );
        let alloc_h = composer
            .compute_bounds(&self.widget)
            .map(|b| b.height().ceil() as i32)
            .unwrap_or(0);
        let h = alloc_h.max(min_h);
        if h > 0 && self.composer_spacer.height_request() != h {
            self.composer_spacer.set_height_request(h);
        }
    }

    /// The window's focus is inside the comment area (`overlay` itself,
    /// lists, status page, or image viewer — not the composer sibling).
    fn has_focus_within(&self) -> bool {
        let area = self.overlay.upcast_ref::<gtk4::Widget>();
        let viewer = self.viewer.widget().upcast_ref::<gtk4::Widget>();
        self.widget.root().and_then(|r| r.focus()).is_some_and(|f| {
            &f == area || f.is_ancestor(area) || &f == viewer || f.is_ancestor(viewer)
        })
    }

    /// The window's focus is inside the composer sibling.
    fn composer_has_focus(&self) -> bool {
        let composer = self.composer.widget().upcast_ref::<gtk4::Widget>();
        self.widget
            .root()
            .and_then(|r| r.focus())
            .is_some_and(|f| &f == composer || f.is_ancestor(composer))
    }

    fn on_key(
        self: &Rc<Self>,
        key: gtk4::gdk::Key,
        state: gtk4::gdk::ModifierType,
    ) -> glib::Propagation {
        if self.viewer.is_open() {
            return self.viewer.on_key(key, state);
        }
        if key == gtk4::gdk::Key::Escape && self.thread_visible() {
            if !self.pop_focus() {
                self.close_thread();
            }
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }

    fn open_viewer(&self, obj: &ReplyObject, index: u32) {
        let pics = &obj.reply().pictures;
        if pics.is_empty() {
            return;
        }
        self.viewer.open(Rc::from(pics.as_slice()), index as usize);
    }

    /// The toggle of `row` (node `rpid`) was clicked. Only the subtree is
    /// spliced (the node's item stays), and the toggle is held at its
    /// viewport y through the next frame's layout ([`Self::hold_anchor`]),
    /// growing the bottom slack when the end of the rows would clamp it.
    fn toggle_node(self: &Rc<Self>, row: &ReplyRow, rpid: u64) {
        let page = self.thread_vadj.page_size() as f32;
        let y = row
            .toggle_y(&self.thread_scroll)
            .filter(|&y| y + reply_toggle::SIZE as f32 > 0.0 && y < page);
        let (store, ops) = {
            let mut thread = self.thread.borrow_mut();
            let Some(view) = thread.as_mut() else {
                return;
            };
            let edits = view.model.tree.toggle(rpid);
            if edits.is_empty() {
                return;
            }
            (view.store.clone(), view.ops(edits))
        };
        let item = row.bound_object();
        // A fully visible row becomes the list's scroll anchor where it is
        // (no scroll), so GTK keeps it in place in its own layout pass and
        // the correction below has nothing to do except at the very end.
        if let Some(item) = &item
            && let Some(pos) = store.find(item)
            && let Some(top) = probe_y(row, Probe::Top, &self.thread_scroll)
            && top >= 0.0
            && top + row.height() as f32 <= page
        {
            let info = gtk4::ScrollInfo::new();
            info.set_enable_horizontal(false);
            info.set_enable_vertical(false);
            self.thread_list
                .scroll_to(pos, gtk4::ListScrollFlags::NONE, Some(info));
        }
        apply_store_ops(&store, ops);
        if let (Some(y), Some(item)) = (y, item) {
            self.hold_anchor(ViewAnchor {
                epoch: self.view_epoch.get(),
                row: row.downgrade(),
                item,
                probe: Probe::Toggle,
                y,
                grow: true,
                passes: 0,
            });
        }
    }

    /// Hold `anchor` during the next frame: a one-shot frame clock `layout`
    /// handler runs after GTK's layout pass and, if the point moved, scrolls
    /// it back (and sizes the slack); that queues another layout pass in
    /// the same frame, so the first painted frame is already corrected.
    /// `after-paint` of that frame removes both handlers. No timer, no tick.
    fn hold_anchor(self: &Rc<Self>, anchor: ViewAnchor) {
        self.release_anchor();
        let Some(clock) = self.thread_list.frame_clock() else {
            return;
        };
        *self.view_anchor.borrow_mut() = Some(anchor);
        let layout = {
            let weak = Rc::downgrade(self);
            clock.connect_layout(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.reanchor();
                }
            })
        };
        let after = {
            let weak = Rc::downgrade(self);
            clock.connect_after_paint(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.release_anchor();
                }
            })
        };
        *self.anchor_hook.borrow_mut() = Some((clock, [layout, after]));
        self.thread_list.queue_allocate();
    }

    /// Drop the held anchor and its frame clock handlers. Idempotent.
    fn release_anchor(&self) {
        let hook = self.anchor_hook.borrow_mut().take();
        if let Some((clock, ids)) = hook {
            for id in ids {
                clock.disconnect(id);
            }
        }
        self.view_anchor.borrow_mut().take();
    }

    /// One correction pass after a layout pass (see [`Self::hold_anchor`]).
    fn reanchor(&self) {
        let state = self.view_anchor.borrow_mut().as_mut().map(|a| {
            a.passes += 1;
            (
                a.epoch,
                a.row.upgrade(),
                a.item.clone(),
                a.probe,
                a.y,
                a.grow,
                a.passes,
            )
        });
        let Some((epoch, row, item, probe, was, grow, passes)) = state else {
            return;
        };
        let row = row.filter(|r| r.bound_object().as_ref() == Some(&item));
        let Some(row) = row.filter(|_| epoch == self.view_epoch.get()) else {
            self.release_anchor();
            return;
        };
        let Some(now) = probe_y(&row, probe, &self.thread_scroll) else {
            // GTK's layout pushed the row out of view (rows off screen are
            // neither allocated nor mapped). Bring it back in view; the next
            // pass measures it and scrolls it to where it was.
            let pos = self
                .thread
                .borrow()
                .as_ref()
                .and_then(|v| v.store.find(&item));
            match pos {
                Some(pos) if passes <= MAX_REANCHOR_PASSES => {
                    tracing::debug!(pass = passes, "comment thread re-anchor: row off screen");
                    self.thread_list
                        .scroll_to(pos, gtk4::ListScrollFlags::NONE, None);
                }
                _ => self.release_anchor(),
            }
            return;
        };
        let v = &self.thread_vadj;
        let current = self.slack_target();
        let laid = self.slack_laid().unwrap_or(current);
        let geometry = Geometry::new(v.value(), v.upper(), v.page_size(), laid);
        let plan = reanchor_plan(geometry, current, was, now, grow);
        match plan {
            Plan::Done => self.release_anchor(),
            Plan::Adjust { .. } if passes > MAX_REANCHOR_PASSES => {
                tracing::debug!(was, now, "comment thread re-anchor gave up");
                self.release_anchor();
            }
            Plan::Adjust { slack, value } => {
                tracing::debug!(was, now, slack, pass = passes, "comment thread re-anchor");
                if slack != current {
                    self.set_slack(slack);
                }
                if let Some(value) = value {
                    // Clamped by the current range if the slack is not laid
                    // out yet; the next pass finishes.
                    v.set_value(value);
                }
            }
        }
    }

    /// Set the bottom slack to `height` px: a blank last store item while
    /// positive. Never removes the item synchronously (this can run inside
    /// the list's allocation); an emptied item is dropped from an idle once
    /// it is 0 px tall, which changes nothing on screen.
    fn set_slack(&self, height: i32) {
        let height = height.max(0);
        let (store, existing) = {
            let thread = self.thread.borrow();
            let Some(view) = thread.as_ref() else {
                return;
            };
            (view.store.clone(), view.slack.clone())
        };
        match existing {
            Some(obj) => {
                obj.set_kind(ReplyKind::Slack { height });
                if height == 0 {
                    let weak = self.slf.borrow().clone().unwrap_or_default();
                    glib::idle_add_local_once(move || {
                        if let Some(this) = weak.upgrade() {
                            this.drop_empty_slack();
                        }
                    });
                }
            }
            None if height > 0 => {
                let obj = ReplyObject::new(Reply::default(), ReplyKind::Slack { height }, false, 0);
                if let Some(view) = self.thread.borrow_mut().as_mut() {
                    view.slack = Some(obj.clone());
                }
                store.append(&obj);
            }
            None => {}
        }
    }

    /// Remove the slack item if it is (still) 0 px.
    fn drop_empty_slack(&self) {
        let removed = {
            let mut thread = self.thread.borrow_mut();
            let Some(view) = thread.as_mut() else {
                return;
            };
            if view.slack.as_ref().is_none_or(|o| o.slack_height() > 0) {
                return;
            }
            view.slack.take().map(|obj| (view.store.clone(), obj))
        };
        if let Some((store, obj)) = removed
            && let Some(pos) = store.find(&obj)
        {
            store.remove(pos);
        }
    }

    /// Height the slack item has in the current layout (`None`: no slack
    /// item, or it has no row).
    fn slack_laid(&self) -> Option<i32> {
        self.thread
            .borrow()
            .as_ref()
            .and_then(|v| v.slack.as_ref())
            .and_then(ReplyObject::slack_laid)
    }

    /// Rows height without the slack (the list's `upper` minus the laid
    /// slack).
    fn thread_content_height(&self) -> f64 {
        self.thread_vadj.upper() - f64::from(self.slack_laid().unwrap_or(0))
    }

    /// The user scrolled: the slack follows to the part still in view and
    /// never grows. Not while an anchor is held (that pass owns the slack).
    fn shrink_slack(&self) {
        let current = self.slack_target();
        if current == 0 || self.anchor_hook.borrow().is_some() || self.slack_laid().is_none() {
            return;
        }
        let v = &self.thread_vadj;
        let slack = slack_after_scroll(
            current,
            v.value(),
            v.page_size(),
            self.thread_content_height(),
        );
        if slack != current {
            self.set_slack(slack);
        }
    }

    /// A row in view to hold while a page lands under the slack: the first
    /// bound row whose top is in the viewport.
    fn page_anchor(&self) -> Option<ViewAnchor> {
        if self.slack_target() == 0 {
            return None;
        }
        let page = self.thread_vadj.page_size() as f32;
        let mut child = self.thread_list.first_child();
        while let Some(w) = child {
            child = w.next_sibling();
            let Some(row) = w.first_child().and_downcast::<ReplyRow>() else {
                continue;
            };
            let Some(item) = row.bound_object() else {
                continue;
            };
            if matches!(item.kind(), ReplyKind::Slack { .. }) || !row.is_mapped() {
                continue;
            }
            let Some(y) = probe_y(&row, Probe::Top, &self.thread_scroll) else {
                continue;
            };
            if (0.0..page).contains(&y) {
                return Some(ViewAnchor {
                    epoch: self.view_epoch.get(),
                    row: row.downgrade(),
                    item,
                    probe: Probe::Top,
                    y,
                    grow: false,
                    passes: 0,
                });
            }
        }
        None
    }

    /// Requested slack height (0 = no slack item).
    fn slack_target(&self) -> i32 {
        self.thread
            .borrow()
            .as_ref()
            .and_then(|v| v.slack.as_ref())
            .map_or(0, |o| o.slack_height())
    }

    fn refresh_thread_status(&self) {
        let thread = self.thread.borrow();
        let Some(view) = thread.as_ref() else {
            return;
        };
        let focused = view.model.is_focused();
        self.thread_back
            .set_tooltip_text(Some(if focused { "返回上一层" } else { "返回" }));
        self.thread_title.set_label(if focused {
            "分支详情"
        } else {
            "评论详情"
        });
        self.thread_reset.set_visible(focused);
        self.thread_count.set_label(&if focused {
            format!("该分支共 {} 条", view.model.focused_count())
        } else {
            format!("相关回复共 {} 条", view.model.count())
        });
        match view.model.status() {
            Some(text) => {
                self.thread_status.set_label(&text);
                self.thread_status.set_visible(true);
            }
            None => self.thread_status.set_visible(false),
        }
    }

    fn load_thread_page(self: &Rc<Self>) {
        if self.torn_down.get() {
            return;
        }
        let Some(target) = self.host.target() else {
            return;
        };
        let (ticket, root) = {
            let mut thread = self.thread.borrow_mut();
            let Some(view) = thread.as_mut() else {
                return;
            };
            let Some(ticket) = view.model.begin_load() else {
                return;
            };
            (ticket, view.model.root_rpid)
        };
        self.refresh_thread_status();
        tracing::debug!(root, page = ticket.page, "comment thread page");
        let client = self.host.client().clone();
        let host_gen = self.host.generation();
        let this = Rc::downgrade(self);
        let job =
            runtime::spawn(async move { client.reply_children(target, root, ticket.page).await });
        let instance = self.thread_job.start(job.abort_handle());
        glib::spawn_future_local(async move {
            let result = job.await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if !this.thread_job.finish(instance)
                || this.torn_down.get()
                || this.host.generation() != host_gen
                || this.host.target() != Some(target)
            {
                return;
            }
            match result {
                Ok(Ok(page)) => this.on_thread_loaded(ticket, page),
                Ok(Err(bili_api::Error::CommentsClosed { .. })) => {
                    this.on_thread_done(ticket, |m, t| m.closed(t));
                }
                Ok(Err(e)) => {
                    let message = e.to_string();
                    this.on_thread_done(ticket, |m, t| m.failed(t, &message));
                }
                Err(e) => {
                    let message = format!("comments join: {e}");
                    this.on_thread_done(ticket, |m, t| m.failed(t, &message));
                }
            }
        });
    }

    fn on_thread_loaded(self: &Rc<Self>, ticket: ThreadTicket, page: ReplyChildPage) {
        let total = page.total;
        let (store, ops, scroll_to, autofill, focused, highlight, filled_root) = {
            let mut thread = self.thread.borrow_mut();
            let Some(view) = thread.as_mut() else {
                return;
            };
            let prev_focused_id = view.model.focused_rpid();
            let was_placeholder = prev_focused_id
                .and_then(|id| view.model.tree.node_placeholder(id))
                .is_some();
            let Some(loaded) = view.model.loaded(ticket, page) else {
                return;
            };
            let filled_root = if was_placeholder
                && let Some(fid) = prev_focused_id
                && view.model.tree.node_placeholder(fid).is_none()
            {
                view.model.tree.get(fid).cloned()
            } else {
                None
            };
            tracing::debug!(
                root = view.model.root_rpid,
                page = ticket.page,
                loaded = view.model.loaded_count(),
                total,
                end = view.model.end,
                login_hint = view.model.login_hint,
                focused = loaded.focused,
                "comment thread page loaded"
            );
            (
                view.store.clone(),
                view.ops(loaded.edits),
                loaded.scroll_to,
                view.model.can_autofill(),
                loaded.focused,
                loaded.highlight,
                filled_root,
            )
        };
        if focused {
            self.rebuild_thread_view(Some(highlight));
            return;
        }
        // New rows fill the slack first: hold what is in view while they
        // land and let the slack shrink under them.
        let anchor = self.page_anchor();
        apply_store_ops(&store, ops);
        if let Some(reply) = filled_root {
            if let Some(root_obj) = store.item(0).and_downcast::<ReplyObject>() {
                root_obj.replace_content(reply.clone(), None);
            }
            let name = (!reply.author.name.is_empty()).then_some(reply.author.name.as_str());
            self.composer.set_default_reply(name);
        }
        if let Some(anchor) = anchor {
            self.hold_anchor(anchor);
        }
        if let Some(pos) = scroll_to {
            // +1: the root comment is store item 0.
            self.pending_scroll
                .set(Some((self.view_epoch.get(), pos + 1)));
        }
        self.refresh_thread_status();
        if autofill {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_thread();
                }
            });
        }
    }

    /// A thread page ended in an error or a closed comment area.
    fn on_thread_done(
        &self,
        ticket: ThreadTicket,
        apply: impl FnOnce(&mut ThreadModel, ThreadTicket) -> bool,
    ) {
        let accepted = self
            .thread
            .borrow_mut()
            .as_mut()
            .is_some_and(|view| apply(&mut view.model, ticket));
        if accepted {
            self.refresh_thread_status();
        }
    }

    /// The thread list was laid out (its adjustment changed): run the
    /// pending focus scroll once, after this layout pass, so the target row
    /// has an (estimated) position.
    fn scroll_pending(self: &Rc<Self>) {
        let Some((epoch, pos)) = self.pending_scroll.take() else {
            return;
        };
        let this = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(this) = this.upgrade()
                && this.view_epoch.get() == epoch
                && pos < this.thread_selection.n_items()
            {
                this.thread_list
                    .scroll_to(pos, gtk4::ListScrollFlags::NONE, None);
            }
        });
    }

    fn on_thread_scroll(self: &Rc<Self>) {
        // The slack is not content: measure the end of the rows.
        let upper = self.thread_content_height();
        let value = self.thread_vadj.value();
        let page = self.thread_vadj.page_size();
        let go = self.thread.borrow_mut().as_mut().is_some_and(|view| {
            !view.model.is_focused() && view.model.scroll.on_scroll(upper, value, page)
        });
        if go {
            self.load_thread_page();
        }
    }

    fn autofill_thread(self: &Rc<Self>) {
        let can = self
            .thread
            .borrow()
            .as_ref()
            .is_some_and(|view| view.model.can_autofill());
        if can
            && content_shorter_than_viewport(
                self.thread_content_height(),
                self.thread_vadj.page_size(),
            )
        {
            self.load_thread_page();
        }
    }

    // ---- writes ----

    fn refresh_composer(&self) {
        let composer = &self.composer;
        composer.widget().set_visible(self.host.target().is_some());
        composer.set_availability(if !self.host.write_allowed() {
            Availability::ReadOnly
        } else if self.viewer_mid.get() == 0 {
            Availability::LoggedOut
        } else if self.input_disabled.get() {
            Availability::Disabled
        } else {
            Availability::Ready
        });
    }

    /// Request the emote panel unless it is loaded or loading (picker
    /// opened, or「重试」).
    fn load_emotes(self: &Rc<Self>) {
        if self.torn_down.get() || !self.host.write_allowed() {
            return;
        }
        if matches!(
            *self.emote_state.borrow(),
            EmoteState::Loading | EmoteState::Ready
        ) {
            return;
        }
        self.emote_state.replace(EmoteState::Loading);
        self.emotes.show_loading();
        let client = self.host.client().clone();
        let epoch = self.emote_epoch.get();
        let task = runtime::spawn(async move { client.emote_panel().await });
        let instance = self.emote_job.start(task.abort_handle());
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if !this.emote_job.finish(instance)
                || this.torn_down.get()
                || !this.host.write_allowed()
                || this.emote_epoch.get() != epoch
            {
                return;
            }
            match result {
                Ok(Ok(panel)) => {
                    tracing::info!(
                        packages = panel.packages.len(),
                        emotes = panel.emote_count(),
                        "emote panel loaded"
                    );
                    this.emote_state.replace(EmoteState::Ready);
                    let tokens = EmoteTokens::new(
                        panel
                            .packages
                            .iter()
                            .flat_map(|p| p.emotes.iter().map(|e| e.text.as_str())),
                    );
                    this.composer.set_emote_tokens(Some(Rc::new(tokens)));
                    this.emotes.set_panel(Rc::new(panel));
                }
                Ok(Err(e)) => this.emotes_failed(&e.to_string()),
                Err(e) => this.emotes_failed(&format!("emote join: {e}")),
            }
        });
    }

    fn emotes_failed(&self, error: &str) {
        tracing::warn!(error, "emote panel failed");
        self.emote_state.replace(EmoteState::Failed);
        self.emotes.show_failed();
    }

    /// The viewer changed: the next picker open requests again. An open
    /// picker closes (it would otherwise spin with nothing in flight).
    fn reset_emotes(&self) {
        self.emote_job.cancel();
        self.emote_epoch.set(self.emote_epoch.get().wrapping_add(1));
        self.emote_state.replace(EmoteState::Idle);
        self.composer.set_emote_tokens(None);
        self.emotes.popover().popdown();
        self.emotes.reset();
    }

    /// The composer's @ keyword changed. One request at a time: a new
    /// keyword while one is in flight is fetched when that one returns.
    fn want_mentions(self: &Rc<Self>, keyword: Option<String>) {
        if self.torn_down.get() || !self.host.write_allowed() || keyword.is_none() {
            self.mention_job.cancel();
            self.mention_in_flight.set(false);
            self.mention_wanted.replace(None);
            return;
        }
        let fire = keyword.clone().filter(|_| !self.mention_in_flight.get());
        self.mention_wanted.replace(keyword);
        if let Some(keyword) = fire {
            self.fetch_mentions(keyword);
        }
    }

    fn fetch_mentions(self: &Rc<Self>, keyword: String) {
        if self.torn_down.get() || !self.host.write_allowed() {
            return;
        }
        self.mention_in_flight.set(true);
        let client = self.host.client().clone();
        let generation = self.host.generation();
        let viewer = self.viewer_mid.get();
        let chars = keyword.chars().count();
        tracing::debug!(chars, "mention search");
        let this = Rc::downgrade(self);
        let query = keyword.clone();
        let task = runtime::spawn(async move { client.mention_search(&query).await });
        let instance = self.mention_job.start(task.abort_handle());
        glib::spawn_future_local(async move {
            let result = task.await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if !this.mention_job.finish(instance)
                || this.torn_down.get()
                || !this.host.write_allowed()
            {
                return;
            }
            this.mention_in_flight.set(false);
            let wanted = this.mention_wanted.borrow().clone();
            if this.host.generation() != generation || this.viewer_mid.get() != viewer {
                tracing::debug!(chars, "mention search: stale generation, dropped");
                if let Some(next) = wanted {
                    this.fetch_mentions(next);
                }
                return;
            }
            match wanted {
                None => {
                    tracing::debug!(chars, "mention search: list closed, dropped");
                    return;
                }
                Some(next) if next != keyword => {
                    tracing::debug!(
                        chars,
                        next_chars = next.chars().count(),
                        "mention search: keyword changed, dropped"
                    );
                    this.fetch_mentions(next);
                    return;
                }
                Some(_) => {}
            }
            match result {
                Ok(Ok(groups)) => {
                    let sections = mention_sections(groups, this.mention_pinned(), &keyword);
                    tracing::debug!(
                        chars,
                        users = sections.iter().map(|s| s.users.len()).sum::<usize>(),
                        "mention search ok"
                    );
                    this.composer.show_mentions(&keyword, &sections);
                }
                Ok(Err(e)) => {
                    tracing::debug!(chars, error = %e, "mention search failed");
                    this.composer.hide_mentions();
                }
                Err(e) => {
                    tracing::debug!(error = %e, "mention search join failed");
                    this.composer.hide_mentions();
                }
            }
        });
    }

    /// The user being replied to (explicit target, else the open thread's
    /// root author), unless it is the viewer: first in the suggestions.
    fn mention_pinned(&self) -> Option<MentionUser> {
        let user = match self.composer.target() {
            Some(t) => Some(MentionUser {
                mid: t.mid,
                name: t.name,
                face: t.face,
            }),
            None => self.thread.borrow().as_ref().and_then(|view| {
                let root = view.store.item(0).and_downcast::<ReplyObject>()?;
                if root.placeholder().is_some() {
                    return None;
                }
                let author = root.reply().author.clone();
                Some(MentionUser {
                    mid: author.mid,
                    name: author.name,
                    face: author.face,
                })
            }),
        };
        user.filter(|u| u.mid != self.viewer_mid.get())
    }

    /// Upload composer image `id`; the result (also a failure) goes back
    /// to the composer, which ignores ids it no longer holds.
    fn upload_picture(&self, id: u64, bytes: glib::Bytes, mime: &'static str) {
        if self.torn_down.get() {
            self.composer.set_picture_result(id, Err(()));
            return;
        }
        let composer = Rc::downgrade(&self.composer);
        self.actions.upload(bytes, mime, move |result| {
            if let Some(composer) = composer.upgrade() {
                composer.set_picture_result(id, result);
            }
        });
    }

    /// The subject changed (or the page goes): drop the draft, the images
    /// and the target; a send still in flight only toasts when it returns.
    fn reset_composer(&self) {
        self.mention_job.cancel();
        self.mention_in_flight.set(false);
        self.mention_wanted.replace(None);
        self.composer.clear();
        self.composer.set_busy(false);
    }

    /// Every item of comment `rpid` in the main list and the open thread.
    fn items_of(&self, rpid: i64) -> Vec<ReplyObject> {
        let mut stores = self.stores.to_vec();
        if let Some(view) = self.thread.borrow().as_ref() {
            stores.push(view.store.clone());
        }
        stores
            .iter()
            .flat_map(|store| {
                (0..store.n_items()).filter_map(|i| store.item(i).and_downcast::<ReplyObject>())
            })
            .filter(|o| o.rpid() == rpid && o.placeholder().is_none())
            .filter(|o| !matches!(o.kind(), ReplyKind::Slack { .. } | ReplyKind::More { .. }))
            .collect()
    }

    /// Main-list item of root comment `rpid` and its position.
    fn main_item(store: &gio::ListStore, rpid: i64) -> Option<(u32, ReplyObject)> {
        (0..store.n_items()).find_map(|i| {
            let obj = store.item(i).and_downcast::<ReplyObject>()?;
            (obj.rpid() == rpid).then_some((i, obj))
        })
    }

    fn on_row_action(self: &Rc<Self>, obj: &ReplyObject, action: RowAction) {
        if self.torn_down.get()
            || !self.host.write_allowed()
            || !obj.write_allowed()
            || obj.placeholder().is_some()
            || obj.viewer() == 0
        {
            return;
        }
        match action {
            RowAction::Like => self.vote(obj, Vote::press_like(obj.action())),
            RowAction::Dislike => self.vote(obj, Vote::press_dislike(obj.action())),
            RowAction::Reply => {
                let reply = obj.reply();
                let target = ReplyTo {
                    rpid: reply.rpid,
                    root: reply.root,
                    name: reply.author.name.clone(),
                    mid: reply.author.mid,
                    face: reply.author.face.clone(),
                };
                drop(reply);
                self.composer.set_target(Some(target));
            }
            RowAction::Delete => self.request_delete(obj),
        }
    }

    /// Like / dislike: every item of the comment is busy during the
    /// request and takes the confirmed state after it (both lists).
    fn vote(self: &Rc<Self>, obj: &ReplyObject, vote: Vote) {
        let rpid = obj.rpid();
        let busy = {
            let weak = Rc::downgrade(self);
            move |busy: bool| {
                if let Some(this) = weak.upgrade() {
                    for item in this.items_of(rpid) {
                        item.set_busy(busy);
                    }
                }
            }
        };
        let weak = Rc::downgrade(self);
        self.actions.vote(rpid, vote, busy, move || {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let items = this.items_of(rpid);
            let mut updated = None;
            for item in items {
                let (action, like) = vote_after(item.action(), item.like(), vote);
                item.set_vote(action, like);
                updated = Some((action, like));
            }
            if let Some(view) = this.thread.borrow_mut().as_mut() {
                match updated {
                    Some((action, like)) => view.model.record_vote(rpid, action, like),
                    None => view.model.apply_vote(rpid, vote),
                }
            }
        });
    }

    /// Composer send (button / Ctrl+Enter).
    fn send(self: &Rc<Self>) {
        if self.torn_down.get() || !self.host.write_allowed() || self.host.target().is_none() {
            return;
        }
        let text = self.composer.text();
        let (thread_root, default_target) = {
            let thread = self.thread.borrow();
            (
                thread.as_ref().map(|v| v.model.root_rpid),
                thread.as_ref().and_then(|v| v.model.default_reply_target()),
            )
        };
        let explicit = self.composer.target();
        let (message, root, parent) = draft_for(
            explicit.as_ref().or(default_target.as_ref()),
            thread_root,
            &text,
        );
        // From the typed text: the 「回复 @名字 :」 prefix is not a mention.
        let at = self.composer.mentions();
        // Only uploaded ones, in strip order; the composer only lets a
        // root comment with every image uploaded through.
        let pictures = self.composer.pictures();
        // Only root comments may sync to the dynamic feed (UI hides the
        // checkbox on replies, and this guard enforces it at send time).
        let sync_to_dynamic = root == 0 && parent == 0 && self.composer.sync_to_dynamic();
        let weak = Rc::downgrade(self);
        let sent = self.actions.post(
            NewPost {
                message,
                root,
                parent,
                at,
                pictures,
                sync_to_dynamic,
                typed: text,
            },
            move |result| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                this.composer.set_busy(false);
                if let Ok(reply) = result {
                    this.composer.clear();
                    this.on_posted(reply);
                }
            },
        );
        if sent {
            self.composer.set_busy(true);
        } else {
            // A post from before the subject changed is still in flight
            // (the composer was reset meanwhile): keep the draft.
            self.host.toast("上一条评论还在发送，请稍后再试");
        }
    }

    /// A confirmed new comment: a root comment goes to the top of the main
    /// list (after the pinned ones); a reply goes into the open thread of
    /// its root (expanded to, highlighted, scrolled to) and bumps that
    /// root's count / preview in the main list.
    fn on_posted(self: &Rc<Self>, reply: Option<Reply>) {
        let Some(reply) = reply else {
            self.host.toast("发送成功");
            return;
        };
        if reply.root == 0 {
            self.insert_main(reply);
            return;
        }
        let root = i64::try_from(reply.root).unwrap_or(0);
        let shown = self.insert_thread(&reply, root);
        let mut previewed = false;
        for store in &self.stores {
            if let Some((_, obj)) = Self::main_item(store, root) {
                let active = store == self.items() && !self.thread_visible();
                obj.update_reply(|r| {
                    r.reply_count = r.reply_count.saturating_add(1);
                    if r.preview.len() < 3 {
                        r.preview.push(reply.clone());
                        previewed |= active;
                    }
                });
            }
        }
        tracing::debug!(rpid = reply.rpid, root, shown, previewed, "comment posted");
        if !shown && !previewed {
            self.host.toast("发送成功");
        }
    }

    fn insert_main(self: &Rc<Self>, reply: Reply) {
        let rpid = reply.rpid;
        let active = sort_index(self.model.borrow().sort);
        let mut pos = 0;
        for (i, store) in self.stores.iter().enumerate() {
            if i != active && !self.model.borrow().lanes[i].loaded {
                continue;
            }
            let index = if let Some((existing, _)) = Self::main_item(store, rpid) {
                existing
            } else {
                let index = (0..store.n_items())
                    .find(|&j| {
                        store
                            .item(j)
                            .and_downcast::<ReplyObject>()
                            .is_some_and(|o| !o.pinned())
                    })
                    .unwrap_or(store.n_items());
                let obj =
                    ReplyObject::new(reply.clone(), ReplyKind::Main, false, self.upper_mid.get());
                obj.set_viewer(self.viewer_mid.get());
                obj.set_write_allowed(self.host.write_allowed());
                store.insert(index, &obj);
                index
            };
            if i == active {
                pos = index;
            }
        }
        self.show_main("list");
        let generation = self.model.borrow().generation;
        self.main_pending_scroll.set(Some((generation, pos)));
        tracing::debug!(rpid, pos, "comment posted at top");
        if self.thread_visible() {
            self.host.toast("发送成功");
        }
    }

    /// Insert `reply` into the open thread when it is `root`'s; whether it
    /// is shown in the thread view.
    fn insert_thread(self: &Rc<Self>, reply: &Reply, root: i64) -> bool {
        enum Inserted {
            SameView {
                store: gio::ListStore,
                ops: StoreOps,
                pos: u32,
            },
            Deepened,
            Hidden {
                store: gio::ListStore,
                ops: StoreOps,
            },
        }
        let Ok(rpid) = u64::try_from(reply.rpid) else {
            return false;
        };
        let outcome = {
            let mut thread = self.thread.borrow_mut();
            let Some(view) = thread.as_mut().filter(|v| v.model.root_rpid == root) else {
                return false;
            };
            let model = &mut view.model;
            let edits = model.tree.insert_shown(reply.clone());
            model.root_count = model.root_count.saturating_add(1);
            if model.total > 0 {
                model.total = model.total.saturating_add(1);
            }
            if let Some(pos) = model.tree.position(rpid) {
                model.highlight = rpid;
                Inserted::SameView {
                    store: view.store.clone(),
                    ops: view.ops(edits),
                    pos,
                }
            } else if model.focus_to_show(rpid) {
                model.highlight = rpid;
                Inserted::Deepened
            } else {
                Inserted::Hidden {
                    store: view.store.clone(),
                    ops: view.ops(edits),
                }
            }
        };
        match outcome {
            Inserted::SameView { store, ops, pos } => {
                apply_store_ops(&store, ops);
                // One highlight: the new reply (skip root, Slack, More).
                for i in 1..store.n_items() {
                    if let Some(obj) = store.item(i).and_downcast::<ReplyObject>()
                        && !matches!(obj.kind(), ReplyKind::Slack { .. } | ReplyKind::More { .. })
                    {
                        obj.set_highlight(obj.rpid() == reply.rpid);
                    }
                }
                self.refresh_thread_status();
                self.pending_scroll
                    .set(Some((self.view_epoch.get(), pos + 1)));
                true
            }
            Inserted::Deepened => {
                self.rebuild_thread_view(Some(rpid));
                true
            }
            Inserted::Hidden { store, ops } => {
                apply_store_ops(&store, ops);
                self.refresh_thread_status();
                false
            }
        }
    }

    /// The main list was laid out: scroll to a just posted root comment
    /// once (one-shot idle, after this layout pass).
    fn scroll_main_pending(self: &Rc<Self>) {
        let Some((generation, pos)) = self.main_pending_scroll.take() else {
            return;
        };
        let this = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(this) = this.upgrade()
                && this.model.borrow().generation == generation
                && pos < this.items().n_items()
            {
                this.main_list
                    .scroll_to(pos, gtk4::ListScrollFlags::NONE, None);
            }
        });
    }

    /// 「删除」 on an own comment: confirm, then delete.
    fn request_delete(self: &Rc<Self>, obj: &ReplyObject) {
        if self.torn_down.get()
            || !self.host.write_allowed()
            || !obj.write_allowed()
            || !obj.is_own()
        {
            return;
        }
        let (rpid, root) = {
            let reply = obj.reply();
            (reply.rpid, reply.root)
        };
        let generation = self.host.generation();
        let window = self.widget.root().and_downcast::<gtk4::Window>();
        let weak = Rc::downgrade(self);
        confirm_delete(window.as_ref(), move || {
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.torn_down.get()
                || !this.host.write_allowed()
                || this.host.generation() != generation
            {
                tracing::debug!(rpid, "comment delete confirm: subject changed, dropped");
                return;
            }
            let done = {
                let weak = weak.clone();
                move || {
                    if let Some(this) = weak.upgrade() {
                        this.on_deleted(rpid, root);
                    }
                }
            };
            this.actions.delete(rpid, done);
        });
    }

    /// A confirmed delete of `rpid` (`root` = its root, 0 for a root
    /// comment). A root comment leaves the main list (the server drops the
    /// whole thread) and closes its open thread; a child reply turns into
    /// a「该评论已删除」placeholder in place, its children stay.
    fn on_deleted(self: &Rc<Self>, rpid: i64, root: u64) {
        if root == 0 {
            for store in &self.stores {
                if let Some((pos, _)) = Self::main_item(store, rpid) {
                    store.remove(pos);
                }
            }
            let open = self
                .thread
                .borrow()
                .as_ref()
                .is_some_and(|v| v.model.root_rpid == rpid);
            if open {
                self.close_thread();
            }
            if self.items().n_items() == 0 && self.model.borrow().active().end {
                self.show_status("暂无评论", None);
            }
            return;
        }
        let root = i64::try_from(root).unwrap_or(0);
        let deleted = {
            let mut thread = self.thread.borrow_mut();
            thread
                .as_mut()
                .filter(|v| v.model.root_rpid == root)
                .and_then(|view| {
                    let id = u64::try_from(rpid).ok()?;
                    let is_focused = view.model.focused_rpid() == Some(id);
                    let edits = view.model.tree.mark_deleted(id);
                    let model = &mut view.model;
                    model.root_count = model.root_count.saturating_sub(1);
                    model.total = model.total.saturating_sub(1);
                    let root_stub = is_focused.then(|| model.tree.get(id).cloned()).flatten();
                    Some((view.store.clone(), view.ops(edits), root_stub))
                })
        };
        if let Some((store, ops, root_stub)) = deleted {
            if let Some(stub) = root_stub {
                if let Some(root_obj) = store.item(0).and_downcast::<ReplyObject>() {
                    root_obj.replace_content(stub, Some(Placeholder::Deleted));
                }
                self.composer.set_default_reply(None);
            }
            if self.composer.target().is_some_and(|t| t.rpid == rpid) {
                self.composer.set_target(None);
            }
            apply_store_ops(&store, ops);
            self.refresh_thread_status();
        }
        for store in &self.stores {
            let Some((_, obj)) = Self::main_item(store, root) else {
                continue;
            };
            obj.update_reply(|r| {
                r.reply_count = r.reply_count.saturating_sub(1);
                r.preview.retain(|p| p.rpid != rpid);
            });
        }
    }
}

/// A recycled-row list over `selection`. Main rows open the thread from
/// preview lines; thread rows are not activatable and toggle subtrees.
/// Pictures open the panel's viewer in both.
fn build_list(
    selection: &gtk4::NoSelection,
    cache: &Rc<CoverCache>,
    panel: &Weak<CommentsPanel>,
    thread: bool,
) -> gtk4::ListView {
    let factory = gtk4::SignalListItemFactory::new();
    {
        let cache = Rc::clone(cache);
        let panel = panel.clone();
        factory.connect_setup(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let row = ReplyRow::new(&cache);
            {
                // Read once per row: a host either seeks or never does.
                let time_links = panel.upgrade().is_some_and(|p| p.host.time_links());
                let panel = panel.clone();
                row.set_on_link(
                    Some(Rc::new(move |link: &RichLink| {
                        if let Some(panel) = panel.upgrade() {
                            panel.host.open_link(link);
                        }
                    })),
                    time_links,
                );
            }
            if panel
                .upgrade()
                .is_some_and(|p| p.host.supports_link_background())
            {
                let panel = panel.clone();
                row.set_on_link_bg(Some(Rc::new(move |spec| {
                    if let Some(panel) = panel.upgrade() {
                        panel.host.open_link_background(spec);
                    }
                })));
            }
            {
                let panel = panel.clone();
                row.connect_owner_activated(move |_, mid, name| {
                    if let Some(panel) = panel.upgrade() {
                        panel.host.open_space(mid, name.to_owned());
                    }
                });
            }
            {
                let panel = panel.clone();
                row.connect_pic_activated(move |row, index| {
                    if let Some(panel) = panel.upgrade()
                        && let Some(obj) = row.bound_object()
                    {
                        panel.open_viewer(&obj, index);
                    }
                });
            }
            {
                let panel = panel.clone();
                row.connect_action(move |row, action| {
                    if let Some(panel) = panel.upgrade()
                        && let Some(obj) = row.bound_object()
                    {
                        panel.on_row_action(&obj, action);
                    }
                });
            }
            if thread {
                list_item.set_activatable(false);
                list_item.set_focusable(false);
                {
                    let panel = panel.clone();
                    row.connect_toggle(move |row, rpid| {
                        if let Some(panel) = panel.upgrade() {
                            panel.toggle_node(row, rpid);
                        }
                    });
                }
                {
                    let panel = panel.clone();
                    row.connect_focus_branch(move |_, rpid| {
                        if let Some(panel) = panel.upgrade() {
                            panel.push_focus(rpid);
                        }
                    });
                }
            } else {
                let panel = panel.clone();
                row.connect_open_thread(move |row, focus| {
                    if let Some(panel) = panel.upgrade()
                        && let Some(obj) = row.bound_object()
                    {
                        panel.open_thread(&obj, focus);
                    }
                });
            }
            list_item.set_child(Some(&row));
        });
    }
    factory.connect_bind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        let Some(row) = list_item.child().and_downcast::<ReplyRow>() else {
            return;
        };
        let Some(obj) = list_item.item().and_downcast::<ReplyObject>() else {
            return;
        };
        row.bind(&obj);
    });
    factory.connect_unbind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        if let Some(row) = list_item.child().and_downcast::<ReplyRow>() {
            row.unbind();
        }
    });
    let list = gtk4::ListView::new(Some(selection.clone()), Some(factory));
    list.add_css_class(theme::REPLY_LIST);
    list
}

impl Panel for CommentsPanel {
    fn widget(&self) -> gtk4::Widget {
        self.widget.clone()
    }

    fn on_video_changed(&self, content: &crate::vod::VodContent) {
        if self.torn_down.get() {
            return;
        }
        if content.is_pgc() {
            self.reset_emotes();
        }
        if let Some(this) = self.slf.borrow().as_ref().and_then(Weak::upgrade) {
            this.reload_target();
        }
    }

    fn teardown(&self) {
        self.torn_down.set(true);
        self.model.borrow_mut().restart();
        self.reset_emotes();
        self.close_thread();
        self.reset_composer();
        self.reset_main();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(end: bool, offset: Option<&str>, n: usize) -> ReplyPage {
        ReplyPage {
            top: Vec::new(),
            items: (0..n)
                .map(|i| Reply {
                    rpid: i as i64,
                    author: bili_api::ReplyAuthor {
                        mid: 1,
                        name: "n".into(),
                        face: String::new(),
                        level: 0,
                        is_senior_member: false,
                        vip_color: None,
                    },
                    text: String::new(),
                    spans: Vec::new(),
                    like: 0,
                    ctime: 0,
                    reply_count: 0,
                    location: None,
                    preview: Vec::new(),
                    ..Default::default()
                })
                .collect(),
            next_offset: offset.map(str::to_owned),
            is_end: end,
            total: None,
            upper_mid: 0,
            input_disabled: false,
            pictures_hidden: false,
        }
    }

    #[test]
    fn sorts_resume_independent_pages_and_reject_stale_tickets() {
        let mut m = CommentsModel::new();
        let first = m.begin_load().unwrap();
        m.loaded(first, page(false, Some("hot"), 2)).unwrap();
        let next = m.begin_load().unwrap();
        assert!(m.set_sort(ReplySort::Time, 123.));
        assert!(!m.active().loaded);
        let time = m.begin_load().unwrap();
        assert!(time.first);
        assert!(m.failed(time, true));
        assert!(m.set_sort(ReplySort::Hot, 0.));
        assert!(m.loaded(next, page(true, None, 1)).is_none());
        assert_eq!(m.active().phase, Phase::Idle);
        assert_eq!(m.active().offset.as_deref(), Some("hot"));
        assert_eq!(m.active().scroll_pos, 123.);
        assert!(!m.begin_load().unwrap().first);
        m.set_sort(ReplySort::Time, 50.);
        assert_eq!(m.active().phase, Phase::Idle);
        let time = m.begin_load().unwrap();
        assert!(time.first && m.closed(time));
        m.set_sort(ReplySort::Hot, 0.);
        m.set_sort(ReplySort::Time, 0.);
        assert!(m.active().loaded && m.active().phase == Phase::Closed);
        m.restart();
        assert!(
            m.lanes
                .iter()
                .all(|l| !l.loaded && !l.end && l.offset.is_none() && l.scroll_pos == 0.)
        );
    }

    #[test]
    fn first_page_then_end() {
        let mut m = CommentsModel::new();
        let t = m.begin_load().unwrap();
        assert!(t.first);
        let mut p = page(true, None, 2);
        p.total = Some(42);
        let loaded = m.loaded(t, p).unwrap();
        assert_eq!(loaded.total, Some(42));
        assert!(m.active().end);
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn no_target_blocks_loading_until_restart() {
        let mut m = CommentsModel::new();
        m.no_target();
        assert!(m.begin_load().is_none());
        assert!(!m.can_autofill());

        m.restart();
        assert!(m.can_autofill());
        let t = m.begin_load().unwrap();
        assert!(t.first);
    }

    #[test]
    fn no_target_discards_ticket_in_flight() {
        let mut m = CommentsModel::new();
        let t = m.begin_load().unwrap();
        m.no_target();
        assert!(m.loaded(t, page(false, Some("x"), 1)).is_none());
        assert!(!m.failed(t, true));
        assert!(!m.closed(t));
        assert!(m.begin_load().is_none(), "the late ticket must not reopen");
    }

    #[test]
    fn restart_discards_ticket() {
        let mut m = CommentsModel::new();
        let t = m.begin_load().unwrap();
        m.restart();
        assert!(m.loaded(t, page(false, Some("x"), 1)).is_none());
    }

    fn child(rpid: i64, parent: u64) -> Reply {
        Reply {
            rpid,
            root: 100,
            parent,
            ..Default::default()
        }
    }

    fn child_page(items: Vec<Reply>, pn: u32, total: u32, is_end: bool) -> ReplyChildPage {
        ReplyChildPage {
            items,
            page: pn,
            total,
            is_end,
            upper_mid: 0,
            root: None,
        }
    }

    fn thread(focus: u64) -> ThreadModel {
        let root = Reply {
            rpid: 100,
            reply_count: 3,
            ..Default::default()
        };
        ThreadModel::new(7, &root, false, 0, focus)
    }

    fn anchor(target: ReplyTarget, root: i64) -> ThreadAnchor {
        ThreadAnchor {
            target,
            root,
            focus: 101,
        }
    }

    #[test]
    fn anchor_applies_only_to_its_target() {
        let video = ReplyTarget::archive(42);
        assert!(anchor_applies(Some(video), &anchor(video, 100)));
        assert!(!anchor_applies(None, &anchor(video, 100)));
        assert!(!anchor_applies(
            Some(ReplyTarget::archive(43)),
            &anchor(video, 100)
        ));
        let dynamic = ReplyTarget { oid: 42, kind: 11 };
        assert!(!anchor_applies(Some(dynamic), &anchor(video, 100)));
        assert!(!anchor_applies(Some(video), &anchor(video, 0)));
        assert!(!anchor_applies(Some(video), &anchor(video, -1)));
    }

    #[test]
    fn anchor_page_needs_its_root() {
        let mut page = child_page(vec![child(101, 100)], 1, 1, true);
        page.upper_mid = 9;
        page.root = Some(child(100, 0));
        let (root, page) = anchor_page(Ok(page), 100).expect("root present");
        assert_eq!(root.rpid, 100);
        assert_eq!(page.upper_mid, 9);
        assert_eq!(page.items.len(), 1);
        assert!(page.root.is_none(), "root moved out of the page");

        let missing = child_page(vec![], 1, 0, true);
        assert_eq!(anchor_page(Ok(missing), 100).unwrap_err(), ANCHOR_GONE);
        let mut other = child_page(vec![], 1, 0, true);
        other.root = Some(child(200, 0));
        assert_eq!(anchor_page(Ok(other), 100).unwrap_err(), ANCHOR_GONE);
    }

    #[test]
    fn anchor_page_errors_toast() {
        let closed = Err(bili_api::Error::CommentsClosed {
            op: "reply_children",
        });
        assert_eq!(anchor_page(closed, 100).unwrap_err(), "评论区已关闭");
        let deleted = Err(bili_api::Error::Api {
            op: "reply_children",
            code: 12022,
            message: String::new(),
        });
        assert_eq!(anchor_page(deleted, 100).unwrap_err(), ANCHOR_GONE);
        let other = anchor_page(Err(bili_api::Error::NotLoggedIn), 100).unwrap_err();
        assert!(other.starts_with("评论加载失败："), "{other}");
    }

    #[test]
    fn thread_pages_until_count_reached() {
        let mut m = thread(0);
        assert_eq!(m.count(), 3, "root rcount before the first page");
        let t = m.begin_load().unwrap();
        assert_eq!(t.page, 1);
        assert!(m.begin_load().is_none(), "one page in flight");
        assert_eq!(m.status().as_deref(), Some("加载中…"));
        let page = child_page(vec![child(1, 100), child(2, 1)], 1, 25, false);
        m.loaded(t, page).unwrap();
        assert!(!m.end);
        assert_eq!(m.count(), 25);
        assert_eq!(m.status(), None);
        let t = m.begin_load().unwrap();
        assert_eq!(t.page, 2);
        let items = (3..26).map(|i| child(i, 100)).collect();
        m.loaded(t, child_page(items, 2, 25, false)).unwrap();
        assert!(m.end, "loaded >= count ends even without is_end");
        assert!(!m.login_hint);
        assert_eq!(m.status().as_deref(), Some("没有更多了"));
    }

    #[test]
    fn thread_empty_later_page_hints_login() {
        let mut m = thread(0);
        let t = m.begin_load().unwrap();
        m.loaded(t, child_page(vec![child(1, 100)], 1, 40, false))
            .unwrap();
        let t = m.begin_load().unwrap();
        // Logged out: code 0, empty list, `page` all zero.
        m.loaded(t, child_page(Vec::new(), 2, 0, true)).unwrap();
        assert!(m.end && m.login_hint);
        assert_eq!(m.count(), 40, "zero page.count keeps the old total");
        assert_eq!(m.status().as_deref(), Some("登录后可查看更多回复"));
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn thread_without_children_says_so() {
        let mut m = thread(0);
        let t = m.begin_load().unwrap();
        m.loaded(t, child_page(Vec::new(), 1, 0, true)).unwrap();
        assert!(m.end && !m.login_hint);
        assert_eq!(m.status().as_deref(), Some("暂无回复"));
    }

    #[test]
    fn thread_focus_once_and_only_if_loaded() {
        let mut m = thread(2);
        let t = m.begin_load().unwrap();
        let page = child_page(vec![child(1, 100), child(2, 1)], 1, 2, true);
        let loaded = m.loaded(t, page).unwrap();
        assert_eq!(loaded.scroll_to, Some(1));
        assert_eq!(m.highlight, 2);
        assert_eq!(m.focus, 0, "taken");

        let mut m = thread(9);
        let t = m.begin_load().unwrap();
        let page = child_page(vec![child(1, 100)], 1, 30, false);
        assert_eq!(m.loaded(t, page).unwrap().scroll_to, None);
        assert_eq!(m.highlight, 0);
        let t = m.begin_load().unwrap();
        let page = child_page(vec![child(9, 100)], 2, 30, false);
        assert_eq!(m.loaded(t, page).unwrap().scroll_to, None, "page 1 only");
        assert_eq!(m.highlight, 0);
    }

    #[test]
    fn thread_drops_other_sessions_and_retries_after_failure() {
        let mut m = thread(0);
        let t = m.begin_load().unwrap();
        let stale = ThreadTicket { session: 6, ..t };
        assert!(
            m.loaded(stale, child_page(Vec::new(), 1, 0, true))
                .is_none()
        );
        assert!(!m.failed(stale, "x"));
        assert!(m.failed(t, "网络错误"));
        assert_eq!(m.status().as_deref(), Some("评论加载失败：网络错误"));
        assert!(!m.can_autofill(), "no autofill storm after an error");
        let t = m.begin_load().unwrap();
        assert_eq!(t.page, 1, "a failed page is retried");
        assert!(m.closed(t));
        assert!(m.end);
        assert_eq!(m.status().as_deref(), Some("评论区已关闭"));
    }

    /// Offline host: `target()` answers once (when `allow` is set), so
    /// `open_thread` opens the panel but no page request leaves.
    struct OfflineHost {
        client: Client,
        cache: Rc<CoverCache>,
        allow: Cell<bool>,
        toasts: RefCell<Vec<String>>,
    }

    impl CommentsHost for OfflineHost {
        fn client(&self) -> &Client {
            &self.client
        }
        fn cache(&self) -> &Rc<CoverCache> {
            &self.cache
        }
        fn generation(&self) -> u32 {
            0
        }
        fn target(&self) -> Option<ReplyTarget> {
            self.allow.replace(false).then(|| ReplyTarget::archive(1))
        }
        fn toast(&self, message: &str) {
            self.toasts.borrow_mut().push(message.to_owned());
        }
        fn open_space(&self, _mid: i64, _name: String) {}
    }

    fn pump() {
        let ctx = glib::MainContext::default();
        for _ in 0..120 {
            while ctx.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Bound thread rows (`ReplyRow` under each list item widget).
    fn thread_rows(panel: &CommentsPanel) -> Vec<ReplyRow> {
        let mut out = Vec::new();
        let mut item = panel.thread_list.first_child();
        while let Some(w) = item {
            if let Some(row) = w.first_child().and_downcast::<ReplyRow>()
                && w.is_child_visible()
                && row.is_mapped()
                && row.height() > 0
                && row
                    .bound_object()
                    .is_some_and(|o| !matches!(o.kind(), ReplyKind::Slack { .. }))
            {
                out.push(row);
            }
            item = w.next_sibling();
        }
        out
    }

    fn row_rpid(row: &ReplyRow) -> i64 {
        row.bound_object().map_or(0, |o| o.reply().rpid)
    }

    fn find_row(panel: &CommentsPanel, rpid: i64) -> Option<ReplyRow> {
        thread_rows(panel).into_iter().find(|r| row_rpid(r) == rpid)
    }

    /// y of the row's top in viewport coordinates.
    fn row_y(panel: &CommentsPanel, row: &ReplyRow) -> f32 {
        row.compute_point(&panel.thread_scroll, &gtk4::graphene::Point::zero())
            .expect("row under scroll")
            .y()
    }

    fn dump(panel: &CommentsPanel, what: &str) {
        let v = &panel.thread_vadj;
        let rows: Vec<String> = thread_rows(panel)
            .iter()
            .map(|r| format!("{}@{:.0}+{}", row_rpid(r), row_y(panel, r), r.height()))
            .collect();
        eprintln!(
            "[{what}] value {:.0} upper {:.0} page {:.0}: {}",
            v.value(),
            v.upper(),
            v.page_size(),
            rows.join(" ")
        );
    }

    fn feed_page(panel: &Rc<CommentsPanel>, items: Vec<Reply>, pn: u32) {
        let ticket = panel
            .thread
            .borrow_mut()
            .as_mut()
            .and_then(|v| v.model.begin_load())
            .expect("ticket");
        assert_eq!(ticket.page, pn);
        panel.on_thread_loaded(ticket, child_page(items, pn, 10_000, false));
    }

    /// Behavioural check (diagnostic, not acceptance): toggling a node in
    /// the middle of a scrolled thread keeps its toggle at the same
    /// viewport y, and a later page attaching under visible rows does not
    /// move what is being read.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn thread_toggle_and_page_keep_viewport() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let host = Rc::new(OfflineHost {
            client,
            cache,
            allow: Cell::new(false),
            toasts: RefCell::new(Vec::new()),
        });
        let panel = CommentsPanel::new(host.clone());
        let window = gtk4::Window::new();
        window.set_default_size(360, 600);
        window.set_child(Some(&panel.widget()));
        window.present();
        pump();

        let body = |rpid: i64| {
            // 1–4 sentences: uneven row heights.
            let text =
                "写长一点让它换行，看看折叠前后视口是否稳定。".repeat((rpid as usize * 7 % 4) + 1);
            let text = format!("第 {rpid} 条回复，{text}");
            vec![bili_api::ReplySpan::Text(text)]
        };
        let mk = |rpid: i64, parent: u64| {
            let mut r = child(rpid, parent);
            r.spans = body(rpid);
            r.author.name = format!("u{rpid}");
            r
        };
        let root = Reply {
            rpid: 100,
            reply_count: 10_000,
            spans: body(100),
            ..Default::default()
        };
        host.allow.set(true);
        panel.open_thread(&ReplyObject::new(root, ReplyKind::Main, false, 0), 0);
        // 20 level-1 replies, each with a child and a grandchild.
        let mut page1 = Vec::new();
        for k in 0..20i64 {
            let a = 1000 + k * 10;
            page1.push(mk(a, 100));
            page1.push(mk(a + 1, a as u64));
            page1.push(mk(a + 2, (a + 1) as u64));
        }
        feed_page(&panel, page1, 1);
        pump();
        let vadj = panel.thread_vadj.clone();
        let page = vadj.page_size();
        assert!(vadj.upper() > page * 3.0, "list taller than the viewport");
        vadj.set_value((vadj.upper() - page) / 2.0);
        pump();

        // Every toggle in view, at several scroll fractions (GTK anchors at
        // the row under that fraction of the viewport).
        let mut checked = 0;
        for fraction in [0.3, 0.5, 0.8] {
            vadj.set_value((vadj.upper() - vadj.page_size()) * fraction);
            pump();
            let candidates: Vec<i64> = thread_rows(&panel)
                .iter()
                .filter(|r| {
                    r.toggle_y(&panel.thread_scroll)
                        .is_some_and(|y| y > 0.0 && f64::from(y) + 20.0 < page)
                })
                .map(row_rpid)
                .collect();
            assert!(!candidates.is_empty(), "a toggle in view");
            for rpid in candidates {
                for step in ["collapse", "expand"] {
                    let row = find_row(&panel, rpid).expect("row bound");
                    let before = row.toggle_y(&panel.thread_scroll).expect("toggle");
                    row.click_toggle();
                    pump();
                    let after =
                        find_row(&panel, rpid).and_then(|row| row.toggle_y(&panel.thread_scroll));
                    eprintln!("{fraction} {step} {rpid}: toggle y {before} -> {after:?}");
                    let after = after.unwrap_or(f32::NAN);
                    assert!((after - before).abs() <= 1.0, "{step} {rpid} moved");
                    checked += 1;
                }
            }
        }
        assert!(checked >= 4);

        // Page 2: a new last child under every level-1 node, so every
        // level-1 row's count changes and a new row lands right before each
        // next level-1 row, plus appended level-1 replies. GTK anchors the
        // row at the viewport's top edge (by its scroll-time align); put a
        // level-1 node there, which gets both changes. Before the in-place
        // updates its replacement merged with the insert before it and the
        // anchor moved onto the new row.
        let level1 = thread_rows(&panel)
            .into_iter()
            .find(|r| row_rpid(r) >= 1000 && row_rpid(r) % 10 == 0 && row_y(&panel, r) > 0.0)
            .expect("a level-1 row in view");
        vadj.set_value(vadj.value() + f64::from(row_y(&panel, &level1)) + 10.0);
        pump();
        let probe = (row_rpid(&level1), row_y(&panel, &level1));
        assert!(
            probe.1 < 0.0 && probe.1 + level1.height() as f32 > 0.0,
            "covers the top edge"
        );
        let mut page2: Vec<Reply> = (0..20i64)
            .map(|k| 1000 + k * 10)
            .map(|a| mk(a + 5, a as u64))
            .collect();
        page2.extend((0..10i64).map(|k| mk(5000 + k, 100)));
        dump(&panel, "before page 2");
        feed_page(&panel, page2, 2);
        pump();
        dump(&panel, "page 2");
        let row = find_row(&panel, probe.0).expect("probe bound");
        let after = row_y(&panel, &row);
        eprintln!("page 2: row {} y {} -> {after}", probe.0, probe.1);
        assert!((after - probe.1).abs() <= 1.0, "page load moved the view");
        window.close();
        pump();
    }

    /// One painted frame of the frame test: the toggled row's toggle y and
    /// the y of the row above it (viewport coordinates), and the slack.
    #[derive(Debug, Clone, Copy)]
    struct Frame {
        toggle: Option<f32>,
        above: Option<f32>,
        slack: i32,
    }

    /// Records [`Frame`]s at every `after-paint` of the window's clock for
    /// the rows `probe` names (toggled rpid, row-above rpid).
    struct FrameLog {
        frames: Rc<RefCell<Vec<Frame>>>,
        probe: Rc<Cell<(i64, i64)>>,
        handler: Option<glib::SignalHandlerId>,
        clock: gtk4::gdk::FrameClock,
    }

    impl FrameLog {
        fn new(panel: &Rc<CommentsPanel>, window: &gtk4::Window) -> Self {
            let clock = window.frame_clock().expect("realized window");
            let frames = Rc::new(RefCell::new(Vec::new()));
            let probe = Rc::new(Cell::new((0i64, 0i64)));
            let handler = {
                let frames = Rc::clone(&frames);
                let probe = Rc::clone(&probe);
                let panel = Rc::downgrade(panel);
                clock.connect_after_paint(move |_| {
                    let Some(panel) = panel.upgrade() else {
                        return;
                    };
                    let (toggled, above) = probe.get();
                    if toggled == 0 {
                        return;
                    }
                    let toggle =
                        find_row(&panel, toggled).and_then(|r| r.toggle_y(&panel.thread_scroll));
                    let above = find_row(&panel, above).map(|r| row_y(&panel, &r));
                    frames.borrow_mut().push(Frame {
                        toggle,
                        above,
                        slack: panel.slack_target(),
                    });
                })
            };
            Self {
                frames,
                probe,
                handler: Some(handler),
                clock,
            }
        }

        fn start(&self, toggled: i64, above: i64) {
            self.frames.borrow_mut().clear();
            self.probe.set((toggled, above));
        }

        fn take(&self) -> Vec<Frame> {
            self.probe.set((0, 0));
            std::mem::take(&mut *self.frames.borrow_mut())
        }
    }

    impl Drop for FrameLog {
        fn drop(&mut self) {
            if let Some(h) = self.handler.take() {
                self.clock.disconnect(h);
            }
        }
    }

    /// Rows whose toggle is fully in view, with the bound row right above
    /// each; `cut`: only rows whose top is above the viewport (a focus
    /// grab would scroll those), otherwise only fully visible rows.
    fn toggles_in_view(panel: &CommentsPanel, cut: bool) -> Vec<(i64, i64)> {
        let page = panel.thread_vadj.page_size() as f32;
        let rows = thread_rows(panel);
        rows.iter()
            .enumerate()
            .filter(|(_, row)| {
                let top = row_y(panel, row);
                row.toggle_y(&panel.thread_scroll)
                    .is_some_and(|y| y >= 0.0 && y + reply_toggle::SIZE as f32 <= page)
                    && if cut {
                        top < 0.0
                    } else {
                        top >= 0.0 && top + row.height() as f32 <= page
                    }
            })
            .map(|(i, row)| {
                (
                    row_rpid(row),
                    i.checked_sub(1).map_or(0, |j| row_rpid(&rows[j])),
                )
            })
            .collect()
    }

    /// Click `rpid`'s toggle and check every painted frame until the view
    /// settles has its toggle and the row above it where they were.
    fn toggle_and_check_frames(
        panel: &Rc<CommentsPanel>,
        log: &FrameLog,
        rpid: i64,
        above: i64,
        what: &str,
    ) {
        let row = find_row(panel, rpid).expect("row bound");
        let toggle0 = row.toggle_y(&panel.thread_scroll).expect("toggle");
        let above0 = find_row(panel, above).map(|r| row_y(panel, &r));
        crate::widgets::reply_row::take_avatar_loads();
        log.start(rpid, above);
        row.click_toggle();
        pump();
        let frames = log.take();
        let reloaded = crate::widgets::reply_row::take_avatar_loads();
        eprintln!(
            "{what} {rpid}: toggle {toggle0} above {above0:?}; {} frames {:?}",
            frames.len(),
            frames
        );
        assert!(!frames.is_empty(), "{what} {rpid}: no frame painted");
        for (i, f) in frames.iter().enumerate() {
            let t = f.toggle.unwrap_or(f32::NAN);
            assert!(
                (t - toggle0).abs() <= 1.0,
                "{what} {rpid}: frame {i} toggle at {t}, was {toggle0}"
            );
            if let (Some(a0), Some(a)) = (above0, f.above) {
                assert!(
                    (a - a0).abs() <= 1.0,
                    "{what} {rpid}: frame {i} row above at {a}, was {a0}"
                );
            }
        }
        assert!(
            !reloaded.contains(&rpid) && !reloaded.contains(&above),
            "{what} {rpid}: rows that stayed bound reloaded their avatar: {reloaded:?}"
        );
    }

    /// Regression for the 4th acceptance (diagnostic, not acceptance):
    /// every painted frame of a collapse / expand keeps the toggle and the
    /// row above it in place (no frame at the uncorrected position), rows
    /// that stay bound do not reload their avatar, and at the very bottom
    /// the slack keeps the toggle put, then shrinks monotonically to 0 as
    /// the view scrolls up without moving the content.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn thread_toggle_frames_stay_put() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let host = Rc::new(OfflineHost {
            client,
            cache,
            allow: Cell::new(false),
            toasts: RefCell::new(Vec::new()),
        });
        let panel = CommentsPanel::new(host.clone());
        let window = gtk4::Window::new();
        // Tall enough that BIG and its toggle stay in view at the very
        // bottom with its 6 children below (30 px node avatars).
        window.set_default_size(360, 700);
        window.set_child(Some(&panel.widget()));
        window.present();
        pump();
        let log = FrameLog::new(&panel, &window);

        let mk = |rpid: i64, parent: u64| {
            let mut r = child(rpid, parent);
            let text =
                "写长一点让它换行，看看每一帧是否都在原位。".repeat((rpid as usize * 7 % 4) + 1);
            r.spans = vec![bili_api::ReplySpan::Text(format!("第 {rpid} 条，{text}"))];
            r.author.name = format!("u{rpid}");
            r
        };
        let root = Reply {
            rpid: 100,
            reply_count: 10_000,
            spans: vec![bili_api::ReplySpan::Text("楼主".to_owned())],
            ..Default::default()
        };
        host.allow.set(true);
        panel.open_thread(&ReplyObject::new(root, ReplyKind::Main, false, 0), 0);
        // 20 level-1 replies with a child and a grandchild each, then a
        // last level-1 reply with a large subtree (bottom case).
        let mut page1 = Vec::new();
        for k in 0..20i64 {
            let a = 1000 + k * 10;
            page1.push(mk(a, 100));
            page1.push(mk(a + 1, a as u64));
            page1.push(mk(a + 2, (a + 1) as u64));
        }
        const BIG: i64 = 9000;
        page1.push(mk(BIG, 100));
        for i in 1..=6 {
            let mut r = child(BIG + i, BIG as u64);
            r.spans = vec![bili_api::ReplySpan::Text(format!("短回复 {i}"))];
            r.author.name = format!("s{i}");
            page1.push(r);
        }
        feed_page(&panel, page1, 1);
        pump();
        let vadj = panel.thread_vadj.clone();
        assert!(vadj.upper() > vadj.page_size() * 3.0);

        let mut checked = 0;
        for fraction in [0.2, 0.5, 0.8] {
            vadj.set_value((vadj.upper() - vadj.page_size()) * fraction);
            pump();
            let targets = toggles_in_view(&panel, false);
            assert!(!targets.is_empty(), "a toggle in view at {fraction}");
            for (rpid, above) in targets.into_iter().take(3) {
                toggle_and_check_frames(&panel, &log, rpid, above, "collapse");
                toggle_and_check_frames(&panel, &log, rpid, above, "expand");
                checked += 1;
            }
        }
        assert!(checked >= 3);
        // Rows cut at the top: scroll so a toggled row's top sits above the
        // viewport while its toggle is in view.
        let mut cut = 0;
        for offset in [40.0, 80.0, 120.0] {
            let Some(row) = thread_rows(&panel)
                .into_iter()
                .find(|r| r.toggle_y(&panel.thread_scroll).is_some() && row_y(&panel, r) > 0.0)
            else {
                continue;
            };
            let toggle_off = row.toggle_y(&panel.thread_scroll).unwrap() - row_y(&panel, &row);
            if f64::from(toggle_off) <= offset + 4.0 {
                continue;
            }
            vadj.set_value(vadj.value() + f64::from(row_y(&panel, &row)) + offset);
            pump();
            for (rpid, above) in toggles_in_view(&panel, true).into_iter().take(1) {
                toggle_and_check_frames(&panel, &log, rpid, above, "cut collapse");
                toggle_and_check_frames(&panel, &log, rpid, above, "cut expand");
                cut += 1;
            }
        }
        assert!(cut >= 1, "a row cut at the top was toggled");

        // Bottom: collapse BIG's 6 children with the view at the end.
        vadj.set_value(vadj.upper() - vadj.page_size());
        pump();
        vadj.set_value(vadj.upper() - vadj.page_size());
        pump();
        let row = find_row(&panel, BIG).expect("BIG in view at the bottom");
        let toggle0 = row.toggle_y(&panel.thread_scroll).expect("toggle");
        assert!(toggle0 >= 0.0, "BIG's toggle above the viewport: {toggle0}");
        let above = thread_rows(&panel)
            .windows(2)
            .find(|w| row_rpid(&w[1]) == BIG)
            .map_or(0, |w| row_rpid(&w[0]));
        dump(&panel, "bottom before collapse");
        log.start(BIG, above);
        row.click_toggle();
        pump();
        let frames = log.take();
        dump(&panel, "bottom after collapse");
        eprintln!("bottom collapse: toggle {toggle0}; frames {frames:?}");
        assert!(!frames.is_empty());
        for (i, f) in frames.iter().enumerate() {
            let t = f.toggle.unwrap_or(f32::NAN);
            assert!(
                (t - toggle0).abs() <= 1.0,
                "bottom collapse frame {i}: toggle at {t}, was {toggle0}"
            );
            assert!(
                f.slack > 0,
                "bottom collapse frame {i} painted without slack"
            );
        }
        let slack0 = panel.slack_target();
        assert!(slack0 > 0, "collapse at the bottom needs slack");

        // Scroll up in steps: the slack shrinks monotonically to 0 and the
        // content moves exactly with the scroll.
        let mut slack = slack0;
        let mut y = row_y(&panel, &find_row(&panel, BIG).expect("BIG"));
        let mut steps = 0;
        while panel.slack_target() > 0 || steps < 3 {
            assert!(steps < 200, "slack never reached 0");
            let before = vadj.value();
            vadj.set_value(before - 23.0);
            pump();
            let moved = (before - vadj.value()) as f32;
            let now_slack = panel.slack_target();
            assert!(now_slack <= slack, "slack grew {slack} -> {now_slack}");
            if let Some(row) = find_row(&panel, BIG) {
                let now = row_y(&panel, &row);
                assert!(
                    (now - (y + moved)).abs() <= 1.0,
                    "content jumped: {y} + {moved} -> {now} (slack {now_slack})"
                );
                y = now;
            }
            slack = now_slack;
            steps += 1;
        }
        eprintln!("slack {slack0} -> 0 in {steps} steps");
        pump();
        assert!(
            panel
                .thread
                .borrow()
                .as_ref()
                .is_some_and(|v| v.slack.is_none())
        );

        // Expand BIG again (scroll it back into view first).
        vadj.set_value(vadj.upper() - vadj.page_size());
        pump();
        let row = find_row(&panel, BIG).expect("BIG in view");
        let above = thread_rows(&panel)
            .windows(2)
            .find(|w| row_rpid(&w[1]) == BIG)
            .map_or(0, |w| row_rpid(&w[0]));
        let _ = row;
        toggle_and_check_frames(&panel, &log, BIG, above, "bottom expand");

        // Collapse at the end again, then expand straight away: the new rows
        // take the slack first, nothing moves, and the slack is gone.
        vadj.set_value(vadj.upper() - vadj.page_size());
        pump();
        toggle_and_check_frames(&panel, &log, BIG, above, "bottom collapse 2");
        assert!(panel.slack_target() > 0);
        toggle_and_check_frames(&panel, &log, BIG, above, "expand over slack");
        pump();
        assert_eq!(panel.slack_target(), 0, "expanding fills the slack");
        drop(log);
        window.close();
        pump();
    }

    #[test]
    fn slack_arithmetic() {
        // Target reachable: no slack.
        assert_eq!(slack_for(400.0, 600.0, 1200.0), 0);
        // Target 100 px past the end: 100 px of slack (rounded up).
        assert_eq!(slack_for(700.0, 600.0, 1200.0), 100);
        assert_eq!(slack_for(700.4, 600.0, 1200.0), 101);
        // Scrolling never grows it and shrinks it with the gap.
        assert_eq!(slack_after_scroll(100, 680.0, 600.0, 1200.0), 80);
        assert_eq!(slack_after_scroll(100, 500.0, 600.0, 1200.0), 0);
        assert_eq!(slack_after_scroll(50, 700.0, 600.0, 1200.0), 50);
    }

    #[test]
    fn reanchor_plan_cases() {
        // Moved 30 px down mid-list: scroll by 30, no slack.
        let p = reanchor_plan(
            Geometry::new(500.0, 3000.0, 600.0, 0),
            0,
            100.0,
            130.0,
            true,
        );
        assert_eq!(
            p,
            Plan::Adjust {
                slack: 0,
                value: Some(530.0)
            }
        );
        // At the end (max 2400): 30 px past it needs 30 px of slack.
        let p = reanchor_plan(
            Geometry::new(2400.0, 3000.0, 600.0, 0),
            0,
            100.0,
            130.0,
            true,
        );
        assert_eq!(
            p,
            Plan::Adjust {
                slack: 30,
                value: Some(2430.0)
            }
        );
        // Slack laid, toggle in place: done.
        let p = reanchor_plan(
            Geometry::new(2430.0, 3030.0, 600.0, 30),
            30,
            100.0,
            100.0,
            true,
        );
        assert_eq!(p, Plan::Done);
        // Content grew under the slack (expand / page): the slack shrinks.
        let p = reanchor_plan(
            Geometry::new(2430.0, 3230.0, 600.0, 30),
            30,
            100.0,
            100.0,
            false,
        );
        assert_eq!(
            p,
            Plan::Adjust {
                slack: 0,
                value: None
            }
        );
        // A page load never grows it.
        let p = reanchor_plan(
            Geometry::new(2400.0, 3000.0, 600.0, 0),
            0,
            100.0,
            130.0,
            false,
        );
        assert_eq!(
            p,
            Plan::Adjust {
                slack: 0,
                value: Some(2430.0)
            }
        );
    }

    #[test]
    fn offset_splices_keep_the_root_in_front() {
        let mut tree = ReplyTree::new(100);
        let mut store: Vec<u64> = vec![100];
        let apply = |edits: Edits, store: &mut Vec<u64>| {
            for s in edits.splices.into_iter().map(|s| offset_splice(s, 1)) {
                let (pos, remove) = (s.pos as usize, s.remove as usize);
                store.splice(pos..pos + remove, s.add.iter().map(|r| r.rpid));
            }
            for (pos, row) in edits.updates {
                assert_eq!(store[pos as usize + 1], row.rpid, "updated in place");
            }
            assert_eq!(store[0], 100, "the root item is never spliced");
        };
        apply(
            tree.insert_page(vec![child(1, 100), child(2, 100)]),
            &mut store,
        );
        apply(tree.insert_page(vec![child(3, 1), child(4, 3)]), &mut store);
        apply(tree.toggle(1), &mut store);
        assert_eq!(store, vec![100, 1, 2]);
        apply(tree.toggle(1), &mut store);
        let mut expected = vec![100];
        expected.extend(tree.rows().iter().map(|r| r.rpid));
        assert_eq!(store, expected);
        assert_eq!(store, vec![100, 1, 3, 4, 2]);
    }

    #[test]
    fn focus_stack_navigation_default_reply_delete_and_paging() {
        let mut root = Reply {
            rpid: 100,
            reply_count: 30,
            ..Default::default()
        };
        root.author.name = "楼主".into();
        let mut m = ThreadModel::new(7, &root, true, 0, 0);

        let named = |id: i64, parent: u64, name: &str| {
            let mut r = child(id, parent);
            r.author.name = name.into();
            r.author.mid = id * 10;
            r
        };
        let t1 = m.begin_load().unwrap();
        let page1 = child_page(
            vec![
                named(1, 100, "A"),
                named(2, 1, "B"),
                named(3, 2, "C"),
                named(4, 3, "D"),
                named(5, 4, "E"),
                named(6, 5, "F"),
                named(7, 6, "G"),
            ],
            1,
            30,
            false,
        );
        let l1 = m.loaded(t1, page1).unwrap();
        assert!(!l1.focused);
        assert!(!m.is_focused());
        assert_eq!(m.focused_count(), 30);
        assert_eq!(m.default_reply_target(), None);

        // Push 1st level focus (node 3, depth 3).
        assert!(m.push_focus(3));
        assert!(m.is_focused());
        assert_eq!(m.focused_rpid(), Some(3));
        assert_eq!(m.focused_count(), 4);
        assert!(!m.can_autofill(), "paused while focused");
        assert_eq!(
            m.status().as_deref(),
            Some("仅显示已加载回复，返回全部回复可继续加载")
        );

        let (active, ph, pinned) = m.active_root();
        assert_eq!((active.rpid, ph, pinned), (3, None, false));
        let target = m.default_reply_target().expect("real focused root");
        assert_eq!(
            (target.rpid, target.root, target.name.as_str()),
            (3, 100, "C")
        );
        assert_eq!(
            draft_for(Some(&target), Some(m.root_rpid), "赞同"),
            ("回复 @C :赞同".to_owned(), 100, 3)
        );

        // Push 2nd level focus (node 6, depth 6).
        assert!(m.push_focus(6));
        assert_eq!(m.focused_rpid(), Some(6));
        assert_eq!(m.focused_count(), 1);
        assert_eq!(m.active_root().0.rpid, 6);

        // In-flight page arrives while focused: merges into tree and bumps focused_count.
        let t2 = m.begin_load().unwrap();
        let l2 = m
            .loaded(t2, child_page(vec![named(8, 7, "H")], 2, 30, true))
            .unwrap();
        assert!(!l2.edits.is_empty());
        assert_eq!(m.focused_count(), 2);
        assert_eq!(m.status().as_deref(), Some("没有更多了"));

        // Vote state recorded on focused root survives `active_root()` / `tree.get()`.
        m.record_vote(6, ReplyAction::Liked, 42);
        assert_eq!(m.active_root().0.like, 42);
        m.apply_vote(100, Vote::Like);
        assert_eq!(m.root_reply.action, ReplyAction::Liked);
        assert_eq!(m.root_reply.like, 1);

        // Deleting focused root turns it into Deleted placeholder & falls back to original root.
        m.tree.mark_deleted(6);
        assert_eq!(m.active_root().1, Some(Placeholder::Deleted));
        assert_eq!(m.default_reply_target(), None);
        assert_eq!(
            draft_for(None, Some(m.root_rpid), "回到主楼"),
            ("回到主楼".to_owned(), 100, 100)
        );
        // A fallback reply landing at top level must NOT pull focus out of placeholder branch 6.
        m.tree.insert_shown(named(99, 100, "路人"));
        assert!(!m.focus_to_show(99));
        assert_eq!(m.focused_rpid(), Some(6));

        // Step-by-step pop returns 6 then 3.
        assert_eq!(m.pop_focus(), Some(6));
        assert_eq!(m.focused_rpid(), Some(3));
        assert_eq!(m.pop_focus(), Some(3));
        assert!(!m.is_focused());
        assert!(m.active_root().2);

        // Push twice then reset_focus jumps straight back to top level.
        assert!(m.push_focus(3));
        assert!(m.push_focus(6));
        assert_eq!(m.reset_focus(), Some(3));
        assert!(!m.is_focused());
    }

    #[test]
    fn thread_deep_focus_and_reply_auto_deepen() {
        // Page 1 loads focus target at depth 7: auto-focuses via focus_to_show.
        let mut m = thread(7);
        let t = m.begin_load().unwrap();
        let page = child_page(
            vec![
                child(1, 100),
                child(2, 1),
                child(3, 2),
                child(4, 3),
                child(5, 4),
                child(6, 5),
                child(7, 6),
            ],
            1,
            7,
            true,
        );
        let loaded = m.loaded(t, page).unwrap();
        assert!(loaded.focused);
        assert_eq!(m.focus_stack, vec![3, 6]);
        assert_eq!(m.focused_rpid(), Some(6));
        assert_eq!(loaded.scroll_to, Some(0));
        assert_eq!(m.highlight, 7);

        // Manual reply to relative depth 3 (node 9 under 7 -> 8 -> 9) produces depth 4 -> auto-deepens.
        m.tree.insert_shown(child(8, 7));
        m.tree.insert_shown(child(9, 8));
        assert_eq!(m.tree.position(9), Some(2));
        m.tree.insert_shown(child(10, 9));
        assert_eq!(m.tree.position(10), None);
        assert!(m.focus_to_show(10));
        assert_eq!(m.focus_stack, vec![3, 6, 9]);
        assert_eq!(m.tree.position(10), Some(0));
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn thread_subtree_focus_post_delete_and_idle_zero_frames() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        gtk4::Settings::default()
            .expect("settings")
            .set_gtk_cursor_blink(false);

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let host = Rc::new(OfflineHost {
            client,
            cache,
            allow: Cell::new(false),
            toasts: RefCell::new(Vec::new()),
        });
        let panel = CommentsPanel::new(host.clone());
        let window = gtk4::Window::new();
        window.set_default_size(360, 600);
        window.set_child(Some(&panel.widget()));
        window.present();
        pump();

        let named = |rpid: i64, parent: u64, name: &str| {
            let mut r = child(rpid, parent);
            r.author.name = name.to_owned();
            r.author.mid = rpid * 10;
            r.spans = vec![bili_api::ReplySpan::Text(format!("评论 {rpid}"))];
            r
        };
        let root = Reply {
            rpid: 100,
            reply_count: 20,
            spans: vec![bili_api::ReplySpan::Text("楼主".to_owned())],
            ..Default::default()
        };
        panel.composer.set_availability(Availability::Ready);
        panel.composer.widget().set_visible(true);
        host.allow.set(true);
        panel.open_thread(&ReplyObject::new(root, ReplyKind::Main, false, 0), 0);
        feed_page(
            &panel,
            vec![
                named(1, 100, "甲"),
                named(2, 1, "乙"),
                named(3, 2, "丙"),
                named(4, 3, "丁"),
            ],
            1,
        );
        pump();

        // Depth-3 node 3 has no toggle and sits above `More(3)`.
        let rows = thread_rows(&panel);
        let node3 = rows
            .iter()
            .find(|r| {
                r.bound_object()
                    .is_some_and(|o| matches!(o.kind(), ReplyKind::Node { .. }) && o.rpid() == 3)
            })
            .expect("node 3 rendered");
        assert!(node3.toggle_y(&panel.thread_scroll).is_none());
        panel
            .thread_list
            .scroll_to(4, gtk4::ListScrollFlags::NONE, None);
        pump();
        let rows = thread_rows(&panel);
        let more = rows
            .iter()
            .find(|r| {
                r.bound_object().is_some_and(|o| {
                    matches!(o.kind(), ReplyKind::More { child_count: 1, .. }) && o.rpid() == 3
                })
            })
            .expect("more row rendered");
        assert_eq!(more.more_label().as_deref(), Some("继续深入（1 条回复）→"));
        assert_eq!(panel.composer.placeholder_label(), "发一条友善的评论");

        // Click `继续深入` -> focused on node 3.
        more.click_more();
        pump();
        assert_eq!(panel.thread_title.label(), "分支详情");
        assert!(panel.thread_reset.is_visible());
        assert_eq!(panel.thread_count.label(), "该分支共 1 条");
        assert_eq!(panel.composer.placeholder_label(), "回复 @丙…");
        {
            let thread = panel.thread.borrow();
            let view = thread.as_ref().expect("open thread");
            let item0 = view.store.item(0).and_downcast::<ReplyObject>().unwrap();
            assert_eq!(item0.rpid(), 3);
            assert_eq!(item0.kind(), ReplyKind::Root { has_kids: true });
            let item1 = view.store.item(1).and_downcast::<ReplyObject>().unwrap();
            assert_eq!(item1.rpid(), 4);
            assert!(matches!(item1.kind(), ReplyKind::Node { depth: 1, .. }));
        }

        // Simulated post replying to focused root 3 -> appears at level 1 & highlighted.
        panel.on_posted(Some(named(10, 3, "我")));
        pump();
        assert!(host.toasts.borrow().is_empty());
        assert_eq!(panel.thread_count.label(), "该分支共 2 条");
        {
            let thread = panel.thread.borrow();
            let store = &thread.as_ref().unwrap().store;
            let posted = (0..store.n_items())
                .filter_map(|i| store.item(i).and_downcast::<ReplyObject>())
                .find(|o| o.rpid() == 10 && matches!(o.kind(), ReplyKind::Node { depth: 1, .. }))
                .expect("posted reply at level 1");
            assert!(posted.highlight());
        }

        // Page 2 adds relative depths 2 & 3 under 3 (5 -> 6); replying to relative depth 3 auto-deepens.
        feed_page(&panel, vec![named(5, 4, "戊"), named(6, 5, "己")], 2);
        pump();
        assert_eq!(panel.thread_count.label(), "该分支共 4 条");
        panel.on_posted(Some(named(11, 6, "我")));
        pump();
        assert_eq!(panel.composer.placeholder_label(), "回复 @己…");
        assert_eq!(panel.thread_count.label(), "该分支共 1 条");
        assert!(host.toasts.borrow().is_empty());
        {
            let thread = panel.thread.borrow();
            let view = thread.as_ref().unwrap();
            assert_eq!(view.model.focused_rpid(), Some(6));
            let item0 = view.store.item(0).and_downcast::<ReplyObject>().unwrap();
            let item1 = view.store.item(1).and_downcast::<ReplyObject>().unwrap();
            assert_eq!(item0.rpid(), 6);
            assert_eq!(item1.rpid(), 11);
            assert!(item1.highlight());
        }

        // Delete active focused root 6 -> 40 px placeholder, fallback default, fallback post stays.
        panel.on_deleted(6, 100);
        pump();
        assert_eq!(panel.composer.placeholder_label(), "发一条友善的评论");
        {
            let thread = panel.thread.borrow();
            let view = thread.as_ref().unwrap();
            let item0 = view.store.item(0).and_downcast::<ReplyObject>().unwrap();
            let item1 = view.store.item(1).and_downcast::<ReplyObject>().unwrap();
            assert_eq!(item0.placeholder(), Some(Placeholder::Deleted));
            assert_eq!(item1.rpid(), 11);
            assert!(view.model.default_reply_target().is_none());
        }
        let root_row = thread_rows(&panel)
            .into_iter()
            .find(|r| {
                r.bound_object()
                    .is_some_and(|o| matches!(o.kind(), ReplyKind::Root { .. }))
            })
            .expect("root row rendered");
        assert_eq!(root_row.placeholder_height(), Some(40.0));

        panel.on_posted(Some(named(12, 100, "我")));
        pump();
        assert_eq!(
            panel.thread.borrow().as_ref().unwrap().model.focused_rpid(),
            Some(6)
        );
        assert_eq!(
            host.toasts.borrow().last().map(String::as_str),
            Some("发送成功")
        );

        // Esc pops focus step-by-step back to the top-level root without closing the thread.
        assert_eq!(
            panel.on_key(gdk::Key::Escape, gdk::ModifierType::empty()),
            glib::Propagation::Stop
        );
        pump();
        assert_eq!(
            panel.thread.borrow().as_ref().unwrap().model.focused_rpid(),
            Some(3)
        );
        assert_eq!(panel.thread_title.label(), "分支详情");
        assert_eq!(panel.composer.placeholder_label(), "回复 @丙…");

        assert_eq!(
            panel.on_key(gdk::Key::Escape, gdk::ModifierType::empty()),
            glib::Propagation::Stop
        );
        pump();
        assert!(!panel.thread.borrow().as_ref().unwrap().model.is_focused());
        assert_eq!(panel.thread_title.label(), "评论详情");
        assert!(!panel.thread_reset.is_visible());
        assert_eq!(panel.composer.placeholder_label(), "发一条友善的评论");
        assert!(panel.thread_visible());

        // Real-time idle check: 0 painted frames once settled.
        let ctx = glib::MainContext::default();
        let run = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                glib::timeout_add_local_once(std::time::Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        let frames = Rc::new(Cell::new(0u32));
        {
            let frames = Rc::clone(&frames);
            window
                .frame_clock()
                .expect("clock")
                .connect_after_paint(move |_| frames.set(frames.get() + 1));
        }
        // GTK4's ScrolledWindow overlay scrollbar waits ~2.3 s after programmatic
        // `scroll_to` before running a ~1 s fade-out animation (see `panels/live_chat.rs`).
        run(4500);
        frames.replace(0);
        run(2000);
        assert_eq!(frames.get(), 0, "idle thread view draws nothing");
        window.close();
        pump();
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn composer_sync_to_dynamic_send_reset_and_reply_guard() {
        use crate::vod::playback::tests::LocalMock;
        use serde_json::json;

        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();

        let ok = |rpid: i64| json!({"code": 0, "message": "0", "ttl": 1, "data": {"rpid": rpid, "reply": null}});
        let dup_err = json!({"code": 12051, "message": "dup", "ttl": 1});
        let main_empty = json!({"code": 0, "data": {"cursor": {"is_end": true}, "replies": []}});
        let server = LocalMock::new(vec![
            ("/x/v2/reply/wbi/main", vec![main_empty]),
            (
                "/x/v2/reply/add",
                vec![ok(9001), dup_err, ok(9002), ok(9003)],
            ),
        ]);

        struct SendHost {
            client: Client,
            cache: Rc<CoverCache>,
            toasts: RefCell<Vec<String>>,
        }
        impl CommentsHost for SendHost {
            fn client(&self) -> &Client {
                &self.client
            }
            fn cache(&self) -> &Rc<CoverCache> {
                &self.cache
            }
            fn generation(&self) -> u32 {
                0
            }
            fn target(&self) -> Option<ReplyTarget> {
                Some(ReplyTarget::archive(900_001))
            }
            fn toast(&self, message: &str) {
                self.toasts.borrow_mut().push(message.to_owned());
            }
            fn open_space(&self, _mid: i64, _name: String) {}
        }

        let client = server.logged_in_client();
        let host = Rc::new(SendHost {
            cache: CoverCache::new(client.clone()),
            client,
            toasts: RefCell::new(Vec::new()),
        });
        let panel = CommentsPanel::new(host.clone());
        let window = gtk4::Window::builder()
            .default_width(360)
            .default_height(500)
            .child(&panel.widget())
            .build();
        window.present();
        let ctx = glib::MainContext::default();
        let pump_until = |cond: &dyn Fn() -> bool| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < end {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                if cond() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(cond(), "condition timed out");
        };
        pump_until(&|| server.count("/x/v2/reply/wbi/main") >= 1);
        panel.composer.set_availability(Availability::Ready);

        // 1) Root comment with sync checked -> sends sync_to_dynamic=1 and resets on success.
        panel.composer.insert_text("主楼同步");
        panel.composer.set_sync_to_dynamic(true);
        assert!(panel.composer.sync_to_dynamic());
        panel.send();
        pump_until(&|| {
            server.post_bodies("/x/v2/reply/add").len() == 1 && panel.composer.text().is_empty()
        });
        assert!(
            !panel.composer.sync_check_active(),
            "successful post must reset sync_to_dynamic"
        );

        // 2) Root comment with sync checked -> failure keeps text and checkbox for retry.
        host.toasts.borrow_mut().clear();
        panel.composer.insert_text("失败保留");
        panel.composer.set_sync_to_dynamic(true);
        panel.send();
        pump_until(&|| {
            server.post_bodies("/x/v2/reply/add").len() == 2 && !host.toasts.borrow().is_empty()
        });
        assert_eq!(panel.composer.text(), "失败保留");
        assert!(
            panel.composer.sync_check_active(),
            "failed post must preserve sync_to_dynamic"
        );

        // 3) Root comment with sync unchecked -> omits sync_to_dynamic.
        panel.composer.set_sync_to_dynamic(false);
        panel.send();
        pump_until(&|| {
            server.post_bodies("/x/v2/reply/add").len() == 3 && panel.composer.text().is_empty()
        });

        // 4) Reply with checkbox checked before entering reply -> reply omits sync_to_dynamic.
        panel.composer.set_sync_to_dynamic(true);
        panel.composer.set_target(Some(ReplyTo {
            rpid: 55,
            root: 0,
            name: "楼主".into(),
            mid: 100,
            face: String::new(),
        }));
        assert!(!panel.composer.sync_to_dynamic());
        panel.composer.insert_text("回复内容");
        panel.send();
        pump_until(&|| {
            server.post_bodies("/x/v2/reply/add").len() == 4 && panel.composer.text().is_empty()
        });
        assert!(!panel.composer.sync_check_active());

        let bodies = server.post_bodies("/x/v2/reply/add");
        assert_eq!(bodies.len(), 4);
        let has_sync = |b: &str| b.split('&').any(|p| p == "sync_to_dynamic=1");
        let any_sync = |b: &str| b.split('&').any(|p| p.starts_with("sync_to_dynamic="));
        assert!(has_sync(&bodies[0]), "root checked: {}", bodies[0]);
        assert!(has_sync(&bodies[1]), "root failed retry: {}", bodies[1]);
        assert!(!any_sync(&bodies[2]), "root unchecked: {}", bodies[2]);
        assert!(!any_sync(&bodies[3]), "reply must omit sync: {}", bodies[3]);
        assert!(bodies[3].split('&').any(|p| p == "root=55"));
        assert!(bodies[3].split('&').any(|p| p == "parent=55"));

        window.close();
        pump();
    }

    #[test]
    fn comment_count_unit_and_main_title_dedup() {
        assert_eq!(format_comment_count(0), "0 条评论");
        assert_eq!(format_comment_count(42), "42 条评论");
        assert_eq!(format_comment_count(12345), "1.2万 条评论");

        assert!(show_main_title(false, false));
        assert!(!show_main_title(false, true));
        assert!(!show_main_title(true, false));
        assert!(!show_main_title(true, true));
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn thread_open_and_close_park_neutral_focus_and_keep_escape() {
        fn find_first<W: IsA<gtk4::Widget>>(root: &gtk4::Widget) -> Option<W> {
            if let Ok(w) = root.clone().downcast::<W>() {
                return Some(w);
            }
            let mut child = root.first_child();
            while let Some(c) = child {
                if let Some(found) = find_first::<W>(&c) {
                    return Some(found);
                }
                child = c.next_sibling();
            }
            None
        }
        fn collect<W: IsA<gtk4::Widget>>(root: &gtk4::Widget, out: &mut Vec<W>) {
            if let Ok(w) = root.clone().downcast::<W>() {
                out.push(w);
            }
            let mut child = root.first_child();
            while let Some(c) = child {
                collect(&c, out);
                child = c.next_sibling();
            }
        }

        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let host = Rc::new(OfflineHost {
            client,
            cache,
            allow: Cell::new(false),
            toasts: RefCell::new(Vec::new()),
        });
        let panel = CommentsPanel::new(host.clone());
        let sibling_btn = gtk4::Button::with_label("external");
        let outer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        outer.append(&sibling_btn);
        outer.append(&panel.widget());
        let window = gtk4::Window::new();
        window.set_default_size(480, 600);
        window.set_child(Some(&outer));
        window.present();
        pump();

        // Header controls keep keyboard Tab reachability without stealing focus on click.
        let mut sort_btns = Vec::<gtk4::ToggleButton>::new();
        collect(panel.main_header.upcast_ref(), &mut sort_btns);
        assert_eq!(sort_btns.len(), 2, "hot + time toggle buttons");
        for btn in &sort_btns {
            assert!(!btn.gets_focus_on_click());
            assert!(btn.is_focusable());
        }
        assert!(!panel.thread_back.gets_focus_on_click());
        assert!(panel.thread_back.is_focusable());
        assert!(!panel.thread_reset.gets_focus_on_click());
        assert!(panel.thread_reset.is_focusable());

        // Populate main list so row & thread views map cleanly.
        let root_reply = Reply {
            rpid: 100,
            reply_count: 4,
            spans: vec![bili_api::ReplySpan::Text("楼主".to_owned())],
            ..Default::default()
        };
        let root_obj = ReplyObject::new(root_reply, ReplyKind::Main, false, 0);
        panel.items().append(&root_obj);
        panel.show_main("list");
        pump();

        // Focus composer -> simulate outside-click blur -> main_list grabs focus -> open thread.
        let composer_tv: gtk4::TextView =
            find_first(panel.composer.widget().upcast_ref()).expect("composer TextView");
        panel.composer.set_availability(Availability::Ready);
        panel.composer.widget().set_visible(true);
        let settle = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                pump();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            pump();
        };
        settle(40);
        let overlay_h_before = panel.overlay.height();
        let spacer_h_before = panel.composer_spacer.height();
        let collapsed_h = panel.composer.widget().height();
        let overlay_b = panel
            .overlay
            .compute_bounds(&panel.widget)
            .expect("overlay bounds");
        let composer_b = panel
            .composer
            .widget()
            .compute_bounds(&panel.widget)
            .expect("composer bounds");
        assert!(overlay_h_before > 0);
        assert!(spacer_h_before > 0);
        assert!(
            spacer_h_before >= crate::widgets::reply_composer::DEFAULT_COLLAPSED_HEIGHT,
            "spacer must include composer border/padding: spacer={spacer_h_before}"
        );
        assert!(
            (spacer_h_before as f32 - composer_b.height()).abs() <= 1.0,
            "spacer must match collapsed composer border-box: spacer={spacer_h_before} composer={}",
            composer_b.height()
        );
        assert!(
            (overlay_b.y() + overlay_b.height() - composer_b.y()).abs() <= 1.0,
            "overlay bottom ({}) must meet collapsed composer top ({})",
            overlay_b.y() + overlay_b.height(),
            composer_b.y()
        );
        assert!(
            !panel
                .composer
                .widget()
                .has_css_class(theme::REPLY_COMPOSER_EXPANDED)
        );
        assert!(composer_tv.grab_focus());
        assert!(panel.composer_has_focus());
        settle(260);
        assert!(
            panel
                .composer
                .widget()
                .has_css_class(theme::REPLY_COMPOSER_EXPANDED)
        );
        assert!(
            panel.composer.widget().height() > collapsed_h,
            "composer must expand on focus: before={collapsed_h} after={}",
            panel.composer.widget().height()
        );
        assert_eq!(
            panel.overlay.height(),
            overlay_h_before,
            "expanding composer must not shift or shrink comments overlay"
        );
        assert_eq!(
            panel.composer_spacer.height(),
            spacer_h_before,
            "bottom spacer must stay fixed while composer expands"
        );
        GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
        settle(260);
        assert!(
            !panel
                .composer
                .widget()
                .has_css_class(theme::REPLY_COMPOSER_EXPANDED)
        );
        assert_eq!(
            panel.overlay.height(),
            overlay_h_before,
            "collapsing composer must not shift comments overlay"
        );
        panel.composer.widget().set_visible(false);
        pump();
        assert!(
            !panel.composer_spacer.is_visible(),
            "spacer hides with composer"
        );
        panel.composer.widget().set_visible(true);
        settle(40);
        assert!(panel.composer_spacer.is_visible());
        let overlay_b_after = panel
            .overlay
            .compute_bounds(&panel.widget)
            .expect("overlay bounds after remap");
        let composer_b_after = panel
            .composer
            .widget()
            .compute_bounds(&panel.widget)
            .expect("composer bounds after remap");
        assert!(
            overlay_b_after.y() + overlay_b_after.height() <= composer_b_after.y() + 1.0,
            "remapped composer must not overlap overlay bottom: overlay_bottom={} composer_top={}",
            overlay_b_after.y() + overlay_b_after.height(),
            composer_b_after.y()
        );
        assert!(panel.main_list.grab_focus());
        assert!(panel.has_focus_within());

        host.allow.set(true);
        panel.open_thread(&root_obj, 0);
        feed_page(
            &panel,
            vec![child(1, 100), child(2, 1), child(3, 2), child(4, 3)],
            1,
        );
        pump();
        assert!(panel.thread_visible());
        let overlay_widget = panel.overlay.clone().upcast::<gtk4::Widget>();
        assert_eq!(
            GtkWindowExt::focus(&window),
            Some(overlay_widget.clone()),
            "opening thread must park focus on neutral overlay, not thread_back"
        );
        assert_ne!(
            GtkWindowExt::focus(&window),
            Some(panel.thread_back.clone().upcast::<gtk4::Widget>())
        );

        // Thread list rows must not be focusable so clicks never trap Space inside the list.
        let mut list_items = Vec::<gtk4::Widget>::new();
        collect(panel.thread_list.upcast_ref(), &mut list_items);
        let row_widgets: Vec<_> = list_items
            .into_iter()
            .filter(|w| w.type_().name() == "GtkListItemWidget")
            .collect();
        assert!(!row_widgets.is_empty(), "expected mapped thread rows");
        for row in row_widgets {
            assert!(
                !row.is_focusable(),
                "thread GtkListItemWidget must not be focusable"
            );
        }

        // Branch push / pop rebuilds keep focus on the neutral overlay.
        panel.push_focus(3);
        pump();
        assert_eq!(
            GtkWindowExt::focus(&window),
            Some(overlay_widget.clone()),
            "push_focus must keep focus on neutral overlay"
        );
        assert_eq!(
            panel.on_key(gdk::Key::Escape, gdk::ModifierType::empty()),
            glib::Propagation::Stop
        );
        pump();
        assert!(panel.thread_visible());
        assert_eq!(
            GtkWindowExt::focus(&window),
            Some(overlay_widget.clone()),
            "pop_focus via Esc must keep focus on neutral overlay"
        );

        // Esc at top-level closes thread and keeps focus on neutral overlay (not main_list).
        assert_eq!(
            panel.on_key(gdk::Key::Escape, gdk::ModifierType::empty()),
            glib::Propagation::Stop
        );
        pump();
        assert!(!panel.thread_visible());
        assert_eq!(
            GtkWindowExt::focus(&window),
            Some(overlay_widget.clone()),
            "closing thread must park focus on neutral overlay, not main_list"
        );

        // Preview-line open with unfocused window also parks focus on overlay.
        GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
        host.allow.set(true);
        panel.open_thread(&root_obj, 0);
        pump();
        assert!(panel.thread_visible());
        assert_eq!(GtkWindowExt::focus(&window), Some(overlay_widget.clone()));
        panel.close_thread();
        pump();

        // Anchored open (`first.is_some()`) preserves focus on an external sibling widget.
        assert!(sibling_btn.grab_focus());
        assert_eq!(
            GtkWindowExt::focus(&window),
            Some(sibling_btn.clone().upcast::<gtk4::Widget>())
        );
        host.allow.set(true);
        panel.open_thread_with(&root_obj, 0, Some(child_page(vec![], 1, 0, true)));
        pump();
        assert!(panel.thread_visible());
        assert_eq!(
            GtkWindowExt::focus(&window),
            Some(sibling_btn.clone().upcast::<gtk4::Widget>()),
            "anchored open must leave external focus untouched"
        );

        window.close();
        pump();
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn bottom_comment_preview_not_occluded_by_collapsed_composer() {
        fn find_by_class(root: &gtk4::Widget, class: &str) -> Option<gtk4::Widget> {
            if root.has_css_class(class) {
                return Some(root.clone());
            }
            let mut child = root.first_child();
            while let Some(c) = child {
                if let Some(found) = find_by_class(&c, class) {
                    return Some(found);
                }
                child = c.next_sibling();
            }
            None
        }

        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();

        struct LoadedHost {
            client: Client,
            cache: Rc<CoverCache>,
        }
        impl CommentsHost for LoadedHost {
            fn client(&self) -> &Client {
                &self.client
            }
            fn cache(&self) -> &Rc<CoverCache> {
                &self.cache
            }
            fn generation(&self) -> u32 {
                0
            }
            fn target(&self) -> Option<ReplyTarget> {
                Some(ReplyTarget::archive(1))
            }
            fn toast(&self, _message: &str) {}
            fn open_space(&self, _mid: i64, _name: String) {}
        }

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let host = Rc::new(LoadedHost { client, cache });
        let panel = CommentsPanel::new(host);
        // Keep the synthetic list local by suppressing the first-map read.
        panel.model.borrow_mut().active_mut().end = true;
        let window = gtk4::Window::builder()
            .default_width(420)
            .default_height(520)
            .child(&panel.widget())
            .build();
        window.present();
        let settle = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                pump();
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            pump();
        };
        let wait_mapped = || {
            let ctx = glib::MainContext::default();
            let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < end && !panel.mapped.get() {
                while ctx.iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(panel.mapped.get(), "comments panel must map before test");
        };
        wait_mapped();
        pump();

        let make_reply = |rpid: i64, text: &str| Reply {
            rpid,
            author: bili_api::ReplyAuthor {
                mid: rpid,
                name: format!("用户{rpid}"),
                face: String::new(),
                level: 3,
                is_senior_member: false,
                vip_color: None,
            },
            text: text.to_owned(),
            spans: vec![bili_api::ReplySpan::Text(text.to_owned())],
            ctime: 1_700_000_000,
            ..Default::default()
        };
        let last_rpid = 6;
        for i in 1..last_rpid {
            let r = make_reply(i, "占满列表高度的测试评论内容");
            panel
                .items()
                .append(&ReplyObject::new(r, ReplyKind::Main, false, 0));
        }
        let mut last = make_reply(last_rpid, "最底一楼评论正文");
        last.reply_count = 5;
        let mut p1 = make_reply(601, "第一条楼中楼预览");
        p1.root = last_rpid as u64;
        p1.parent = last_rpid as u64;
        let mut p2 = make_reply(602, "第二条楼中楼预览");
        p2.root = last_rpid as u64;
        p2.parent = last_rpid as u64;
        last.preview = vec![p1, p2];
        panel
            .items()
            .append(&ReplyObject::new(last, ReplyKind::Main, false, 0));

        panel.show_main("list");
        panel.composer.set_availability(Availability::Ready);
        settle(60);

        // Scroll to the very bottom (repeat once in case recycled row sizes change upper).
        for _ in 0..2 {
            let target = (panel.vadj.upper() - panel.vadj.page_size()).max(0.0);
            panel.vadj.set_value(target);
            settle(60);
        }

        assert_eq!(panel.items().n_items(), last_rpid as u32);
        assert!(panel.composer.widget().is_visible());
        assert!(panel.composer.widget().is_mapped());
        assert!(
            panel.composer_spacer.height()
                >= crate::widgets::reply_composer::DEFAULT_COLLAPSED_HEIGHT,
            "spacer height ({}) must cover collapsed composer border-box",
            panel.composer_spacer.height()
        );
        let overlay_b = panel
            .overlay
            .compute_bounds(&panel.widget)
            .expect("overlay bounds");
        let composer_b = panel
            .composer
            .widget()
            .compute_bounds(&panel.widget)
            .expect("composer bounds");
        assert!(
            panel.vadj.upper() > panel.vadj.page_size(),
            "test list must fill vertical viewport (upper={} page_size={})",
            panel.vadj.upper(),
            panel.vadj.page_size()
        );
        assert!(
            overlay_b.y() + overlay_b.height() <= composer_b.y() + 0.5,
            "overlay bottom ({}) overlaps composer top ({})",
            overlay_b.y() + overlay_b.height(),
            composer_b.y()
        );

        let mut last_row = None;
        let mut item = panel.main_list.first_child();
        while let Some(w) = item {
            if let Some(row) = w.first_child().and_downcast::<ReplyRow>()
                && w.is_child_visible()
                && row.is_mapped()
                && row.bound_object().is_some_and(|o| o.rpid() == last_rpid)
            {
                last_row = Some(row);
            }
            item = w.next_sibling();
        }
        let last_row = last_row.expect("mapped bottom comment row");
        let row_b = last_row
            .compute_bounds(&panel.widget)
            .expect("bottom row bounds");
        let preview = find_by_class(last_row.upcast_ref(), theme::REPLY_PREVIEW)
            .expect("bottom comment preview block");
        assert!(preview.is_visible(), "preview block must be visible");
        let preview_b = preview
            .compute_bounds(&panel.widget)
            .expect("preview bounds");
        assert!(
            row_b.y() + row_b.height() <= composer_b.y() + 0.5,
            "bottom row bottom ({}) occluded by composer top ({})",
            row_b.y() + row_b.height(),
            composer_b.y()
        );
        assert!(
            preview_b.y() + preview_b.height() <= composer_b.y() + 0.5,
            "bottom preview bottom ({}) occluded by composer top ({})",
            preview_b.y() + preview_b.height(),
            composer_b.y()
        );

        window.destroy();
        pump();
    }
}

fn format_comment_count(n: u64) -> String {
    format!("{} 条评论", crate::feed_model::format_views(n))
}

fn show_main_title(in_tabs: bool, has_count: bool) -> bool {
    !in_tabs && !has_count
}

#[cfg(test)]
#[path = "comments/p8_tests.rs"]
mod p8_tests;
