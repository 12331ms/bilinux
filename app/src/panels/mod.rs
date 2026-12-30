//! Detail-page and live-page panels. One module per panel; constructed by
//! `layout_build` through a real factory. Not in the tree means not
//! constructed. Live panels (`live_*`) do not use [`Panel`] (its
//! `on_video_changed` is VOD only).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::vod::VodContent;
use bili_api::{Client, Preference, VideoInfo};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::interact::Interactions;
use crate::link_open::LinkRouter;
use crate::play_queue::PlayQueue;
use crate::subscribe_button::OnSubscriptionChanged;

pub mod comments;
pub mod intro;
pub mod live_chat;
pub mod live_info;
pub mod mock;
pub mod parts;
pub(crate) mod read_job;
pub mod related;

/// Current archive plus the callbacks panels use to switch playback or
/// open a space. `generation` is bumped on every switch; late responses
/// compare against it and drop.
pub struct DetailCtx {
    pub generation: Cell<u32>,
    pub content: RefCell<VodContent>,
    pub media_dimensions: Rc<dyn Fn() -> Option<(u32, u32)>>,
    pub playback_status: Rc<dyn Fn() -> String>,
    pub park_focus: Rc<dyn Fn()>,
    pub current_cid: Cell<u64>,
    pub client: Client,
    pub cache: Rc<CoverCache>,
    pub toasts: adw::ToastOverlay,
    pub pref: Preference,
    pub open_space: Rc<dyn Fn(i64, String)>,
    /// Keyword search in the search destination (tag click). The detail
    /// page stays pushed.
    pub open_search: Rc<dyn Fn(String)>,
    /// Current playback position in seconds (mpv `time-pos`), `None` when
    /// unknown or the player is gone.
    pub position: Rc<dyn Fn() -> Option<f64>>,
    pub switch: RefCell<Option<SwitchFn>>,
    /// Absolute seek on this page's player (comment timestamps); set by the
    /// detail page once it exists (weak on the page).
    pub seek: RefCell<Option<SeekFn>>,
    /// Comment @ / links that leave the player page.
    pub router: Rc<LinkRouter>,
    /// Like / coin / favourite state of the current archive. Lives here,
    /// not in the intro panel, so shortcuts work without that panel.
    pub interactions: Rc<Interactions>,
    /// 「播放全部」 queue (`None`: a single video was opened). The detail
    /// page owns its `pos`; panels only read it.
    pub queue: RefCell<Option<PlayQueue>>,
    /// Jump to queue item `index`; set by the detail page (weak on it).
    pub jump_queue: RefCell<Option<JumpQueueFn>>,
    /// Logged-in mid; 0 when logged out.
    pub own_mid: i64,
    /// A subscription changed here (the parts panel's season row); the
    /// shell forwards it to the folder list page.
    pub on_subscription_changed: OnSubscriptionChanged,
    /// Shared window-level PGC follow state (season_id-keyed, independent
    /// from UGC season subscriptions).
    pub pgc_follow: Rc<crate::pgc_follow::PgcFollowStore>,
    /// Open a playable item in a background tab of the independent player
    /// window (`None` in CLI single-window mode and standalone tests).
    pub open_tab_bg: Option<Rc<dyn Fn(crate::player_tabs::TabSpec)>>,
}

pub type SwitchFn = Rc<dyn Fn(PlayTarget)>;

/// Play-queue jump (item index).
pub type JumpQueueFn = Rc<dyn Fn(usize)>;

/// Absolute seek (seconds).
pub type SeekFn = Rc<dyn Fn(f64)>;

/// Where a panel wants playback to go next. Same `Player`, new stream.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayTarget {
    /// Same `bvid`, different cid (part click).
    Cid(u64),
    /// Possibly a new archive (related / season episode).
    Video { bvid: String, cid: Option<u64> },
    /// Explicit episode belongs to this season; zero start is retained.
    Pgc {
        season_id: Option<u64>,
        intent: bili_api::pgc::PgcRef,
    },
}

pub trait Panel {
    fn widget(&self) -> gtk4::Widget;
    fn on_video_changed(&self, content: &VodContent);
    /// A resource view can survive a content change (PGC recommendations
    /// belong to a season, not an episode). Do not park its focus then.
    fn preserves_view(&self, _content: &VodContent) -> bool {
        false
    }
    /// The play-queue position moved without a new video (a queue step
    /// that replays the current one). A switch calls [`Self::on_video_changed`]
    /// after the position is written instead.
    fn on_playback_changed(&self, _content: &VodContent) {}
    /// Shared audience read owned by the detail page.
    fn on_watching_changed(&self, _text: Option<&str>) {}
    fn on_queue_pos_changed(&self) {}
    fn teardown(&self);
}

impl DetailCtx {
    pub fn park_panel_focus(&self, widget: &gtk4::Widget) {
        if widget
            .root()
            .and_then(|r| r.focus())
            .is_some_and(|f| f == *widget || f.is_ancestor(widget))
        {
            (self.park_focus)();
        }
    }

    pub fn toast(&self, message: &str) {
        crate::toasts::show(&self.toasts, message);
    }

    pub fn switch(&self, target: PlayTarget) {
        if let Some(switch) = self.switch.borrow().clone() {
            switch(target);
        }
    }

    pub fn jump_queue(&self, index: usize) {
        if let Some(jump) = self.jump_queue.borrow().clone() {
            jump(index);
        }
    }

    pub fn seek(&self, pos: f64) {
        if let Some(seek) = self.seek.borrow().clone() {
            seek(pos);
        }
    }
}

/// Shared 48 px panel header: left title (15/700) + optional count label
/// (15/400 `dim-label`) + optional trailing widget, with a 1 px bottom line.
pub(crate) fn panel_header(
    title: &str,
    count: Option<&gtk4::Label>,
    end: Option<&impl IsA<gtk4::Widget>>,
) -> gtk4::Box {
    let bar = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .css_classes([crate::theme::PANEL_HEADER])
        .hexpand(true)
        .build();
    let title_label = gtk4::Label::builder()
        .label(title)
        .xalign(0.0)
        .valign(gtk4::Align::Center)
        .css_classes([crate::theme::PANEL_TITLE])
        .build();
    bar.append(&title_label);
    if let Some(count) = count {
        count.add_css_class(crate::theme::PANEL_COUNT);
        count.add_css_class("dim-label");
        count.set_valign(gtk4::Align::Center);
        bar.append(count);
    }
    let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    bar.append(&spacer);
    if let Some(end) = end {
        end.as_ref().set_valign(gtk4::Align::Center);
        bar.append(end);
    }
    bar
}

/// Whether `widget` (or an ancestor up to the enclosing `ViewStack` / `Paned`)
/// carries [`crate::theme::IN_TABS`].
pub(crate) fn is_in_tabs(widget: &impl IsA<gtk4::Widget>) -> bool {
    let mut cur = Some(widget.as_ref().clone());
    while let Some(w) = cur {
        if w.has_css_class(crate::theme::IN_TABS) {
            return true;
        }
        if w.is::<adw::ViewStack>() || w.is::<gtk4::Paned>() {
            break;
        }
        cur = w.parent();
    }
    false
}

/// Hide a standalone panel header once rooted inside a `Node::Tabs` page,
/// avoiding a double 48 px bar below the tabs switcher.
pub(crate) fn hide_header_in_tabs(header: &impl IsA<gtk4::Widget>) {
    header.as_ref().connect_notify_local(Some("root"), |w, _| {
        if w.root().is_some() {
            w.set_visible(!is_in_tabs(w));
        }
    });
}

/// Run `f` on the first `map` only. Later maps and every unmap are ignored.
pub fn on_first_map(widget: &impl IsA<gtk4::Widget>, f: impl Fn() + 'static) {
    let done = Rc::new(Cell::new(false));
    widget.connect_map(move |_| {
        if done.replace(true) {
            return;
        }
        f();
    });
}

pub fn parts_is_empty(info: &VideoInfo) -> bool {
    info.pages.len() <= 1 && info.season.is_none()
}

pub fn format_pubdate(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    glib::DateTime::from_unix_local(ts)
        .ok()
        .and_then(|d| d.format("%Y-%m-%d").ok())
        .map(|s| s.to_string())
        .unwrap_or_default()
}
