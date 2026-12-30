//! One comment row (PiliPlus layout), in one of three kinds chosen per item
//! at bind time ([`ReplyKind`]); a recycled row can switch kinds because the
//! thread list holds the root comment and its tree nodes in one `ListView`:
//!
//! - `Main`: main list. 40 px avatar, body folded at 6 lines with the
//!   built-in「查看更多」, server preview block (≤3 lines + 「共 N 条回复」),
//!   bottom separator.
//! - `Root`: the root comment at the top of the thread panel. Like `Main`
//!   without fold, preview or separator.
//! - `Node`: a child reply in the tree. 30 px avatar, indented at most 3
//!   levels. With loaded descendants it gets a [`ReplyToggle`] on its own
//!   line: a [`reply_toggle::SIZE`] px circle (minus) when expanded, a
//!   capsule「⊕ 展开 N 条回复」when collapsed, whose left semicircle is the
//!   same circle. It sits
//!   at the start of the action row, centred on the node's line x
//!   ([`toggle_margins`]); card labels follow it.
//!
//! Connector lines (`Root` and `Node`, drawn in `snapshot` from
//! [`guides`]): the line of level `p` runs at the x of the level-`p` avatar
//! centre (level 0 = root). A node draws its parent line from the row top
//! into a rounded elbow ending at its avatar, continuing to the row bottom
//! unless it is the last child; ancestor lines that still have children
//! below pass straight through; a node (or the root) with visible children
//! starts its own line under its avatar. A node with a toggle splits its own
//! line at the toggle (whose y comes from its allocation in `snapshot`):
//! avatar → toggle top always (collapsed: the「half line」), toggle bottom →
//! row bottom only while children are visible. Rows carry no outer margin,
//! so the segments of adjacent rows join.
//!
//! Clicks: picture cells, preview lines, the toggle and the action buttons
//! (real buttons) and (once an `owner-activated` handler is connected) the
//! avatar / name claim their press, so the `ListView` does not also
//! activate the item; every other click falls through to the list item (the
//! panel decides what activation does). Right click or long press opens
//! 「复制评论」, which copies `Reply::text` (the raw message, emotes as
//! `[name]`), and on the viewer's own comments「删除」.
//!
//! The action row ends in like (glyph + count) / dislike / 「回复」 buttons
//! that only emit [`RowAction`]; the viewer's state on the item (vote, like
//! count, busy) changes in place through `state-changed` without touching
//! the layout. A placeholder item (deleted / missing reply) shows its
//! placeholder text in a framed box in the avatar slot (left edge and
//! height of the avatar, so the connectors meet it the same way; the frame
//! is stroked with the guides) and keeps only the connector lines and the
//! toggle.
//!
//! Images (avatar, pictures, emotes) are guarded by their request URL and
//! dropped on unbind, so a late texture never lands on a recycled row.

use std::cell::{Cell, Ref, RefCell};
use std::rc::Rc;

use bili_api::ReplyAction;

use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib, graphene, gsk};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::link_open::LinkFn;
use crate::player_tabs::TabSpec;
use crate::reply_model::{self, Placeholder, relative_time};
use crate::theme;
use crate::widgets::bili_badge::LevelBadge;
use crate::widgets::dyn_feed_pics::DynFeedPics;
use crate::widgets::reply_text::ReplyText;
use crate::widgets::reply_toggle::{self, ReplyToggle};
use crate::widgets::stat_icon::{StatGlyph, StatIcon};

/// Outer padding of `Main` / `Root` rows: left, top, right, bottom (px).
const PAD_MAIN: (i32, i32, i32, i32) = (16, 12, 16, 12);
/// Outer padding of `Node` rows (left is before the indent).
const PAD_NODE: (i32, i32, i32, i32) = (12, 8, 8, 2);
const AVATAR_MAIN: i32 = 40;
const AVATAR_NODE: i32 = 30;
/// Gap between avatar and the right column.
const AVATAR_GAP_MAIN: i32 = 12;
const AVATAR_GAP_NODE: i32 = 8;
/// Horizontal run from a parent line to the child's avatar edge (px), and
/// the elbow's corner radius.
const ELBOW: i32 = 10;
const ELBOW_RADIUS: f32 = 6.0;
/// Gap between an avatar's bottom and the line of its children.
const GUIDE_GAP: i32 = 2;
/// Connector stroke: 1 px at 25 % of the foreground (15 % read too faint
/// once the lines became short elbow segments).
const GUIDE_WIDTH: f32 = 1.0;
const GUIDE_ALPHA: f32 = 0.25;
/// Placeholder box in the avatar slot: text inset and corner radius (its
/// height is the node avatar's, its left edge the avatar's).
const PLACEHOLDER_PAD_X: i32 = 10;
const PLACEHOLDER_RADIUS: f32 = 6.0;
/// Spacing between the action row's children.
const ACTION_SPACING: i32 = 4;
/// Main-list fold.
const MAIN_MAX_LINES: u32 = 6;
const PREVIEW_MAX_LINES: u32 = 2;
/// Server previews shown at most.
const PREVIEW_LINES: usize = 3;
/// Separator inset and opacity. It starts at the `Main` text column (x = 68)
/// and ends flush with the right padding.
const SEP_START: f32 = (PAD_MAIN.0 + AVATAR_MAIN + AVATAR_GAP_MAIN) as f32;
const SEP_END: f32 = PAD_MAIN.2 as f32;
const SEP_ALPHA: f32 = 0.08;

/// What a row shows for its item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyKind {
    Main,
    /// `has_kids`: the tree below has visible rows (draw the root line).
    Root {
        has_kids: bool,
    },
    /// `depth` is the real tree depth (1 = direct reply to the root);
    /// `child_count` counts loaded descendants, hidden ones included. The
    /// connector fields are [`reply_model::Row`]'s.
    Node {
        depth: u8,
        child_count: u32,
        collapsed: bool,
        last: bool,
        rails: u8,
        has_kids: bool,
    },
    /// Entry row「继续深入（N 条回复）→」under a truncated depth-3 node.
    More {
        child_count: u32,
        rails: u8,
    },
    /// Blank bottom slack of the thread list (`height` px, no content);
    /// see `panels/comments.rs`.
    Slack {
        height: i32,
    },
}

impl ReplyKind {
    pub fn node(row: &reply_model::Row) -> Self {
        if row.more {
            Self::More {
                child_count: row.child_count,
                rails: row.rails,
            }
        } else {
            Self::Node {
                depth: row.depth,
                child_count: row.child_count,
                collapsed: row.collapsed,
                last: row.last,
                rails: row.rails,
                has_kids: row.has_kids,
            }
        }
    }
}

/// A row's action button or menu item was used (signal `action`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowAction {
    Like,
    Dislike,
    /// Make this comment the composer's reply target.
    Reply,
    /// 「删除」 from the menu (own comments only); the panel confirms.
    Delete,
}

impl RowAction {
    const ALL: [Self; 4] = [Self::Like, Self::Dislike, Self::Reply, Self::Delete];

    fn code(self) -> u32 {
        match self {
            Self::Like => 0,
            Self::Dislike => 1,
            Self::Reply => 2,
            Self::Delete => 3,
        }
    }

    fn from_code(code: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.code() == code)
    }
}

/// Text of a placeholder row.
pub fn placeholder_text(placeholder: Placeholder) -> &'static str {
    match placeholder {
        Placeholder::Deleted => "该评论已删除",
        Placeholder::Missing => "该评论不可见",
    }
}

/// Tooltip of the action buttons while logged out.
const LOGGED_OUT_TIP: &str = "登录后可用";

/// The part of a kind that decides the row's geometry (and the toggle's
/// text); a change outside it (connector fields, an expanded node's count)
/// only needs a redraw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayoutKey {
    Main,
    Root,
    Node {
        level: u8,
        /// `Some((collapsed, count shown))` with a toggle.
        toggle: Option<(bool, u32)>,
    },
    More(u32),
    Slack(i32),
}

impl LayoutKey {
    fn of(kind: ReplyKind) -> Self {
        match kind {
            ReplyKind::Main => Self::Main,
            ReplyKind::Root { .. } => Self::Root,
            ReplyKind::Node {
                depth,
                child_count,
                collapsed,
                ..
            } => {
                let level = reply_model::visual_level(depth);
                Self::Node {
                    level,
                    toggle: (level < reply_model::MAX_VISUAL_LEVEL && child_count > 0)
                        .then_some((collapsed, if collapsed { child_count } else { 0 })),
                }
            }
            ReplyKind::More { child_count, .. } => Self::More(child_count),
            ReplyKind::Slack { height } => Self::Slack(height),
        }
    }
}

/// Left edge of the level-`level` avatar (0 = root).
fn avatar_left(level: u8) -> i32 {
    match level {
        0 => PAD_MAIN.0,
        l => line_x(l - 1) + ELBOW,
    }
}

/// x of the level-`level` line: that level's avatar centre.
fn line_x(level: u8) -> i32 {
    match level {
        0 => PAD_MAIN.0 + AVATAR_MAIN / 2,
        l => avatar_left(l) + AVATAR_NODE / 2,
    }
}

/// Node rows with a toggle: the action row's start margin and the toggle's
/// end margin, in `content` coordinates (`content` starts at the node's
/// avatar left). The toggle's centre (odd [`reply_toggle::SIZE`], so a
/// half pixel) lands on the centre of the node's 1 px guide, which
/// [`guide_path`] strokes at `line_x - 0.5`; the card labels start at the
/// body column, as they do without a toggle.
fn toggle_margins() -> (i32, i32) {
    let start = AVATAR_NODE / 2 - (reply_toggle::SIZE + 1) / 2;
    let end = AVATAR_NODE + AVATAR_GAP_NODE - (start + reply_toggle::SIZE) - ACTION_SPACING;
    (start, end)
}

/// One connector segment, in row coordinates (px).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Guide {
    /// Straight vertical line at `x` from `y0` to `y1`.
    Line { x: i32, y0: i32, y1: i32 },
    /// From the row top at `x` down to `y`, a rounded corner, then right
    /// to `x_end` (the avatar's left edge) at height `y`.
    Elbow { x: i32, y: i32, x_end: i32 },
}

/// Connector segments of a row of `kind` and height `h`. `toggle` is the
/// node toggle's (top, bottom) in row coordinates when it is shown; `more_y`
/// is the vertical centre of `more_btn` for `ReplyKind::More`.
fn guides(kind: ReplyKind, h: i32, toggle: Option<(i32, i32)>, more_y: Option<i32>) -> Vec<Guide> {
    let mut out = Vec::new();
    match kind {
        ReplyKind::Main | ReplyKind::Slack { .. } => {}
        ReplyKind::Root { has_kids } => {
            if has_kids {
                out.push(Guide::Line {
                    x: line_x(0),
                    y0: PAD_MAIN.1 + AVATAR_MAIN + GUIDE_GAP,
                    y1: h,
                });
            }
        }
        ReplyKind::Node {
            depth,
            child_count,
            collapsed,
            last,
            rails,
            has_kids,
        } => {
            let v = reply_model::visual_level(depth);
            for p in 0..v - 1 {
                if rails & (1 << p) != 0 {
                    out.push(Guide::Line {
                        x: line_x(p),
                        y0: 0,
                        y1: h,
                    });
                }
            }
            let parent = line_x(v - 1);
            out.push(Guide::Elbow {
                x: parent,
                y: PAD_NODE.1 + AVATAR_NODE / 2,
                x_end: avatar_left(v),
            });
            if !last {
                out.push(Guide::Line {
                    x: parent,
                    y0: 0,
                    y1: h,
                });
            }
            let own = line_x(v);
            let own_top = PAD_NODE.1 + AVATAR_NODE + GUIDE_GAP;
            match toggle {
                Some((top, bottom)) if v < reply_model::MAX_VISUAL_LEVEL && child_count > 0 => {
                    out.push(Guide::Line {
                        x: own,
                        y0: own_top,
                        y1: top,
                    });
                    if has_kids && !collapsed {
                        out.push(Guide::Line {
                            x: own,
                            y0: bottom,
                            y1: h,
                        });
                    }
                }
                _ if has_kids => out.push(Guide::Line {
                    x: own,
                    y0: own_top,
                    y1: h,
                }),
                _ => {}
            }
        }
        ReplyKind::More { rails, .. } => {
            for p in 0..reply_model::MAX_VISUAL_LEVEL {
                if rails & (1 << p) != 0 {
                    out.push(Guide::Line {
                        x: line_x(p),
                        y0: 0,
                        y1: h,
                    });
                }
            }
            out.push(Guide::Elbow {
                x: line_x(reply_model::MAX_VISUAL_LEVEL),
                y: more_y.unwrap_or(h / 2),
                x_end: avatar_left(reply_model::MAX_VISUAL_LEVEL + 1),
            });
        }
    }
    out.retain(|g| !matches!(g, Guide::Line { y0, y1, .. } if y1 <= y0));
    out
}

/// One path for all segments and the placeholder `frame` (a single stroke,
/// so overlaps do not darken). A 1 px line centred half a pixel left of /
/// above the integer coordinate covers exactly one device pixel at scale 1
/// and 2; the frame is inset half a pixel so its outline stays inside its
/// integer bounds (the elbow's run ends exactly at its left edge).
fn guide_path(segments: &[Guide], frame: Option<(i32, i32, i32, i32)>) -> gsk::Path {
    let b = gsk::PathBuilder::new();
    if let Some((x, y, w, h)) = frame.filter(|f| f.2 > 1 && f.3 > 1) {
        let rect = graphene::Rect::new(
            x as f32 + 0.5,
            y as f32 + 0.5,
            (w - 1) as f32,
            (h - 1) as f32,
        );
        b.add_rounded_rect(&gsk::RoundedRect::from_rect(rect, PLACEHOLDER_RADIUS));
    }
    let px = |v: i32| v as f32 - 0.5;
    for g in segments {
        match *g {
            Guide::Line { x, y0, y1 } => {
                b.move_to(px(x), y0 as f32);
                b.line_to(px(x), y1 as f32);
            }
            Guide::Elbow { x, y, x_end } => {
                let (x, y) = (px(x), px(y));
                b.move_to(x, 0.0);
                b.line_to(x, y - ELBOW_RADIUS);
                b.conic_to(x, y, x + ELBOW_RADIUS, y, std::f32::consts::FRAC_1_SQRT_2);
                b.line_to(x_end as f32, y);
            }
        }
    }
    b.to_path()
}

/// `"名字: "` for a direct reply to the root, `"名字 "` otherwise (the
/// message then starts with the server's「回复 @x :」).
fn preview_lead(root_rpid: i64, preview: &bili_api::Reply) -> String {
    let root = u64::try_from(root_rpid).unwrap_or(0);
    let direct = preview.parent == 0 || preview.parent == preview.root || preview.parent == root;
    let sep = if direct { ": " } else { " " };
    format!("{}{sep}", preview.author.name)
}

/// 「相对时间 • IP属地」, either part may be missing.
fn meta_line(reply: &bili_api::Reply, now: i64) -> String {
    let mut meta = relative_time(reply.ctime, now);
    if let Some(loc) = reply.location.as_deref().filter(|l| !l.is_empty()) {
        if !meta.is_empty() {
            meta.push_str(" • ");
        }
        meta.push_str(loc);
    }
    meta
}

#[cfg(test)]
thread_local! {
    /// rpids whose avatar `bind` (re)loaded, for the panel's frame test.
    static AVATAR_LOADS: RefCell<Vec<i64>> = const { RefCell::new(Vec::new()) };
}

/// Drain [`AVATAR_LOADS`].
#[cfg(test)]
pub fn take_avatar_loads() -> Vec<i64> {
    AVATAR_LOADS.with(|l| std::mem::take(&mut *l.borrow_mut()))
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

glib::wrapper! {
    pub struct ReplyObject(ObjectSubclass<imp::ReplyObjectImp>);
}

mod imp {
    use super::*;

    pub struct ReplyObjectImp {
        pub reply: RefCell<bili_api::Reply>,
        pub placeholder: Cell<Option<Placeholder>>,
        pub kind: Cell<ReplyKind>,
        pub pinned: Cell<bool>,
        pub upper_mid: Cell<u64>,
        pub highlight: Cell<bool>,
        /// The viewer's vote and the like count shown (start from the
        /// reply, then follow confirmed writes).
        pub action: Cell<ReplyAction>,
        pub like: Cell<u64>,
        /// A like / dislike request for this comment is in flight.
        pub busy: Cell<bool>,
        /// Logged-in viewer's mid; 0 = logged out (actions unavailable).
        pub viewer: Cell<i64>,
        pub write_allowed: Cell<bool>,
        /// Row a `Slack` item is bound to (empty while unbound).
        pub slack_row: RefCell<glib::WeakRef<super::ReplyRow>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ReplyObjectImp {
        type ParentType = glib::Object;
        type Type = super::ReplyObject;
        const NAME: &'static str = "BilinuxReplyObject";

        fn new() -> Self {
            Self {
                reply: RefCell::new(bili_api::Reply::default()),
                placeholder: Cell::new(None),
                kind: Cell::new(ReplyKind::Main),
                pinned: Cell::new(false),
                upper_mid: Cell::new(0),
                highlight: Cell::new(false),
                action: Cell::new(ReplyAction::None),
                like: Cell::new(0),
                busy: Cell::new(false),
                viewer: Cell::new(0),
                write_allowed: Cell::new(true),
                slack_row: RefCell::new(glib::WeakRef::new()),
            }
        }
    }

    impl ObjectImpl for ReplyObjectImp {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("kind-changed").build(),
                    glib::subclass::Signal::builder("reply-changed").build(),
                    glib::subclass::Signal::builder("state-changed").build(),
                ]
            })
        }
    }
}

impl ReplyObject {
    /// `upper_mid` is the subject's uploader (`UP` tag); 0 = unknown.
    pub fn new(reply: bili_api::Reply, kind: ReplyKind, pinned: bool, upper_mid: u64) -> Self {
        let this: Self = glib::Object::new();
        let imp = this.imp();
        imp.action.set(reply.action);
        imp.like.set(reply.like);
        *imp.reply.borrow_mut() = reply;
        imp.kind.set(kind);
        imp.pinned.set(pinned);
        imp.upper_mid.set(upper_mid);
        this
    }

    /// Do not hold the borrow across calls that may replace the content
    /// ([`Self::replace_content`], [`Self::update_reply`]).
    pub fn reply(&self) -> Ref<'_, bili_api::Reply> {
        self.imp().reply.borrow()
    }

    pub fn rpid(&self) -> i64 {
        self.imp().reply.borrow().rpid
    }

    pub fn placeholder(&self) -> Option<Placeholder> {
        self.imp().placeholder.get()
    }

    /// Set before the item is shown (no signal).
    pub fn set_placeholder(&self, placeholder: Option<Placeholder>) {
        self.imp().placeholder.set(placeholder);
    }

    /// Replace the content in place (a placeholder filled by its real
    /// reply, or a reply turned into a placeholder); vote state restarts
    /// from the new reply. A bound row refills itself (`reply-changed`).
    pub fn replace_content(&self, reply: bili_api::Reply, placeholder: Option<Placeholder>) {
        let imp = self.imp();
        imp.action.set(reply.action);
        imp.like.set(reply.like);
        imp.placeholder.set(placeholder);
        *imp.reply.borrow_mut() = reply;
        self.emit_by_name::<()>("reply-changed", &[]);
    }

    /// Edit the reply in place (reply count, preview) after a confirmed
    /// write; a bound row refills itself. The vote state is kept.
    pub fn update_reply(&self, f: impl FnOnce(&mut bili_api::Reply)) {
        f(&mut self.imp().reply.borrow_mut());
        self.emit_by_name::<()>("reply-changed", &[]);
    }

    pub fn kind(&self) -> ReplyKind {
        self.imp().kind.get()
    }

    /// Update the kind in place (the item stays in its store, so the
    /// `ListView` keeps its anchor / focus item); a bound row re-lays
    /// itself out via `kind-changed`.
    pub fn set_kind(&self, kind: ReplyKind) {
        if self.imp().kind.replace(kind) != kind {
            self.emit_by_name::<()>("kind-changed", &[]);
        }
    }

    fn connect_unit<F: Fn(&Self) + 'static>(&self, signal: &str, f: F) -> glib::SignalHandlerId {
        self.connect_local(signal, false, move |values| {
            let obj = values[0].get::<ReplyObject>().expect("object arg");
            f(&obj);
            None
        })
    }

    pub fn pinned(&self) -> bool {
        self.imp().pinned.get()
    }

    pub fn upper_mid(&self) -> u64 {
        self.imp().upper_mid.get()
    }

    /// Height of a `Slack` item (0 for other kinds).
    pub fn slack_height(&self) -> i32 {
        match self.kind() {
            ReplyKind::Slack { height } => height,
            _ => 0,
        }
    }

    /// Height the bound row of a `Slack` item was last allocated, i.e. what
    /// the list's current layout includes (`None` while unbound or off
    /// screen: a `ListView` does not allocate rows out of view). Read from
    /// the allocation: `ReplyRow` is a `Box`, whose layout manager is
    /// allocated instead of the `size_allocate` vfunc.
    pub fn slack_laid(&self) -> Option<i32> {
        let row = self.imp().slack_row.borrow().upgrade()?;
        (row.is_mapped() && row.bound_object().as_ref() == Some(self)).then(|| row.height())
    }

    pub fn highlight(&self) -> bool {
        self.imp().highlight.get()
    }

    /// Set it before the item is added to the store; a bound row follows
    /// a later change (`state-changed`).
    pub fn set_highlight(&self, highlight: bool) {
        if self.imp().highlight.replace(highlight) != highlight {
            self.emit_by_name::<()>("state-changed", &[]);
        }
    }

    pub fn action(&self) -> ReplyAction {
        self.imp().action.get()
    }

    pub fn like(&self) -> u64 {
        self.imp().like.get()
    }

    /// After a confirmed vote.
    pub fn set_vote(&self, action: ReplyAction, like: u64) {
        let imp = self.imp();
        // Both replaced before comparing (no short circuit).
        let action_changed = imp.action.replace(action) != action;
        let like_changed = imp.like.replace(like) != like;
        if action_changed || like_changed {
            self.emit_by_name::<()>("state-changed", &[]);
        }
    }

    pub fn busy(&self) -> bool {
        self.imp().busy.get()
    }

    pub fn set_busy(&self, busy: bool) {
        if self.imp().busy.replace(busy) != busy {
            self.emit_by_name::<()>("state-changed", &[]);
        }
    }

    /// Viewer mid (0 = logged out). Set before the item is shown.
    pub fn viewer(&self) -> i64 {
        self.imp().viewer.get()
    }

    pub fn set_viewer(&self, mid: i64) {
        self.imp().viewer.set(mid.max(0));
    }

    pub fn write_allowed(&self) -> bool {
        self.imp().write_allowed.get()
    }

    pub fn set_write_allowed(&self, allowed: bool) {
        if self.imp().write_allowed.replace(allowed) != allowed {
            self.emit_by_name::<()>("state-changed", &[]);
        }
    }

    /// The viewer wrote this comment (delete is offered).
    pub fn is_own(&self) -> bool {
        let viewer = self.viewer();
        viewer != 0 && self.placeholder().is_none() && self.reply().author.mid == viewer
    }
}

pub type OpenLinkBgFn = Rc<dyn Fn(TabSpec)>;

mod row_imp {
    use super::*;

    pub struct ReplyRow {
        pub(super) content: gtk4::Box,
        pub(super) head: gtk4::Box,
        pub(super) body: gtk4::Box,
        pub(super) avatar: adw::Avatar,
        pub(super) name_row: gtk4::Box,
        pub(super) name: gtk4::Label,
        /// 「该评论已删除」/「该评论不可见」 (placeholder items only), inside
        /// `placeholder_box`, which takes the avatar's slot; its frame is
        /// stroked in `snapshot` with the guides.
        pub(super) placeholder: gtk4::Label,
        pub(super) placeholder_box: gtk4::Box,
        pub(super) level: LevelBadge,
        pub(super) up: gtk4::Label,
        pub(super) meta: gtk4::Label,
        pub(super) top_tag: gtk4::Label,
        pub(super) text: ReplyText,
        pub(super) pics: DynFeedPics,
        pub(super) labels: gtk4::Label,
        pub(super) like_btn: gtk4::Button,
        pub(super) like_icon: StatIcon,
        pub(super) like_count: gtk4::Label,
        pub(super) dislike_btn: gtk4::Button,
        pub(super) dislike_icon: StatIcon,
        pub(super) reply_btn: gtk4::Button,
        pub(super) preview: gtk4::Box,
        pub(super) preview_lines: Vec<ReplyText>,
        pub(super) footer: gtk4::Box,
        pub(super) footer_up: gtk4::Label,
        pub(super) footer_count: gtk4::Label,
        pub(super) actions: gtk4::Box,
        pub(super) toggle: ReplyToggle,
        pub(super) more_btn: gtk4::Button,
        pub(super) menu_model: gio::Menu,
        pub(super) copy_section: gio::Menu,
        pub(super) delete_section: gio::Menu,
        pub(super) popover: gtk4::PopoverMenu,
        /// `reply.copy-selection`; enabled when the body or any preview line
        /// has an active text selection (hidden while disabled).
        pub(super) copy_selection_action: gio::SimpleAction,
        /// `reply.delete`; enabled per item when the menu opens (the menu
        /// item is hidden while it is disabled).
        pub(super) delete_action: gio::SimpleAction,
        /// Background-open handler for playable video / PGC / live links in
        /// this comment row.
        pub(super) on_link_bg: RefCell<Option<OpenLinkBgFn>>,
        /// Playable link resolved at the most recent right-click point.
        pub(super) pending_link_bg: RefCell<Option<TabSpec>>,
        pub(super) bound: RefCell<Option<ReplyObject>>,
        /// `kind-changed` / `reply-changed` / `state-changed` handlers on
        /// the bound item.
        pub(super) handlers: RefCell<Vec<glib::SignalHandlerId>>,
        pub(super) cache: RefCell<Option<Rc<CoverCache>>>,
        pub(super) avatar_url: RefCell<Option<String>>,
        /// Bound kind; `snapshot` draws its connector lines.
        pub(super) kind: Cell<ReplyKind>,
        /// Bottom separator (Main rows only).
        pub(super) separator: Cell<bool>,
        /// An `owner-activated` handler is connected; until then author
        /// clicks are not claimed and fall through to item activation.
        pub(super) owner_hooked: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ReplyRow {
        type ParentType = gtk4::Box;
        type Type = super::ReplyRow;
        const NAME: &'static str = "BilinuxReplyRow";

        fn new() -> Self {
            let label = |classes: &[&str]| {
                gtk4::Label::builder()
                    .xalign(0.0)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .css_classes(classes.to_vec())
                    .build()
            };
            let tag = |text: &str, class: &str| {
                gtk4::Label::builder()
                    .label(text)
                    .valign(gtk4::Align::Center)
                    .halign(gtk4::Align::Start)
                    .css_classes([class])
                    .visible(false)
                    .build()
            };
            let text = ReplyText::new();
            text.add_css_class(theme::REPLY_BODY);
            let preview_lines = (0..PREVIEW_LINES)
                .map(|_| {
                    let line = ReplyText::new();
                    line.add_css_class(theme::REPLY_BODY);
                    line.set_max_lines(Some(PREVIEW_MAX_LINES));
                    line.set_cursor_from_name(Some("pointer"));
                    line.set_visible(false);
                    line
                })
                .collect();
            let footer_up = gtk4::Label::builder()
                .label("UP主等人 ")
                .css_classes([theme::REPLY_FOOTER])
                .visible(false)
                .build();
            let footer_count = gtk4::Label::builder()
                .css_classes([theme::REPLY_FOOTER, theme::DYN_ACCENT])
                .build();
            let footer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            footer.append(&footer_up);
            footer.append(&footer_count);
            footer.set_cursor_from_name(Some("pointer"));
            let menu = gio::Menu::new();
            let copy_section = gio::Menu::new();
            let copy_sel_item = gio::MenuItem::new(Some("复制选中"), Some("reply.copy-selection"));
            copy_sel_item.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
            copy_section.append_item(&copy_sel_item);
            copy_section.append(Some("复制评论"), Some("reply.copy"));
            let delete_section = gio::Menu::new();
            let delete_item = gio::MenuItem::new(Some("删除"), Some("reply.delete"));
            delete_item.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
            delete_section.append_item(&delete_item);
            menu.append_section(None, &copy_section);
            menu.append_section(None, &delete_section);
            let popover = gtk4::PopoverMenu::from_model(Some(&menu));
            popover.set_has_arrow(false);
            popover.set_halign(gtk4::Align::Start);
            let action_btn = |child: &gtk4::Widget| {
                gtk4::Button::builder()
                    .child(child)
                    .valign(gtk4::Align::Center)
                    .focus_on_click(false)
                    .css_classes(["flat", theme::INTERACT_BTN, theme::REPLY_ACTION])
                    .build()
            };
            let like_count = gtk4::Label::builder()
                .css_classes(["caption"])
                .visible(false)
                .build();
            let like_icon = StatIcon::new(StatGlyph::Like);
            let like_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
            like_box.append(&like_icon);
            like_box.append(&like_count);
            let like_btn = action_btn(like_box.upcast_ref());
            let dislike_icon = StatIcon::new(StatGlyph::Dislike);
            let dislike_btn = action_btn(dislike_icon.upcast_ref());
            let reply_btn = action_btn(gtk4::Label::builder().label("回复").build().upcast_ref());
            Self {
                content: gtk4::Box::new(gtk4::Orientation::Vertical, 10),
                head: gtk4::Box::new(gtk4::Orientation::Horizontal, AVATAR_GAP_MAIN),
                body: gtk4::Box::new(gtk4::Orientation::Vertical, 6),
                avatar: adw::Avatar::new(AVATAR_MAIN, None, true),
                name_row: gtk4::Box::new(gtk4::Orientation::Horizontal, 6),
                name: label(&[theme::REPLY_NAME]),
                placeholder: gtk4::Label::builder()
                    .xalign(0.0)
                    .valign(gtk4::Align::Center)
                    .margin_start(PLACEHOLDER_PAD_X)
                    .margin_end(PLACEHOLDER_PAD_X)
                    .css_classes([theme::REPLY_BODY, "dim-label"])
                    .build(),
                placeholder_box: gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .valign(gtk4::Align::Start)
                    .height_request(AVATAR_NODE)
                    .visible(false)
                    .build(),
                // Match the visible glyph height of the 14px nickname.
                level: LevelBadge::new(11),
                up: tag("UP", theme::REPLY_UP),
                meta: label(&[theme::REPLY_META, "dim-label"]),
                top_tag: tag("TOP", theme::REPLY_TOP),
                text,
                pics: DynFeedPics::new(),
                labels: gtk4::Label::builder()
                    .xalign(0.0)
                    .hexpand(true)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .css_classes(["caption", "dim-label"])
                    .build(),
                like_btn,
                like_icon,
                like_count,
                dislike_btn,
                dislike_icon,
                reply_btn,
                preview: gtk4::Box::new(gtk4::Orientation::Vertical, 4),
                preview_lines,
                footer,
                footer_up,
                footer_count,
                actions: gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .spacing(ACTION_SPACING)
                    .margin_end(5)
                    .build(),
                toggle: ReplyToggle::new(),
                more_btn: gtk4::Button::builder()
                    .halign(gtk4::Align::Start)
                    .valign(gtk4::Align::Center)
                    .focus_on_click(false)
                    .margin_start(avatar_left(reply_model::MAX_VISUAL_LEVEL + 1))
                    .margin_top(4)
                    .margin_bottom(4)
                    .margin_end(8)
                    .visible(false)
                    .css_classes(["flat", theme::REPLY_ACTION, theme::DYN_ACCENT])
                    .build(),
                menu_model: menu,
                copy_section,
                delete_section,
                popover,
                copy_selection_action: gio::SimpleAction::new("copy-selection", None),
                delete_action: gio::SimpleAction::new("delete", None),
                on_link_bg: RefCell::new(None),
                pending_link_bg: RefCell::new(None),
                bound: RefCell::new(None),
                handlers: RefCell::new(Vec::new()),
                cache: RefCell::new(None),
                avatar_url: RefCell::new(None),
                kind: Cell::new(ReplyKind::Main),
                separator: Cell::new(false),
                owner_hooked: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for ReplyRow {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("open-thread")
                        .param_types([u64::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("toggle")
                        .param_types([u64::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("focus-branch")
                        .param_types([u64::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("pic-activated")
                        .param_types([u32::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("owner-activated")
                        .param_types([i64::static_type(), String::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("action")
                        .param_types([u32::static_type()])
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Vertical);

            // Head: avatar + (name row, meta), or the placeholder box in the
            // avatar's place.
            self.name_row.append(&self.name);
            self.name_row.append(&self.level);
            self.name_row.append(&self.up);
            let names = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(0)
                .valign(gtk4::Align::Center)
                .hexpand(true)
                .build();
            self.meta.set_margin_top(8);
            names.append(&self.name_row);
            names.append(&self.meta);
            self.placeholder_box.append(&self.placeholder);
            self.avatar.set_valign(gtk4::Align::Start);
            self.head.append(&self.avatar);
            self.head.append(&self.placeholder_box);
            self.head.append(&names);

            // Action row: [toggle] card labels … like (glyph + count),
            // dislike,「回复」. It spans the body from the avatar column so
            // the toggle can sit on the node's line; the other body
            // children carry the body indent themselves (see `bind`).
            self.labels.set_valign(gtk4::Align::Center);
            self.toggle.set_visible(false);
            self.actions.append(&self.toggle);
            self.actions.append(&self.labels);
            self.actions.append(&self.like_btn);
            self.actions.append(&self.dislike_btn);
            self.actions.append(&self.reply_btn);

            // Preview block.
            self.preview.add_css_class(theme::REPLY_PREVIEW);
            self.preview.set_margin_top(2);
            self.preview.set_margin_bottom(7);
            for line in &self.preview_lines {
                self.preview.append(line);
            }
            self.preview.append(&self.footer);

            self.body.append(&self.top_tag);
            self.body.append(&self.text);
            self.body.append(&self.pics);
            self.body.append(&self.actions);
            self.body.append(&self.preview);

            self.content.append(&self.head);
            self.content.append(&self.body);
            obj.append(&self.content);
            obj.append(&self.more_btn);
            // A native child: Box layout skips it. It is positioned when it
            // maps (`popup_menu` sets `pointing-to` first); a `size_allocate`
            // override would never run, GTK allocates a Box through its
            // layout manager instead of the vfunc.
            self.popover.set_parent(&*obj);

            obj.hook_owner(self.avatar.upcast_ref());
            obj.hook_owner(self.name.upcast_ref());
            obj.hook_preview();
            obj.hook_menu();
            {
                let weak = obj.downgrade();
                self.pics.connect_pic_activated(move |_, index| {
                    if let Some(row) = weak.upgrade() {
                        row.emit_by_name::<()>("pic-activated", &[&index]);
                    }
                });
            }
            for (button, action) in [
                (&self.like_btn, RowAction::Like),
                (&self.dislike_btn, RowAction::Dislike),
                (&self.reply_btn, RowAction::Reply),
            ] {
                let weak = obj.downgrade();
                button.connect_clicked(move |_| {
                    if let Some(row) = weak.upgrade()
                        && row.bound_object().is_some_and(|o| o.write_allowed())
                    {
                        row.emit_by_name::<()>("action", &[&action.code()]);
                    }
                });
            }
            {
                let weak = obj.downgrade();
                self.toggle.connect_clicked(move |_| {
                    if let Some(row) = weak.upgrade()
                        && let Some(rpid) = row.bound_rpid()
                    {
                        row.emit_by_name::<()>("toggle", &[&rpid]);
                    }
                });
            }
            {
                let weak = obj.downgrade();
                self.more_btn.connect_clicked(move |_| {
                    if let Some(row) = weak.upgrade()
                        && let Some(rpid) = row.bound_rpid()
                    {
                        row.emit_by_name::<()>("focus-branch", &[&rpid]);
                    }
                });
            }
        }

        fn dispose(&self) {
            self.popover.unparent();
        }
    }

    impl WidgetImpl for ReplyRow {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            let fg = obj.color();
            let tint =
                |alpha: f32| gdk::RGBA::new(fg.red(), fg.green(), fg.blue(), fg.alpha() * alpha);
            // Connector lines under the children (avatars draw on top). The
            // toggle's y is read from its allocation so line ends meet its
            // outline exactly.
            let toggle = self
                .toggle
                .is_visible()
                .then(|| self.toggle.compute_bounds(&*obj))
                .flatten()
                .map(|b| (b.y().round() as i32, (b.y() + b.height()).round() as i32));
            let more_y = self
                .more_btn
                .is_visible()
                .then(|| self.more_btn.compute_bounds(&*obj))
                .flatten()
                .map(|b| (b.y() + b.height() / 2.0).round() as i32);
            let segments = guides(self.kind.get(), obj.height(), toggle, more_y);
            let frame = self
                .placeholder_box
                .is_visible()
                .then(|| self.placeholder_box.compute_bounds(&*obj))
                .flatten()
                .map(|b| {
                    let (x, y) = (b.x().round() as i32, b.y().round() as i32);
                    let (x1, y1) = (
                        (b.x() + b.width()).round() as i32,
                        (b.y() + b.height()).round() as i32,
                    );
                    (x, y, x1 - x, y1 - y)
                });
            if !segments.is_empty() || frame.is_some() {
                snapshot.append_stroke(
                    &guide_path(&segments, frame),
                    &gsk::Stroke::new(GUIDE_WIDTH),
                    &tint(GUIDE_ALPHA),
                );
            }
            self.parent_snapshot(snapshot);
            if self.separator.get() && w > SEP_START + SEP_END {
                snapshot.append_color(
                    &tint(SEP_ALPHA),
                    &graphene::Rect::new(SEP_START, h - 1.0, w - SEP_START - SEP_END, 1.0),
                );
            }
        }
    }

    impl BoxImpl for ReplyRow {}
}

glib::wrapper! {
    pub struct ReplyRow(ObjectSubclass<row_imp::ReplyRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl ReplyRow {
    /// `cache` serves the avatar, pictures and emotes of every item bound
    /// to this row.
    pub fn new(cache: &Rc<CoverCache>) -> Self {
        let row: Self = glib::Object::new();
        let imp = row.imp();
        *imp.cache.borrow_mut() = Some(Rc::clone(cache));
        imp.text.set_cache(cache);
        for line in &imp.preview_lines {
            line.set_cache(cache);
        }
        row
    }

    /// Clicks on @ / links (and timestamps when `time_links`) in the body
    /// and preview lines go to `handler`; they do not activate the row or
    /// open the thread. Call before binding (timestamps are read then).
    pub fn set_on_link(&self, handler: Option<LinkFn>, time_links: bool) {
        let imp = self.imp();
        for text in std::iter::once(&imp.text).chain(imp.preview_lines.iter()) {
            text.set_time_links(time_links);
            text.set_on_link(handler.clone());
        }
    }

    /// Background-open handler for playable video / PGC / live links in the
    /// body and preview lines (both middle-click and dynamic right-click menu
    /// item).
    pub fn set_on_link_bg(&self, handler: Option<OpenLinkBgFn>) {
        let imp = self.imp();
        *imp.on_link_bg.borrow_mut() = handler.clone();
        let middle = handler.map(|cb| crate::widgets::reply_text::MiddleLinkHandler {
            accepts: Rc::new(|link| crate::tab_open::spec_from_rich_link(link).is_some()),
            on_click: Rc::new(move |link: &crate::link_open::RichLink| {
                if let Some(spec) = crate::tab_open::spec_from_rich_link(link) {
                    cb(spec);
                }
            }) as LinkFn,
        });
        for text in std::iter::once(&imp.text).chain(imp.preview_lines.iter()) {
            text.set_on_link_middle(middle.clone());
        }
    }

    /// A preview line (`focus` = its rpid) or the preview block /「共 N 条
    /// 回复」(`focus` = 0) was clicked. Main rows only.
    pub fn connect_open_thread<F: Fn(&Self, u64) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("open-thread", false, move |values| {
            let row = values[0].get::<ReplyRow>().expect("row arg");
            let focus = values[1].get::<u64>().expect("focus arg");
            f(&row, focus);
            None
        })
    }

    /// The collapse toggle of a Node row (`rpid` of that node).
    pub fn connect_toggle<F: Fn(&Self, u64) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("toggle", false, move |values| {
            let row = values[0].get::<ReplyRow>().expect("row arg");
            let rpid = values[1].get::<u64>().expect("rpid arg");
            f(&row, rpid);
            None
        })
    }

    /// The「继续深入」entry row under a depth-3 node (`rpid` of that node).
    pub fn connect_focus_branch<F: Fn(&Self, u64) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("focus-branch", false, move |values| {
            let row = values[0].get::<ReplyRow>().expect("row arg");
            let rpid = values[1].get::<u64>().expect("rpid arg");
            f(&row, rpid);
            None
        })
    }

    /// A picture was clicked; `index` is into `bound_object().reply().pictures`.
    pub fn connect_pic_activated<F: Fn(&Self, u32) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("pic-activated", false, move |values| {
            let row = values[0].get::<ReplyRow>().expect("row arg");
            let index = values[1].get::<u32>().expect("index arg");
            f(&row, index);
            None
        })
    }

    /// Avatar or name clicked (author `mid`, `name`). Until a handler is
    /// connected those clicks are not claimed (they activate the item).
    #[allow(clippy::type_complexity)] // glib connect_local callback: Fn(&Self, i64, &str)
    pub fn connect_owner_activated<F: Fn(&Self, i64, &str) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        let imp = self.imp();
        imp.owner_hooked.set(true);
        imp.avatar.set_cursor_from_name(Some("pointer"));
        imp.name.set_cursor_from_name(Some("pointer"));
        self.connect_local("owner-activated", false, move |values| {
            let row = values[0].get::<ReplyRow>().expect("row arg");
            let mid = values[1].get::<i64>().expect("mid arg");
            let name = values[2].get::<&str>().expect("name arg");
            f(&row, mid, name);
            None
        })
    }

    /// A like / dislike /「回复」button or the「删除」menu item was used on
    /// the bound item.
    pub fn connect_action<F: Fn(&Self, RowAction) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("action", false, move |values| {
            let row = values[0].get::<ReplyRow>().expect("row arg");
            let code = values[1].get::<u32>().expect("action arg");
            if let Some(action) = RowAction::from_code(code) {
                f(&row, action);
            }
            None
        })
    }

    pub fn bound_object(&self) -> Option<ReplyObject> {
        self.imp().bound.borrow().clone()
    }

    /// Top of the shown collapse toggle in `target` coordinates; `None`
    /// when the row has no toggle or is not laid out under `target`.
    pub fn toggle_y(&self, target: &impl IsA<gtk4::Widget>) -> Option<f32> {
        let toggle = &self.imp().toggle;
        if !toggle.is_visible() || !toggle.is_mapped() {
            return None;
        }
        toggle
            .compute_point(target, &graphene::Point::zero())
            .map(|p| p.y())
    }

    /// Click the collapse toggle as the pointer would (diagnostic tests):
    /// a press focuses the button first only with `focus-on-click`.
    #[cfg(test)]
    pub fn click_toggle(&self) {
        let toggle = &self.imp().toggle;
        if toggle.gets_focus_on_click() {
            toggle.grab_focus();
        }
        toggle.emit_clicked();
    }

    #[cfg(test)]
    pub fn click_more(&self) {
        self.imp().more_btn.emit_clicked();
    }

    #[cfg(test)]
    pub fn more_label(&self) -> Option<String> {
        let btn = &self.imp().more_btn;
        btn.is_visible()
            .then(|| btn.label().map(|s| s.to_string()))
            .flatten()
    }

    #[cfg(test)]
    pub fn placeholder_height(&self) -> Option<f32> {
        let box_ = &self.imp().placeholder_box;
        box_.is_visible()
            .then(|| box_.compute_bounds(self).map(|b| b.height()))
            .flatten()
    }

    fn bound_rpid(&self) -> Option<u64> {
        let obj = self.bound_object()?;
        u64::try_from(obj.rpid()).ok()
    }

    pub fn bind(&self, item: &ReplyObject) {
        let imp = self.imp();
        self.disconnect_item();
        *imp.bound.borrow_mut() = Some(item.clone());
        let hook = |signal: &str, f: fn(&Self, &ReplyObject)| {
            let weak = self.downgrade();
            item.connect_unit(signal, move |obj| {
                if let Some(row) = weak.upgrade()
                    && row.bound_object().as_ref() == Some(obj)
                {
                    f(&row, obj);
                }
            })
        };
        let handlers = vec![
            hook("kind-changed", |row, obj| row.apply_kind(obj, false)),
            hook("reply-changed", Self::fill),
            hook("state-changed", Self::apply_state),
        ];
        *imp.handlers.borrow_mut() = handlers;
        self.fill(item);
    }

    /// Everything shown for `item` (bind, and again when its content is
    /// replaced or edited in place).
    fn fill(&self, item: &ReplyObject) {
        let imp = self.imp();
        let kind = item.kind();
        let node = matches!(kind, ReplyKind::Node { .. });
        self.apply_kind(item, true);
        if let ReplyKind::Slack { .. } = kind {
            *item.imp().slack_row.borrow_mut() = self.downgrade();
            return;
        }
        if matches!(kind, ReplyKind::More { .. }) {
            self.clear_content();
            self.remove_css_class(theme::REPLY_HIGHLIGHT);
            return;
        }
        self.apply_state(item);
        let placeholder = item.placeholder();
        imp.avatar.set_visible(placeholder.is_none());
        imp.name_row.set_visible(placeholder.is_none());
        imp.placeholder_box.set_visible(placeholder.is_some());
        imp.placeholder
            .set_label(placeholder.map_or("", placeholder_text));
        for button in [&imp.like_btn, &imp.dislike_btn, &imp.reply_btn] {
            button.set_visible(placeholder.is_none());
        }
        if placeholder.is_some() {
            // Only the connector lines, the toggle and the framed text in
            // the avatar slot stay (same left edge and height as the
            // avatar, so the geometry matches a real node).
            self.clear_content();
            imp.meta.set_visible(false);
            imp.top_tag.set_visible(false);
            imp.text.set_visible(false);
            imp.pics.set_visible(false);
            imp.preview.set_visible(false);
            self.queue_draw();
            return;
        }
        imp.text.set_visible(true);
        let reply = item.reply();

        // Name row.
        let author = &reply.author;
        match author.vip_color.as_deref() {
            Some(color) => {
                imp.name.set_markup(&format!(
                    "<span foreground=\"{color}\">{}</span>",
                    glib::markup_escape_text(&author.name)
                ));
            }
            None => {
                imp.name.set_text(&author.name);
            }
        }
        imp.level.set_level(author.level, author.is_senior_member);
        imp.level.set_visible(true);
        let upper = item.upper_mid();
        imp.up
            .set_visible(upper != 0 && u64::try_from(author.mid).ok() == Some(upper));
        let meta = meta_line(&reply, unix_now());
        imp.meta.set_visible(!meta.is_empty());
        imp.meta.set_label(&meta);

        // Body.
        imp.top_tag.set_visible(item.pinned() && !node);
        let main = kind == ReplyKind::Main;
        imp.text.set_max_lines(main.then_some(MAIN_MAX_LINES));
        imp.text.set_show_more(main);
        imp.text.set_spans(&reply.spans, &reply.text);

        let cache = imp.cache.borrow().clone();
        if reply.pictures.is_empty() {
            imp.pics.clear();
            imp.pics.set_visible(false);
        } else if let Some(cache) = &cache {
            imp.pics.set_pics(&reply.pictures, cache);
            imp.pics.set_visible(true);
        }

        imp.labels.set_label(&reply.labels.join("  "));

        // Preview block (Main only).
        let count = reply.reply_count as usize;
        let show_preview = main && count > 0;
        imp.preview.set_visible(show_preview);
        for (i, line) in imp.preview_lines.iter().enumerate() {
            match reply.preview.get(i).filter(|_| show_preview) {
                Some(p) => {
                    line.set_content(&preview_lead(reply.rpid, p), &p.spans, &p.text);
                    line.set_visible(true);
                }
                None => {
                    line.clear();
                    line.set_visible(false);
                }
            }
        }
        let shown = reply.preview.len().min(PREVIEW_LINES);
        imp.footer.set_visible(show_preview && shown < count);
        imp.footer_up.set_visible(reply.up_replied);
        imp.footer_count.set_label(&format!("共{count}条回复"));

        // Avatar. A refill of the same author (count / preview edited in
        // place) keeps the shown image instead of reloading it.
        let url = (!author.face.is_empty()).then(|| crate::cover_cache::avatar_url(&author.face));
        if url.is_some() && *imp.avatar_url.borrow() == url {
            self.queue_draw();
            return;
        }
        #[cfg(test)]
        AVATAR_LOADS.with(|l| l.borrow_mut().push(reply.rpid));
        imp.avatar.set_text(Some(&author.name));
        imp.avatar.set_custom_image(None::<&gdk::Paintable>);
        *imp.avatar_url.borrow_mut() = None;
        if let Some(url) = url
            && let Some(cache) = cache
        {
            *imp.avatar_url.borrow_mut() = Some(url.clone());
            let alive_weak = self.downgrade();
            let alive_guard = url.clone();
            let weak = self.downgrade();
            let guard = url.clone();
            cache.request_while(
                &url,
                move || {
                    alive_weak.upgrade().is_some_and(|row| {
                        row.imp().avatar_url.borrow().as_deref() == Some(alive_guard.as_str())
                    })
                },
                move |texture| {
                    if let Some(row) = weak.upgrade()
                        && row.imp().avatar_url.borrow().as_deref() == Some(guard.as_str())
                        && let Some(texture) = texture
                    {
                        crate::cover_cache::set_avatar_image(&row.imp().avatar, texture);
                    }
                },
            );
        }
        self.queue_draw();
    }

    /// The viewer's state on the item: vote highlight, like count, busy,
    /// logged out, highlight. Touches only these widgets' properties.
    fn apply_state(&self, item: &ReplyObject) {
        if matches!(
            item.kind(),
            ReplyKind::Slack { .. } | ReplyKind::More { .. }
        ) {
            self.remove_css_class(theme::REPLY_HIGHLIGHT);
            return;
        }
        let imp = self.imp();
        if item.highlight() {
            self.add_css_class(theme::REPLY_HIGHLIGHT);
        } else {
            self.remove_css_class(theme::REPLY_HIGHLIGHT);
        }
        let logged_in = item.viewer() != 0;
        let writable = item.write_allowed();
        imp.delete_action.set_enabled(writable && item.is_own());
        let action = item.action();
        let like = item.like();
        imp.like_count.set_visible(like > 0);
        imp.like_count
            .set_label(&crate::feed_model::format_views(like));
        let voted = [
            (
                &imp.like_btn,
                &imp.like_icon,
                action == ReplyAction::Liked,
                "点赞",
                "取消点赞",
            ),
            (
                &imp.dislike_btn,
                &imp.dislike_icon,
                action == ReplyAction::Disliked,
                "点踩",
                "取消点踩",
            ),
        ];
        for (button, icon, on, tip, undo) in voted {
            button.set_sensitive(writable && logged_in && !item.busy());
            if on {
                button.add_css_class(theme::INTERACT_DONE);
            } else {
                button.remove_css_class(theme::INTERACT_DONE);
            }
            icon.set_filled(on);
            let tip = match (writable, logged_in, on) {
                (false, _, _) => "评论当前仅支持查看",
                (true, false, _) => LOGGED_OUT_TIP,
                (true, true, false) => tip,
                (true, true, true) => undo,
            };
            button.set_tooltip_text(Some(tip));
        }
        imp.reply_btn.set_sensitive(writable && logged_in);
        imp.reply_btn.set_tooltip_text(Some(if !writable {
            "评论当前仅支持查看"
        } else if logged_in {
            "回复"
        } else {
            LOGGED_OUT_TIP
        }));
    }

    /// Clear the content widgets (unbind, placeholder).
    fn clear_content(&self) {
        let imp = self.imp();
        *imp.avatar_url.borrow_mut() = None;
        imp.avatar.set_custom_image(None::<&gdk::Paintable>);
        imp.avatar.set_text(None);
        imp.name.set_text("");
        imp.meta.set_label("");
        imp.labels.set_label("");
        imp.text.clear();
        imp.pics.clear();
        for line in &imp.preview_lines {
            line.clear();
        }
    }

    /// Everything that depends on the item's kind (geometry, connector
    /// state, toggle); run at bind (`fresh`) and again when the bound
    /// item's kind changes in place. An in-place change that keeps the
    /// [`LayoutKey`] (an ancestor's `rails` / `last` / `has_kids`, an
    /// expanded node's count) only redraws the connectors: no widget
    /// property is touched, nothing is re-measured or reloaded.
    fn apply_kind(&self, item: &ReplyObject, fresh: bool) {
        let imp = self.imp();
        let kind = item.kind();
        let prev = imp.kind.replace(kind);
        if !fresh && LayoutKey::of(prev) == LayoutKey::of(kind) {
            self.queue_draw();
            return;
        }
        let node = matches!(kind, ReplyKind::Node { .. });
        imp.separator.set(kind == ReplyKind::Main);
        if let ReplyKind::Slack { height } = kind {
            imp.content.set_visible(false);
            imp.more_btn.set_visible(false);
            self.set_size_request(-1, height);
            self.queue_draw();
            return;
        }
        if let ReplyKind::More { child_count, .. } = kind {
            imp.content.set_visible(false);
            imp.more_btn
                .set_label(&format!("继续深入（{child_count} 条回复）→"));
            imp.more_btn.set_visible(true);
            self.set_size_request(-1, -1);
            self.queue_draw();
            return;
        }
        imp.more_btn.set_visible(false);
        imp.content.set_visible(true);
        self.set_size_request(-1, -1);
        // Geometry per kind.
        // The avatar sits at (start, top) of `content` (valign Start), so
        // `guides` knows its exact position.
        let (pad, start, avatar, gap) = match kind {
            ReplyKind::Node { depth, .. } => (
                PAD_NODE,
                avatar_left(reply_model::visual_level(depth)),
                AVATAR_NODE,
                AVATAR_GAP_NODE,
            ),
            _ => (PAD_MAIN, PAD_MAIN.0, AVATAR_MAIN, AVATAR_GAP_MAIN),
        };
        imp.content.set_margin_start(start);
        imp.content.set_margin_top(pad.1);
        imp.content.set_margin_end(pad.2);
        imp.content.set_margin_bottom(pad.3);
        imp.content.set_spacing(if node { 4 } else { 10 });
        imp.head.set_spacing(gap);
        // The body starts under the avatar; everything but the action row
        // is indented to the text column.
        for part in [
            imp.top_tag.upcast_ref::<gtk4::Widget>(),
            imp.text.upcast_ref(),
            imp.pics.upcast_ref(),
            imp.preview.upcast_ref(),
        ] {
            part.set_margin_start(avatar + gap);
        }
        imp.avatar.set_size(avatar);
        imp.placeholder_box.set_height_request(avatar);

        // Toggle (Node < MAX_VISUAL_LEVEL with loaded descendants): on the node's own line.
        match kind {
            ReplyKind::Node {
                depth,
                child_count,
                collapsed,
                ..
            } if reply_model::visual_level(depth) < reply_model::MAX_VISUAL_LEVEL
                && child_count > 0 =>
            {
                let (start, end) = toggle_margins();
                imp.actions.set_margin_start(start);
                imp.toggle.set_margin_end(end);
                imp.toggle.set_state(collapsed, child_count);
                imp.toggle.set_visible(true);
            }
            _ => {
                imp.actions.set_margin_start(avatar + gap);
                imp.toggle.set_visible(false);
            }
        }
        // A placeholder's action row only carries its toggle.
        imp.actions
            .set_visible(item.placeholder().is_none() || imp.toggle.is_visible());

        self.queue_draw();
    }

    fn disconnect_item(&self) {
        let imp = self.imp();
        let handlers = std::mem::take(&mut *imp.handlers.borrow_mut());
        if let Some(obj) = imp.bound.borrow().as_ref() {
            for handler in handlers {
                obj.disconnect(handler);
            }
        }
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        self.disconnect_item();
        if let Some(obj) = imp.bound.borrow_mut().take() {
            *obj.imp().slack_row.borrow_mut() = glib::WeakRef::new();
        }
        self.clear_content();
        imp.placeholder.set_label("");
        imp.placeholder_box.set_visible(false);
        imp.avatar.set_visible(true);
        imp.more_btn.set_visible(false);
        *imp.pending_link_bg.borrow_mut() = None;
        imp.popover.popdown();
        imp.like_icon.set_filled(false);
        imp.dislike_icon.set_filled(false);
        self.remove_css_class(theme::REPLY_HIGHLIGHT);
    }

    /// Clicks on `widget` open the author's space; the press is claimed so
    /// the list item does not activate (only once a handler is connected).
    fn hook_owner(&self, widget: &gtk4::Widget) {
        let click = gtk4::GestureClick::new();
        {
            let weak = self.downgrade();
            click.connect_pressed(move |gesture, _, _, _| {
                if let Some(row) = weak.upgrade()
                    && row.imp().owner_hooked.get()
                    && row.owner().0 != 0
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                }
            });
        }
        {
            let weak = self.downgrade();
            click.connect_released(move |_, _, _, _| {
                let Some(row) = weak.upgrade() else {
                    return;
                };
                let (mid, name) = row.owner();
                if row.imp().owner_hooked.get() && mid != 0 && !name.is_empty() {
                    row.emit_by_name::<()>("owner-activated", &[&mid, &name]);
                }
            });
        }
        widget.add_controller(click);
    }

    fn owner(&self) -> (i64, String) {
        self.bound_object().map_or((0, String::new()), |o| {
            let a = &o.reply().author;
            (a.mid, a.name.clone())
        })
    }

    /// Preview lines open the thread focused on that reply; the rest of the
    /// block (gaps, footer) opens it unfocused. Claiming happens on release
    /// so `ReplyText` drag-selection (Target phase) can claim and cancel
    /// activation cleanly.
    fn hook_preview(&self) {
        let imp = self.imp();
        for (i, line) in imp.preview_lines.iter().enumerate() {
            let click = gtk4::GestureClick::new();
            // A press on a link belongs to the line's own link gesture.
            let weak_line = line.downgrade();
            click.connect_pressed(move |gesture, _, x, y| {
                if weak_line.upgrade().is_some_and(|l| l.has_link_at(x, y)) {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                }
            });
            let weak = self.downgrade();
            click.connect_released(move |gesture, _, _, _| {
                let Some(row) = weak.upgrade() else {
                    return;
                };
                let focus = row
                    .bound_object()
                    .and_then(|o| o.reply().preview.get(i).map(|p| p.rpid))
                    .and_then(|rpid| u64::try_from(rpid).ok());
                if let Some(focus) = focus {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    row.emit_by_name::<()>("open-thread", &[&focus]);
                }
            });
            line.add_controller(click);
        }
        let click = gtk4::GestureClick::new();
        let weak = self.downgrade();
        click.connect_released(move |gesture, _, _, _| {
            if let Some(row) = weak.upgrade()
                && row.bound_object().is_some()
            {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                row.emit_by_name::<()>("open-thread", &[&0u64]);
            }
        });
        imp.preview.add_controller(click);
    }

    fn selected_text(&self) -> Option<String> {
        let imp = self.imp();
        if let Some(text) = imp.text.selected_text() {
            return Some(text);
        }
        imp.preview_lines.iter().find_map(ReplyText::selected_text)
    }

    fn link_bg_at(&self, x: f64, y: f64) -> Option<TabSpec> {
        let imp = self.imp();
        if imp.on_link_bg.borrow().is_none() {
            return None;
        }
        let pt = graphene::Point::new(x as f32, y as f32);
        for text in std::iter::once(&imp.text).chain(imp.preview_lines.iter()) {
            if !text.is_visible() {
                continue;
            }
            if let Some(local) = self.compute_point(text, &pt)
                && let Some(link) = text.link_at_point(f64::from(local.x()), f64::from(local.y()))
                && let Some(spec) = crate::tab_open::spec_from_rich_link(&link)
            {
                return Some(spec);
            }
        }
        None
    }

    /// Right click / long press → optional「在后台新标签页打开」+「复制选中」/「复制评论」/「删除」.
    fn hook_menu(&self) {
        let group = gio::SimpleActionGroup::new();
        let open_link_bg = gio::SimpleAction::new("open-link-bg", None);
        {
            let weak = self.downgrade();
            open_link_bg.connect_activate(move |_, _| {
                let Some(row) = weak.upgrade() else {
                    return;
                };
                let spec = row.imp().pending_link_bg.borrow_mut().take();
                let cb = row.imp().on_link_bg.borrow().clone();
                if let (Some(spec), Some(cb)) = (spec, cb) {
                    cb(spec);
                }
            });
        }
        group.add_action(&open_link_bg);
        let copy_selection = &self.imp().copy_selection_action;
        copy_selection.set_enabled(false);
        {
            let weak = self.downgrade();
            copy_selection.connect_activate(move |_, _| {
                if let Some(row) = weak.upgrade()
                    && let Some(text) = row.selected_text()
                {
                    row.clipboard().set_text(&text);
                }
            });
        }
        group.add_action(copy_selection);
        let copy = gio::SimpleAction::new("copy", None);
        {
            let weak = self.downgrade();
            copy.connect_activate(move |_, _| {
                if let Some(row) = weak.upgrade()
                    && let Some(obj) = row.bound_object()
                {
                    row.clipboard().set_text(&obj.reply().text);
                }
            });
        }
        group.add_action(&copy);
        let delete = &self.imp().delete_action;
        delete.set_enabled(false);
        {
            let weak = self.downgrade();
            delete.connect_activate(move |_, _| {
                if let Some(row) = weak.upgrade()
                    && row
                        .bound_object()
                        .is_some_and(|o| o.write_allowed() && o.is_own())
                {
                    row.emit_by_name::<()>("action", &[&RowAction::Delete.code()]);
                }
            });
        }
        group.add_action(delete);
        self.insert_action_group("reply", Some(&group));

        let right = gtk4::GestureClick::new();
        right.set_button(gdk::BUTTON_SECONDARY);
        {
            let weak = self.downgrade();
            right.connect_pressed(move |gesture, _, x, y| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if let Some(row) = weak.upgrade() {
                    row.popup_menu(x, y);
                }
            });
        }
        self.add_controller(right);

        let long = gtk4::GestureLongPress::new();
        long.set_touch_only(true);
        {
            let weak = self.downgrade();
            long.connect_pressed(move |gesture, x, y| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if let Some(row) = weak.upgrade() {
                    row.popup_menu(x, y);
                }
            });
        }
        self.add_controller(long);
    }

    fn popup_menu(&self, x: f64, y: f64) {
        let Some(obj) = self.bound_object() else {
            return;
        };
        if obj.placeholder().is_some()
            || matches!(obj.kind(), ReplyKind::Slack { .. } | ReplyKind::More { .. })
        {
            return;
        }
        let imp = self.imp();
        let link_spec = self.link_bg_at(x, y);
        *imp.pending_link_bg.borrow_mut() = link_spec.clone();
        imp.menu_model.remove_all();
        if link_spec.is_some() {
            let link_section = gio::Menu::new();
            link_section.append(
                Some(crate::tab_open::LABEL_OPEN_BG),
                Some("reply.open-link-bg"),
            );
            imp.menu_model.append_section(None, &link_section);
        }
        imp.menu_model.append_section(None, &imp.copy_section);
        imp.menu_model.append_section(None, &imp.delete_section);
        imp.copy_selection_action
            .set_enabled(self.selected_text().is_some());
        imp.delete_action
            .set_enabled(obj.write_allowed() && obj.is_own());
        let popover = &imp.popover;
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.popup();
        // Mapping positions a hidden popover; an already shown one (a second
        // press before it closed) is re-placed at the new point here.
        popover.present();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(rpid: i64, root: u64, parent: u64, name: &str) -> bili_api::Reply {
        bili_api::Reply {
            rpid,
            root,
            parent,
            author: bili_api::ReplyAuthor {
                name: name.to_owned(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn node(depth: u8, last: bool, rails: u8, has_kids: bool) -> ReplyKind {
        ReplyKind::Node {
            depth,
            child_count: 0,
            collapsed: false,
            last,
            rails,
            has_kids,
        }
    }

    #[test]
    fn lines_sit_under_avatar_centres() {
        assert_eq!(line_x(0), PAD_MAIN.0 + AVATAR_MAIN / 2);
        for level in 1..=3 {
            assert_eq!(avatar_left(level), line_x(level - 1) + ELBOW);
            assert_eq!(line_x(level), avatar_left(level) + AVATAR_NODE / 2);
        }
        assert_eq!(SEP_START, 68.0);
        assert_eq!(
            [line_x(0), line_x(1), line_x(2), line_x(3)],
            [36, 61, 86, 111]
        );
        assert_eq!(
            [avatar_left(1), avatar_left(2), avatar_left(3)],
            [46, 71, 96]
        );
        // Level-3 body start stays narrow enough for the 320 px host
        // (dynamic detail's minimum width): text from x 134, 178 px wide.
        let body = avatar_left(3) + AVATAR_NODE + AVATAR_GAP_NODE;
        assert!(
            avatar_left(3) - PAD_MAIN.0 <= 90,
            "indent {}",
            avatar_left(3)
        );
        assert!(320 - body - PAD_NODE.2 >= 175, "body start {body}");
    }

    #[test]
    fn toggle_centres_on_the_node_line() {
        let (start, end) = toggle_margins();
        for level in 1..=3 {
            // `content` starts at the avatar left; the action row and the
            // toggle are laid out from there.
            let left = avatar_left(level) + start;
            // Centre (left + SIZE / 2) == guide centre (line_x - 0.5).
            assert_eq!(2 * left + reply_toggle::SIZE, 2 * line_x(level) - 1);
            // Card labels start at the body column, as without a toggle.
            assert_eq!(
                left + reply_toggle::SIZE + end + ACTION_SPACING,
                avatar_left(level) + AVATAR_NODE + AVATAR_GAP_NODE
            );
        }
        assert_eq!((start, end), (4, 9));
    }

    fn parent_node(collapsed: bool, has_kids: bool, depth: u8) -> ReplyKind {
        ReplyKind::Node {
            depth,
            child_count: 2,
            collapsed,
            last: true,
            rails: 0,
            has_kids,
        }
    }

    #[test]
    fn expanded_toggle_splits_own_line() {
        let own = line_x(1);
        let g = guides(parent_node(false, true, 1), 120, Some((70, 90)), None);
        assert_eq!(
            &g[1..],
            &[
                Guide::Line {
                    x: own,
                    y0: PAD_NODE.1 + AVATAR_NODE + GUIDE_GAP,
                    y1: 70
                },
                Guide::Line {
                    x: own,
                    y0: 90,
                    y1: 120
                },
            ]
        );
    }

    #[test]
    fn collapsed_toggle_keeps_half_line() {
        // Collapsed rows have no visible children (`has_kids` false).
        let g = guides(parent_node(true, false, 1), 120, Some((70, 90)), None);
        assert_eq!(
            &g[1..],
            &[Guide::Line {
                x: line_x(1),
                y0: PAD_NODE.1 + AVATAR_NODE + GUIDE_GAP,
                y1: 70
            }]
        );
    }

    #[test]
    fn level3_has_no_toggle_and_connects_straight_to_more() {
        assert_eq!(
            LayoutKey::of(parent_node(false, true, 3)),
            LayoutKey::Node {
                level: 3,
                toggle: None
            }
        );
        let g = guides(parent_node(false, true, 3), 120, Some((70, 90)), None);
        assert_eq!(
            g.last(),
            Some(&Guide::Line {
                x: line_x(3),
                y0: PAD_NODE.1 + AVATAR_NODE + GUIDE_GAP,
                y1: 120
            })
        );
        assert_eq!(g.len(), 2);
    }

    #[test]
    fn more_guides_layout_key_and_avatar_left() {
        assert_eq!(avatar_left(reply_model::MAX_VISUAL_LEVEL + 1), 121);
        assert_eq!(
            LayoutKey::of(ReplyKind::More {
                child_count: 3,
                rails: 0b101
            }),
            LayoutKey::of(ReplyKind::More {
                child_count: 3,
                rails: 0b010
            })
        );
        assert_ne!(
            LayoutKey::of(ReplyKind::More {
                child_count: 3,
                rails: 0
            }),
            LayoutKey::of(ReplyKind::More {
                child_count: 4,
                rails: 0
            })
        );
        let g = guides(
            ReplyKind::More {
                child_count: 2,
                rails: 0b101,
            },
            36,
            None,
            Some(18),
        );
        assert_eq!(
            g,
            vec![
                Guide::Line {
                    x: line_x(0),
                    y0: 0,
                    y1: 36,
                },
                Guide::Line {
                    x: line_x(2),
                    y0: 0,
                    y1: 36,
                },
                Guide::Elbow {
                    x: line_x(3),
                    y: 18,
                    x_end: 121,
                },
            ]
        );
        let g_all = guides(
            ReplyKind::More {
                child_count: 1,
                rails: 0b111,
            },
            40,
            None,
            None,
        );
        assert_eq!(
            g_all,
            vec![
                Guide::Line {
                    x: line_x(0),
                    y0: 0,
                    y1: 40,
                },
                Guide::Line {
                    x: line_x(1),
                    y0: 0,
                    y1: 40,
                },
                Guide::Line {
                    x: line_x(2),
                    y0: 0,
                    y1: 40,
                },
                Guide::Elbow {
                    x: line_x(3),
                    y: 20,
                    x_end: 121,
                },
            ]
        );
    }

    #[test]
    fn root_line_only_with_kids() {
        assert!(guides(ReplyKind::Main, 100, None, None).is_empty());
        assert!(guides(ReplyKind::Root { has_kids: false }, 100, None, None).is_empty());
        assert_eq!(
            guides(ReplyKind::Root { has_kids: true }, 100, None, None),
            vec![Guide::Line {
                x: line_x(0),
                y0: PAD_MAIN.1 + AVATAR_MAIN + GUIDE_GAP,
                y1: 100,
            }]
        );
    }

    #[test]
    fn node_elbow_continues_unless_last() {
        let elbow = Guide::Elbow {
            x: line_x(0),
            y: PAD_NODE.1 + AVATAR_NODE / 2,
            x_end: avatar_left(1),
        };
        assert_eq!(guides(node(1, true, 0, false), 80, None, None), vec![elbow]);
        assert_eq!(
            guides(node(1, false, 0, false), 80, None, None),
            vec![
                elbow,
                Guide::Line {
                    x: line_x(0),
                    y0: 0,
                    y1: 80
                }
            ]
        );
        // Own line under the avatar when children follow.
        assert_eq!(
            guides(node(1, true, 0, true), 80, None, None)[1],
            Guide::Line {
                x: line_x(1),
                y0: PAD_NODE.1 + AVATAR_NODE + GUIDE_GAP,
                y1: 80,
            }
        );
    }

    #[test]
    fn rails_and_clamped_depth() {
        // Depth 5 draws at level 3: elbow off the level-2 line, rails at 0, 1.
        let g = guides(node(5, true, 0b11, false), 60, None, None);
        assert_eq!(
            g,
            vec![
                Guide::Line {
                    x: line_x(0),
                    y0: 0,
                    y1: 60
                },
                Guide::Line {
                    x: line_x(1),
                    y0: 0,
                    y1: 60
                },
                Guide::Elbow {
                    x: line_x(2),
                    y: PAD_NODE.1 + AVATAR_NODE / 2,
                    x_end: avatar_left(3),
                },
            ]
        );
        // Rails above the parent level are ignored.
        assert_eq!(guides(node(1, true, 0b11, false), 60, None, None).len(), 1);
    }

    /// Diagnostic render (not acceptance) of the thread connector lines:
    /// root, A (expanded toggle), A→B, B→D (level 3 with a deeper kid:
    /// toggle, line stops there), D→E (depth 4, clamped), A→F, C, collapsed
    /// G with kids (capsule pushes its card label), in light and dark.
    /// Writes PNGs when `BILINUX_DIAG_DIR` is set.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn renders_thread_guides() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);

        const ROOT: u64 = 100;
        let text = |name: &str, body: &str| {
            let mut r = reply(0, ROOT, 0, name);
            r.text = body.to_owned();
            r.spans = vec![bili_api::ReplySpan::Text(body.to_owned())];
            r.ctime = unix_now() - 300;
            r.like = 12;
            r
        };
        let child = |rpid: u64, parent: u64, name: &str, body: &str| {
            let mut r = text(name, body);
            r.rpid = rpid as i64;
            r.parent = parent;
            r
        };
        let mut root = text(
            "楼主",
            "这是楼主的评论正文，写长一点让它换行，看看竖线从头像下方开始。",
        );
        root.rpid = ROOT as i64;
        let mut tree = reply_model::ReplyTree::new(ROOT as i64);
        tree.insert_page(vec![
            {
                let mut a = child(1, ROOT, "A", "A 直接回复楼主");
                a.labels = vec!["UP主觉得很赞".to_owned()];
                a
            },
            child(2, 1, "B", "回复 @A :B 回复 A"),
            child(3, 2, "D", "回复 @B :D 是第三层"),
            child(4, 3, "E", "回复 @D :E 第四层，停在第三层缩进"),
            child(5, 1, "F", "回复 @A :F 也回复 A，是 A 的最后一个子回复"),
            child(6, ROOT, "C", "C 直接回复楼主"),
            {
                let mut g = child(7, ROOT, "G", "G 有子回复但被收起");
                g.labels = vec!["UP主觉得很赞".to_owned()];
                g
            },
            child(8, 7, "H", "回复 @G :隐藏"),
            child(9, 8, "I", "回复 @H :也隐藏"),
        ]);
        tree.toggle(7);

        let column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let add = |reply: bili_api::Reply, kind: ReplyKind, highlight: bool| {
            let obj = ReplyObject::new(reply, kind, false, 0);
            obj.set_highlight(highlight);
            let row = ReplyRow::new(&cache);
            row.bind(&obj);
            let badge = &row.imp().level;
            assert_eq!(badge.measure(gtk4::Orientation::Vertical, -1).1, 11);
            assert_eq!(badge.valign(), gtk4::Align::Center);
            column.append(&row);
            row
        };
        let mut rows = vec![add(
            root,
            ReplyKind::Root {
                has_kids: tree.has_rows(),
            },
            false,
        )];
        for r in tree.rows() {
            let reply = tree.get(r.rpid).expect("row").clone();
            rows.push(add(reply, ReplyKind::node(&r), !r.more && r.rpid == 5));
        }

        let window = gtk4::Window::new();
        window.set_default_size(360, 900);
        window.set_child(Some(&column));
        window.present();
        let ctx = glib::MainContext::default();
        let pump = || {
            for _ in 0..200 {
                while ctx.iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        pump();
        assert!(rows.iter().all(|r| r.height() > 0));
        for row in &rows {
            let imp = row.imp();
            if !imp.level.is_mapped() {
                continue;
            }
            let badge = imp
                .level
                .compute_bounds(&imp.name_row)
                .expect("badge bounds");
            let name = imp.name.compute_bounds(&imp.name_row).expect("name bounds");
            assert_eq!(badge.height(), 11.);
            assert!(
                (badge.y() + badge.height() / 2. - name.y() - name.height() / 2.).abs() <= 1.,
                "badge and nickname must share their vertical centre"
            );
        }
        assert!(rows.iter().any(|r| {
            matches!(r.imp().kind.get(), ReplyKind::More { child_count: 1, .. })
                && r.imp().more_btn.is_visible()
        }));

        let dir = std::env::var_os("BILINUX_DIAG_DIR");
        let save = |name: &str| {
            let Some(dir) = dir.as_ref() else {
                return;
            };
            pump();
            let (w, h) = (window.width(), window.height());
            let paintable = gtk4::WidgetPaintable::new(Some(&window));
            let snap = gtk4::Snapshot::new();
            paintable.snapshot(&snap, f64::from(w), f64::from(h));
            let node = snap.to_node().expect("render node");
            let renderer = window.renderer().expect("renderer");
            let tex = renderer.render_texture(&node, None);
            let path = std::path::Path::new(dir).join(name);
            tex.save_to_png(&path).expect("png");
            eprintln!("wrote {}", path.display());
        };
        save("reply-tree-light.png");
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        save("reply-tree-dark.png");
        window.close();
    }

    /// Diagnostic (not acceptance): a placeholder node's framed box takes
    /// the avatar slot (left edge `avatar_left`, top `PAD_NODE.1`, height
    /// `AVATAR_NODE`, wider than its text plus padding); the parent elbow's
    /// run ends at the box's left edge at its vertical centre with no gap,
    /// and the own line starts `GUIDE_GAP` under its bottom. Rebinding the
    /// recycled row to a real reply brings the avatar back and drops the
    /// frame. Crops go to `BILINUX_DIAG_DIR` when set.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn placeholder_box_meets_elbow() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let kind = ReplyKind::Node {
            depth: 2,
            child_count: 0,
            collapsed: false,
            last: true,
            rails: 0b1,
            has_kids: true,
        };
        let obj = ReplyObject::new(reply(5, 100, 1, ""), kind, false, 0);
        obj.set_placeholder(Some(Placeholder::Deleted));
        let row = ReplyRow::new(&cache);
        row.bind(&obj);
        let column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        column.append(&row);
        let window = gtk4::Window::new();
        window.set_default_size(360, 200);
        window.set_child(Some(&column));
        window.present();
        let ctx = glib::MainContext::default();
        let pump = || {
            for _ in 0..100 {
                while ctx.iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        pump();
        let imp = row.imp();
        assert!(!imp.avatar.is_visible(), "avatar hidden");
        let b = imp
            .placeholder_box
            .compute_bounds(&row)
            .expect("box bounds");
        let text = imp.placeholder.compute_bounds(&row).expect("text bounds");
        let v = 2u8;
        assert_eq!(b.x(), avatar_left(v) as f32, "box left");
        assert_eq!(b.y(), PAD_NODE.1 as f32, "box top");
        assert_eq!(b.height(), AVATAR_NODE as f32, "box height");
        assert!(text.width() > 0.0);
        assert!(
            (b.width() - text.width() - 2.0 * PLACEHOLDER_PAD_X as f32).abs() < 0.5,
            "box fits text + padding: {} vs {}",
            b.width(),
            text.width()
        );

        let (rgba, w, h) = render_rgba(row.upcast_ref(), 1.0);
        let alpha = |x: i32, y: i32| rgba[(y as usize * w + x as usize) * 4 + 3];
        let left = avatar_left(v);
        let mid = PAD_NODE.1 + AVATAR_NODE / 2 - 1;
        // Elbow run up to the box's left edge, continuing into its outline.
        for x in left - 3..=left {
            assert!(alpha(x, mid) > 0, "no ink at ({x}, {mid})");
        }
        // Frame: left / right edges at mid height, top / bottom edges.
        let right = (b.x() + b.width()) as i32 - 1;
        let top = PAD_NODE.1;
        let bottom = PAD_NODE.1 + AVATAR_NODE - 1;
        let cx = left + b.width() as i32 / 2;
        for (x, y) in [(right, mid), (cx, top), (cx, bottom)] {
            assert!(alpha(x, y) > 0, "frame missing at ({x}, {y})");
        }
        // Own line from GUIDE_GAP under the box, not inside the gap.
        let own = line_x(v) - 1;
        let start = PAD_NODE.1 + AVATAR_NODE + GUIDE_GAP;
        assert_eq!(alpha(own, start - 1), 0, "gap above the own line");
        assert!(alpha(own, start + 1) > 0, "own line under the box");
        assert!(h > start as usize + 2);
        if let Some(dir) = std::env::var_os("BILINUX_DIAG_DIR") {
            let path = std::path::Path::new(&dir).join("reply-placeholder.png");
            save_crop(&rgba, w, (0, 0, w.min(240), h.min(60)), 4, &path);
        }

        // Recycled to a real reply: avatar back, no frame.
        row.unbind();
        let real = ReplyObject::new(reply(6, 100, 1, "R"), kind, false, 0);
        row.bind(&real);
        pump();
        assert!(imp.avatar.is_visible(), "avatar back");
        assert!(!imp.placeholder_box.is_visible(), "frame gone");

        // Recycled to a Root placeholder: box height becomes 40 px.
        row.unbind();
        let root_ph = ReplyObject::new(
            reply(100, 0, 0, ""),
            ReplyKind::Root { has_kids: true },
            false,
            0,
        );
        root_ph.set_placeholder(Some(Placeholder::Deleted));
        row.bind(&root_ph);
        pump();
        let rb = imp
            .placeholder_box
            .compute_bounds(&row)
            .expect("root placeholder bounds");
        assert_eq!(rb.height(), AVATAR_MAIN as f32, "root placeholder height");
        window.close();
    }

    /// `widget` rendered at `scale` on a transparent background:
    /// non-premultiplied RGBA bytes, width, height (device px).
    fn render_rgba(widget: &gtk4::Widget, scale: f32) -> (Vec<u8>, usize, usize) {
        let (w, h) = (widget.width() as f32, widget.height() as f32);
        let paintable = gtk4::WidgetPaintable::new(Some(widget));
        let snap = gtk4::Snapshot::new();
        snap.scale(scale, scale);
        paintable.snapshot(&snap, f64::from(w), f64::from(h));
        let node = snap.to_node().expect("render node");
        let renderer = widget
            .native()
            .and_then(|n| n.renderer())
            .expect("renderer");
        let (dw, dh) = ((w * scale).ceil(), (h * scale).ceil());
        let tex = renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, dw, dh)));
        let mut dl = gdk::TextureDownloader::new(&tex);
        dl.set_format(gdk::MemoryFormat::R8g8b8a8);
        let (bytes, stride) = dl.download_bytes();
        let (tw, th) = (tex.width() as usize, tex.height() as usize);
        let mut out = Vec::with_capacity(tw * th * 4);
        for y in 0..th {
            out.extend_from_slice(&bytes[y * stride..y * stride + tw * 4]);
        }
        (out, tw, th)
    }

    /// Alpha-weighted centroid (device px) of the pixels `keep` accepts
    /// (called with pixel centres).
    fn centroid(
        rgba: &[u8],
        w: usize,
        h: usize,
        keep: impl Fn(f32, f32) -> bool,
    ) -> (f32, f32, f32) {
        let (mut sx, mut sy, mut sa) = (0.0f64, 0.0f64, 0.0f64);
        for y in 0..h {
            for x in 0..w {
                let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                if !keep(px, py) {
                    continue;
                }
                let a = f64::from(rgba[(y * w + x) * 4 + 3]);
                sx += a * f64::from(px);
                sy += a * f64::from(py);
                sa += a;
            }
        }
        assert!(sa > 0.0, "no ink");
        ((sx / sa) as f32, (sy / sa) as f32, sa as f32)
    }

    /// Nearest-neighbour ×`zoom` crop of `rgba` over white, saved as PNG.
    fn save_crop(
        rgba: &[u8],
        w: usize,
        rect: (usize, usize, usize, usize),
        zoom: usize,
        path: &std::path::Path,
    ) {
        let (x0, y0, cw, ch) = rect;
        let (ow, oh) = (cw * zoom, ch * zoom);
        let mut out = vec![0u8; ow * oh * 3];
        for oy in 0..oh {
            for ox in 0..ow {
                let (x, y) = (x0 + ox / zoom, y0 + oy / zoom);
                let p = &rgba[(y * w + x) * 4..(y * w + x) * 4 + 4];
                let a = f32::from(p[3]) / 255.0;
                for c in 0..3 {
                    let v = f32::from(p[c]) * a + 255.0 * (1.0 - a);
                    out[(oy * ow + ox) * 3 + c] = v.round() as u8;
                }
            }
        }
        let bytes = glib::Bytes::from_owned(out);
        let tex = gdk::MemoryTexture::new(
            ow as i32,
            oh as i32,
            gdk::MemoryFormat::R8g8b8,
            &bytes,
            ow * 3,
        );
        tex.save_to_png(path).expect("png");
        eprintln!("wrote {}", path.display());
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn selection_menu_action_and_unbind_cleanup() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);

        let mut main = reply(10, 0, 0, "楼主");
        main.text = "主评论正文测试".into();
        main.spans = vec![bili_api::ReplySpan::Text(main.text.clone())];
        main.reply_count = 1;
        let mut p = reply(11, 10, 10, "路人");
        p.text = "预览回复正文".into();
        p.spans = vec![bili_api::ReplySpan::Text(p.text.clone())];
        main.preview = vec![p];

        let obj = ReplyObject::new(main, ReplyKind::Main, false, 0);
        let row = ReplyRow::new(&cache);
        row.bind(&obj);

        let window = gtk4::Window::new();
        window.set_default_size(400, 300);
        window.set_child(Some(&row));
        window.present();
        let ctx = glib::MainContext::default();
        for _ in 0..80 {
            while ctx.iteration(false) {}
            if row.width() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // No selection -> copy-selection action disabled.
        row.popup_menu(20.0, 20.0);
        assert!(!row.imp().copy_selection_action.is_enabled());
        row.imp().popover.popdown();

        // Body selection -> copy-selection enabled and returns selected slice.
        row.imp().text.select_range_for_test(0, "主评论".len());
        row.popup_menu(20.0, 20.0);
        assert!(row.imp().copy_selection_action.is_enabled());
        assert_eq!(row.selected_text().as_deref(), Some("主评论"));
        row.imp().popover.popdown();

        // Preview line selection -> replaces body selection (global unique) and
        // still enables copy-selection on the row menu.
        let preview_line = &row.imp().preview_lines[0];
        preview_line.select_range_for_test(0, "路人: ".len());
        assert!(!row.imp().text.has_selection());
        row.popup_menu(20.0, 20.0);
        assert!(row.imp().copy_selection_action.is_enabled());
        assert_eq!(row.selected_text().as_deref(), Some("路人: "));
        row.imp().popover.popdown();

        // Unbind clears selection on both body and preview lines.
        row.unbind();
        assert!(!row.imp().text.has_selection());
        assert!(!preview_line.has_selection());

        // Dynamic top menu section when right-clicking a playable video/PGC/live
        // link vs omitting it on normal text (while keeping copy/delete sections).
        let bg_hits: Rc<RefCell<Vec<crate::player_tabs::TabKey>>> = Rc::default();
        {
            let bg_hits = Rc::clone(&bg_hits);
            row.set_on_link_bg(Some(Rc::new(move |spec| {
                bg_hits.borrow_mut().push(spec.key);
            })));
        }
        let mut with_link = reply(12, 0, 0, "楼主");
        with_link.text = "BV1GJ411x7h7 普通正文".into();
        with_link.spans = vec![
            bili_api::ReplySpan::Link {
                text: "BV1GJ411x7h7".into(),
                target: Some(bili_api::RichTarget::Url(
                    "https://www.bilibili.com/video/BV1GJ411x7h7".into(),
                )),
            },
            bili_api::ReplySpan::Text(" 普通正文".into()),
        ];
        with_link.reply_count = 1;
        let mut preview_link = reply(13, 12, 12, "路人");
        preview_link.text = "ss42290 番剧链接".into();
        preview_link.spans = vec![
            bili_api::ReplySpan::Link {
                text: "ss42290".into(),
                target: Some(bili_api::RichTarget::Url(
                    "https://www.bilibili.com/bangumi/play/ss42290".into(),
                )),
            },
            bili_api::ReplySpan::Text(" 番剧链接".into()),
        ];
        with_link.preview = vec![preview_link];
        row.bind(&ReplyObject::new(with_link, ReplyKind::Main, false, 0));
        for _ in 0..40 {
            while ctx.iteration(false) {}
            if row.imp().text.width() > 0 && row.imp().preview_lines[0].width() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let link_pt = row
            .imp()
            .text
            .compute_point(
                &row,
                &graphene::Point::new(8.0, row.imp().text.height() as f32 / 2.0),
            )
            .expect("link point in row");
        row.popup_menu(f64::from(link_pt.x()), f64::from(link_pt.y()));
        assert_eq!(
            row.imp().menu_model.n_items(),
            3,
            "playable link hit prepends background-open section before copy + delete"
        );
        row.activate_action("reply.open-link-bg", None)
            .expect("open-link-bg action");
        assert_eq!(
            *bg_hits.borrow(),
            vec![crate::player_tabs::TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 0
            }]
        );
        row.imp().popover.popdown();

        // Preview-line playable link coordinate mapping also prepends background-open section.
        let pv_text = &row.imp().preview_lines[0];
        let mut pv_link_x = None;
        let pv_y = f64::from(pv_text.height()) / 2.0;
        let mut probe_x = 4.0;
        while probe_x < f64::from(pv_text.width()) {
            if let Some(link) = pv_text.link_at_point(probe_x, pv_y)
                && crate::tab_open::spec_from_rich_link(&link).is_some()
            {
                pv_link_x = Some(probe_x);
                break;
            }
            probe_x += 4.0;
        }
        let pv_link_x = pv_link_x.expect("preview line must expose playable link hit");
        let pv_pt = pv_text
            .compute_point(&row, &graphene::Point::new(pv_link_x as f32, pv_y as f32))
            .expect("preview link point in row");
        row.popup_menu(f64::from(pv_pt.x()), f64::from(pv_pt.y()));
        assert_eq!(
            row.imp().menu_model.n_items(),
            3,
            "playable preview link hit prepends background-open section"
        );
        row.activate_action("reply.open-link-bg", None)
            .expect("preview open-link-bg action");
        assert_eq!(
            bg_hits.borrow().last(),
            Some(&crate::player_tabs::TabKey::Pgc {
                season_id: 42290,
                ep_id: 0
            })
        );
        row.imp().popover.popdown();

        // Right-clicking outside the link keeps the original 2 sections (copy + delete).
        row.popup_menu(4.0, 4.0);
        assert_eq!(
            row.imp().menu_model.n_items(),
            2,
            "non-link hit must omit background-open section"
        );
        row.imp().popover.popdown();
        let weak_row = row.downgrade();
        row.unbind();
        for _ in 0..10 {
            while ctx.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        window.set_child(None::<&gtk4::Widget>);
        drop(row);
        window.close();
        for _ in 0..20 {
            while ctx.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            weak_row.upgrade().is_none(),
            "ReplyRow must drop cleanly with zero cycles"
        );

        // Real X11 pointer-event check inside a GtkListView (single_click_activate):
        // dragging on a preview line selects text without emitting open-thread or
        // list activate; clicking without drag emits open-thread(11) once and
        // does not activate the list item.
        if std::process::Command::new("xdotool")
            .arg("--version")
            .output()
            .is_ok()
        {
            let mut m = reply(10, 0, 0, "楼主");
            m.text = "主评论正文很长一段用来测试真实鼠标拖选".into();
            m.spans = vec![bili_api::ReplySpan::Text(m.text.clone())];
            m.reply_count = 1;
            let mut pv = reply(11, 10, 10, "路人");
            pv.text = "预览回复测试拖选与单击".into();
            pv.spans = vec![bili_api::ReplySpan::Text(pv.text.clone())];
            m.preview = vec![pv];

            let store = gio::ListStore::new::<ReplyObject>();
            store.append(&ReplyObject::new(m, ReplyKind::Main, false, 0));
            let sel_model = gtk4::NoSelection::new(Some(store));
            let factory = gtk4::SignalListItemFactory::new();
            let open_events: Rc<RefCell<Vec<u64>>> = Rc::new(RefCell::new(Vec::new()));
            let row_slot: Rc<RefCell<Option<ReplyRow>>> = Rc::new(RefCell::new(None));
            {
                let cache = Rc::clone(&cache);
                let open_events = Rc::clone(&open_events);
                let row_slot = Rc::clone(&row_slot);
                factory.connect_setup(move |_, item| {
                    let li = item.downcast_ref::<gtk4::ListItem>().expect("list item");
                    let r = ReplyRow::new(&cache);
                    let oe = Rc::clone(&open_events);
                    r.connect_open_thread(move |_, focus| oe.borrow_mut().push(focus));
                    *row_slot.borrow_mut() = Some(r.clone());
                    li.set_child(Some(&r));
                });
            }
            factory.connect_bind(|_, item| {
                let li = item.downcast_ref::<gtk4::ListItem>().expect("list item");
                let obj = li.item().and_downcast::<ReplyObject>().expect("obj");
                let r = li.child().and_downcast::<ReplyRow>().expect("row");
                r.bind(&obj);
            });
            let list = gtk4::ListView::new(Some(sel_model), Some(factory));
            list.set_single_click_activate(true);
            let list_activates = Rc::new(Cell::new(0u32));
            {
                let la = Rc::clone(&list_activates);
                list.connect_activate(move |_, _| la.set(la.get() + 1));
            }
            let win = gtk4::Window::new();
            win.set_decorated(false);
            win.set_default_size(400, 300);
            win.set_child(Some(&list));
            win.present();
            let pump_ms = |ms: u64| {
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
                while std::time::Instant::now() < deadline {
                    while ctx.iteration(false) {}
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            };
            pump_ms(200);
            let r = row_slot.borrow().clone().expect("bound row");
            let line = &r.imp().preview_lines[0];
            let pt = line
                .compute_point(&win, &graphene::Point::new(8.0, line.height() as f32 / 2.0))
                .expect("preview point");
            let (x0, y0) = (pt.x().round() as i32, pt.y().round() as i32);
            let x1 = x0 + 90;

            let xdo = |args: &[&str]| {
                let st = std::process::Command::new("xdotool")
                    .args(args)
                    .status()
                    .expect("xdotool");
                assert!(st.success(), "xdotool {args:?} failed");
                pump_ms(80);
            };

            // 1. Drag across preview line -> selects text, 0 open-thread, 0 activate.
            xdo(&["mousemove", &x0.to_string(), &y0.to_string()]);
            xdo(&["mousedown", "1"]);
            xdo(&["mousemove", &((x0 + x1) / 2).to_string(), &y0.to_string()]);
            xdo(&["mousemove", &x1.to_string(), &y0.to_string()]);
            xdo(&["mouseup", "1"]);
            assert!(
                line.has_selection(),
                "real X11 drag must select preview text"
            );
            assert_eq!(
                *open_events.borrow(),
                Vec::<u64>::new(),
                "drag must not open thread"
            );
            assert_eq!(list_activates.get(), 0, "drag must not activate ListView");

            // 2. Single click while selected -> clears selection, 0 open-thread, 0 activate.
            xdo(&["mousemove", &x0.to_string(), &y0.to_string()]);
            xdo(&["mousedown", "1"]);
            xdo(&["mouseup", "1"]);
            assert!(!line.has_selection(), "single click must clear selection");
            assert_eq!(
                *open_events.borrow(),
                Vec::<u64>::new(),
                "clearing click must not open thread"
            );
            assert_eq!(
                list_activates.get(),
                0,
                "clearing click must not activate ListView"
            );

            // 3. Single click with no selection -> emits open-thread(11) ONCE, 0 activate.
            pump_ms(500);
            xdo(&["mousemove", &x0.to_string(), &y0.to_string()]);
            xdo(&["mousedown", "1"]);
            xdo(&["mouseup", "1"]);
            assert_eq!(
                *open_events.borrow(),
                vec![11],
                "click must emit open-thread(11) once"
            );
            assert_eq!(
                list_activates.get(),
                0,
                "preview click must not bubble to ListView activate"
            );

            // 4. Drag on main body -> selects text, 0 ListView activate; then
            //    clearing click -> 0 activate; then fresh click -> 1 activate.
            let body = &r.imp().text;
            let bpt = body
                .compute_point(&win, &graphene::Point::new(8.0, body.height() as f32 / 2.0))
                .expect("body point");
            let (bx0, by0) = (bpt.x().round() as i32, bpt.y().round() as i32);
            let bx1 = bx0 + 90;
            xdo(&["mousemove", &bx0.to_string(), &by0.to_string()]);
            xdo(&["mousedown", "1"]);
            xdo(&[
                "mousemove",
                &((bx0 + bx1) / 2).to_string(),
                &by0.to_string(),
            ]);
            xdo(&["mousemove", &bx1.to_string(), &by0.to_string()]);
            xdo(&["mouseup", "1"]);
            assert!(body.has_selection(), "real X11 drag must select body text");
            assert_eq!(
                list_activates.get(),
                0,
                "body drag must not activate ListView"
            );

            xdo(&["mousemove", &bx0.to_string(), &by0.to_string()]);
            xdo(&["mousedown", "1"]);
            xdo(&["mouseup", "1"]);
            assert!(!body.has_selection(), "click must clear body selection");
            assert_eq!(
                list_activates.get(),
                0,
                "clearing click must not activate ListView"
            );

            pump_ms(500);
            xdo(&["mousemove", &bx0.to_string(), &by0.to_string()]);
            xdo(&["mousedown", "1"]);
            xdo(&["mouseup", "1"]);
            assert_eq!(
                list_activates.get(),
                1,
                "plain body click without selection must activate ListView"
            );

            win.close();
        }
    }

    /// Diagnostic (not acceptance) for the 4th acceptance's「+/− not
    /// centred」: at scales 1, 1.5 and 2 the glyph's centroid equals the
    /// circle's, both equal the guide line's x, the capsule's plus sits on
    /// the same x and its circle's y; at 1 and 2 the expanded toggle is
    /// mirror-symmetric pixel for pixel. Zoom crops go to
    /// `BILINUX_DIAG_DIR` when set.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn toggle_glyph_centred_at_scales() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let mk = |collapsed: bool| {
            let mut r = reply(1, 100, 100, "A");
            r.text = "有子回复的节点".to_owned();
            r.spans = vec![bili_api::ReplySpan::Text(r.text.clone())];
            r.labels = vec!["UP主觉得很赞".to_owned()];
            let kind = ReplyKind::Node {
                depth: 1,
                child_count: 3,
                collapsed,
                last: false,
                rails: 0,
                has_kids: !collapsed,
            };
            let row = ReplyRow::new(&cache);
            row.bind(&ReplyObject::new(r, kind, false, 0));
            column.append(&row);
            row
        };
        let expanded = mk(false);
        let collapsed = mk(true);
        let window = gtk4::Window::new();
        window.set_default_size(360, 300);
        window.set_child(Some(&column));
        window.present();
        let ctx = glib::MainContext::default();
        for _ in 0..100 {
            while ctx.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let dir = std::env::var_os("BILINUX_DIAG_DIR");
        for (row, name) in [(&expanded, "expanded"), (&collapsed, "collapsed")] {
            let toggle = &row.imp().toggle;
            let b = toggle.compute_bounds(row).expect("toggle bounds");
            assert_eq!(
                b.height(),
                reply_toggle::SIZE as f32,
                "{name} toggle height"
            );
            if name == "expanded" {
                assert_eq!(b.width(), reply_toggle::SIZE as f32, "toggle width");
            }
            // Nominal centre is the guide centre (line_x - 0.5).
            assert_eq!(
                b.x() + b.height() / 2.0,
                line_x(1) as f32 - 0.5,
                "{name} centre x"
            );
            for scale in [1.0f32, 1.5, 2.0] {
                let (rgba, w, h) = render_rgba(row.upcast_ref(), scale);
                let (cx, cy, r) = (
                    (b.x() + b.height() / 2.0) * scale,
                    (b.y() + b.height() / 2.0) * scale,
                    b.height() / 2.0 * scale,
                );
                let (top, bottom) = (b.y() * scale, (b.y() + b.height()) * scale);
                let dist = |x: f32, y: f32| ((x - cx).powi(2) + (y - cy).powi(2)).sqrt();
                let glyph = centroid(&rgba, w, h, |x, y| dist(x, y) < r - 2.5 * scale);
                let line = centroid(&rgba, w, h, |x, y| {
                    (x - cx).abs() < 3.0 * scale && y > top - 5.0 * scale && y < top - 1.0 * scale
                });
                let ring = centroid(&rgba, w, h, |x, y| {
                    let d = dist(x, y);
                    d >= r - 2.5 * scale
                        && d <= r + 0.5 * scale
                        && y > top
                        && y < bottom
                        && (name == "expanded" || x < cx)
                });
                // The circle's y without the column the guide lines run in.
                let ring_y = centroid(&rgba, w, h, |x, y| {
                    let d = dist(x, y);
                    d >= r - 2.5 * scale
                        && d <= r + 0.5 * scale
                        && (x - cx).abs() > 2.0 * scale
                        && (name == "expanded" || x < cx)
                })
                .1;
                let ring = (ring.0, ring_y, ring.2);
                eprintln!(
                    "{name} @{scale}: centre ({cx}, {cy}) glyph ({:.3}, {:.3}) ring ({:.3}, {:.3}) line x {:.3}",
                    glyph.0, glyph.1, ring.0, ring.1, line.0
                );
                // Exact at 1 and 2; at 1.5 nothing is pixel-aligned and the
                // rasteriser's coverage rounding moves centroids a little.
                let tol = if scale == 1.5 { 0.3 } else { 0.05 };
                assert!(
                    (glyph.0 - line.0).abs() < tol,
                    "{name} @{scale}: glyph x vs line x"
                );
                assert!(
                    (glyph.1 - ring.1).abs() < tol,
                    "{name} @{scale}: glyph y vs circle y"
                );
                assert!(
                    (glyph.1 - cy).abs() < tol,
                    "{name} @{scale}: glyph y vs allocation centre"
                );
                assert!(
                    (glyph.0 - cx).abs() < tol,
                    "{name} @{scale}: glyph x vs allocation centre"
                );
                if name == "expanded" {
                    assert!(
                        (glyph.0 - ring.0).abs() < tol,
                        "@{scale}: glyph x vs circle x"
                    );
                }
                if name == "expanded" && scale != 1.5 {
                    // Pixel mirror symmetry inside the toggle box.
                    let (x0, y0) = ((b.x() * scale) as usize, (b.y() * scale) as usize);
                    let n = (b.height() * scale) as usize;
                    let a = |x: usize, y: usize| i32::from(rgba[(y * w + x) * 4 + 3]);
                    let mut worst = 0;
                    for y in 0..n {
                        for x in 0..n {
                            worst = worst
                                .max((a(x0 + x, y0 + y) - a(x0 + n - 1 - x, y0 + y)).abs())
                                .max((a(x0 + x, y0 + y) - a(x0 + x, y0 + n - 1 - y)).abs());
                        }
                    }
                    assert!(worst <= 2, "@{scale}: mirror asymmetry {worst}");
                }
                if let Some(dir) = dir.as_ref() {
                    let pad = 6.0 * scale;
                    let x0 = (b.x() * scale - pad).max(0.0) as usize;
                    let y0 = (top - pad).max(0.0) as usize;
                    let cw = (((b.width().min(60.0)) * scale + 2.0 * pad) as usize).min(w - x0);
                    let ch = ((b.height() * scale + 2.0 * pad) as usize).min(h - y0);
                    let path =
                        std::path::Path::new(dir).join(format!("toggle-{name}-x{scale}.png"));
                    save_crop(&rgba, w, (x0, y0, cw, ch), (16.0 / scale) as usize, &path);
                }
            }
        }
        window.close();
    }

    #[test]
    fn preview_lead_colon_only_for_direct_replies() {
        assert_eq!(preview_lead(10, &reply(11, 10, 10, "甲")), "甲: ");
        assert_eq!(preview_lead(10, &reply(12, 10, 11, "乙")), "乙 ");
        assert_eq!(preview_lead(10, &reply(13, 0, 0, "丙")), "丙: ");
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn vote_state_toggles_stat_icon_filled() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let obj = ReplyObject::new(reply(1, 0, 0, "甲"), ReplyKind::Main, false, 0);
        obj.set_viewer(42);
        let row = ReplyRow::new(&cache);
        row.bind(&obj);
        let imp = row.imp();
        assert!(imp.like_btn.has_css_class(theme::INTERACT_BTN));
        assert!(imp.dislike_btn.has_css_class(theme::INTERACT_BTN));
        assert!(!imp.like_icon.filled());
        assert!(!imp.dislike_icon.filled());

        obj.set_vote(ReplyAction::Liked, 1);
        assert!(imp.like_icon.filled());
        assert!(!imp.dislike_icon.filled());

        obj.set_vote(ReplyAction::Disliked, 0);
        assert!(!imp.like_icon.filled());
        assert!(imp.dislike_icon.filled());

        row.unbind();
        assert!(!imp.like_icon.filled());
        assert!(!imp.dislike_icon.filled());
    }

    #[test]
    fn meta_joins_time_and_location() {
        let mut r = reply(1, 0, 0, "x");
        r.ctime = 1_000;
        assert_eq!(meta_line(&r, 1_010), "刚刚");
        r.location = Some("IP属地：上海".to_owned());
        assert_eq!(meta_line(&r, 1_010), "刚刚 • IP属地：上海");
        r.ctime = 0;
        assert_eq!(meta_line(&r, 1_010), "IP属地：上海");
    }

    #[test]
    fn row_action_codes_round_trip() {
        for action in RowAction::ALL {
            assert_eq!(RowAction::from_code(action.code()), Some(action));
        }
        assert_eq!(RowAction::from_code(99), None);
        assert_eq!(placeholder_text(Placeholder::Deleted), "该评论已删除");
        assert_eq!(placeholder_text(Placeholder::Missing), "该评论不可见");
    }

    #[test]
    fn object_state_signals_and_ownership() {
        let mut r = reply(5, 0, 0, "我");
        r.author.mid = 42;
        r.like = 3;
        r.action = ReplyAction::Liked;
        let obj = ReplyObject::new(r, ReplyKind::Main, false, 0);
        assert_eq!((obj.action(), obj.like()), (ReplyAction::Liked, 3));
        let states = Rc::new(Cell::new(0));
        let contents = Rc::new(Cell::new(0));
        {
            let n = Rc::clone(&states);
            obj.connect_unit("state-changed", move |_| n.set(n.get() + 1));
            let n = Rc::clone(&contents);
            obj.connect_unit("reply-changed", move |_| n.set(n.get() + 1));
        }
        obj.set_vote(ReplyAction::Liked, 3);
        obj.set_busy(false);
        assert_eq!(states.get(), 0, "unchanged values emit nothing");
        obj.set_vote(ReplyAction::None, 2);
        obj.set_busy(true);
        obj.set_highlight(true);
        assert_eq!(states.get(), 3);
        // Ownership needs a viewer and a real (non-placeholder) reply.
        assert!(!obj.is_own(), "logged out");
        obj.set_viewer(7);
        assert!(!obj.is_own(), "someone else's");
        obj.set_viewer(42);
        assert!(obj.is_own());
        // Editing keeps the vote; replacing restarts it from the reply.
        obj.update_reply(|r| r.reply_count += 1);
        assert_eq!((obj.reply().reply_count, obj.like()), (1, 2));
        obj.replace_content(reply(5, 0, 0, ""), Some(Placeholder::Deleted));
        assert_eq!(contents.get(), 2);
        assert_eq!((obj.action(), obj.like()), (ReplyAction::None, 0));
        assert!(!obj.is_own(), "a placeholder is nobody's");
    }
}

#[cfg(test)]
mod capability_tests {
    use super::*;
    #[test]
    fn pgc_readonly_row_retains_real_viewer_and_ownership() {
        let obj = ReplyObject::new(
            bili_api::Reply {
                author: bili_api::ReplyAuthor {
                    mid: 2222,
                    ..Default::default()
                },
                ..Default::default()
            },
            ReplyKind::Main,
            false,
            0,
        );
        obj.set_viewer(2222);
        assert!(obj.is_own() && obj.write_allowed());
        let signals = Rc::new(Cell::new(0));
        let s = signals.clone();
        obj.connect_local("state-changed", false, move |_| {
            s.set(s.get() + 1);
            None
        });
        obj.set_write_allowed(false);
        assert_eq!(obj.viewer(), 2222);
        assert!(obj.is_own());
        assert!(!obj.write_allowed());
        assert_eq!(signals.get(), 1);
        obj.set_write_allowed(false);
        assert_eq!(signals.get(), 1);
        obj.set_write_allowed(true);
        assert!(obj.write_allowed());
        assert_eq!(signals.get(), 2);
    }
}
