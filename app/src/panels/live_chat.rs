//! Live chat list: 「用户名：内容」 rows fed by the danmaku layer's chat sink
//! (one call per drained batch, at most 10 / s). Bounded to [`CHAT_CAP`]
//! rows; follows the bottom only while the user is at the bottom.
//!
//! Arrival order, shown at once: a list, not danmaku positioned on the
//! video, so no video-clock mapping (`live-chat-panel.md`). No animations; the
//! list never changes the video cell's allocation (it scrolls inside its
//! own `ScrolledWindow`, and row labels wrap without hanging indent so its
//! minimum size does not grow with content).
//!
//! One batch draws one GTK frame: the scrollbar is a plain (non-overlay)
//! one, because the overlay indicator is faded in and out from tick
//! callbacks on every programmatic scroll (measured under Xvfb at 60 Hz:
//! 99 drawn frames in the 5 s after one batch, and a frame per refresh
//! while batches keep arriving).
//!
//! Super Chats: a floating card overlaid at the top of the list (no outer
//! background box, never pushes the list down) with a 220 ms slide-down
//! entrance animation, a 3 px continuous subpixel top countdown bar driven by
//! one adaptive one-shot timer (~0.5 dev px per redraw, 33..=5000 ms, stopped
//! when empty / unmapped / minimized), and compact `< n/m >` paging at the
//! card's bottom-left shown only when 2+ SCs are active. Live SCs also land
//! in the list as a row with a price chip. Cards leave at their `end_time`
//! through one one-shot timer armed for the earliest deadline.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use bili_api::LiveSuperChatItem;
use bili_live::{LiveDanmakuEmotes, LiveDanmakuEvent, LiveScEvent};
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib, graphene};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::cover_cache::CoverCache;
use crate::live_sc::{self, ScCard, ScSet};
use crate::theme;
use crate::widgets::gif_player::{VisibilityWatchHandle, can_play_widget};
use crate::widgets::reply_text::{LiveChatEmoteSpec, LiveChatPiece, ReplyText};

/// Rows kept; older ones are removed from the front.
pub const CHAT_CAP: u32 = 200;

/// Super Chat ids remembered for dedupe (`SUPER_CHAT_MESSAGE` and `_JPN`
/// both carry one SC; the snapshot may repeat a live one).
const SC_SEEN_CAP: usize = 256;

const SC_AVATAR: i32 = 24;
const MAX_UNAME_CHARS: usize = 12;

/// One chat line. `uname` is empty when the event had no sender. `price`
/// (yuan) marks a Super Chat row (`text` is its message).
pub struct ChatRow {
    pub uname: String,
    pub text: String,
    pub price: Option<u32>,
    pub emotes: LiveDanmakuEmotes,
}

impl ChatRow {
    fn from_event(ev: &LiveDanmakuEvent) -> Self {
        Self {
            uname: ev
                .sender
                .as_ref()
                .map(|s| s.uname.clone())
                .unwrap_or_default(),
            text: ev.text.clone(),
            price: None,
            emotes: ev.emotes.clone(),
        }
    }

    fn from_sc(card: &ScCard) -> Self {
        Self {
            uname: card.uname.clone(),
            text: card.message.clone(),
            price: Some(card.price),
            emotes: LiveDanmakuEmotes::None,
        }
    }
}

/// Height (logical px) of the thin countdown progress bar along the SC card's
/// top edge.
const SC_COUNTDOWN_H: i32 = 3;

mod sc_countdown_imp {
    use super::*;

    pub struct ScCountdownBar {
        pub(super) window: Cell<Option<(i64, i64)>>,
        pub(super) timer: RefCell<Option<glib::SourceId>>,
        pub(super) watches: RefCell<VisibilityWatchHandle>,
        pub(super) last_width: Cell<i32>,
        #[cfg(test)]
        pub(super) ticks: Cell<u64>,
    }

    impl Default for ScCountdownBar {
        fn default() -> Self {
            Self {
                window: Cell::new(None),
                timer: RefCell::new(None),
                watches: RefCell::new(VisibilityWatchHandle::new()),
                last_width: Cell::new(0),
                #[cfg(test)]
                ticks: Cell::new(0),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ScCountdownBar {
        const NAME: &'static str = "BilinuxScCountdownBar";
        type Type = super::ScCountdownBar;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for ScCountdownBar {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_hexpand(true);
            obj.set_can_target(false);
            obj.set_accessible_role(gtk4::AccessibleRole::Presentation);
        }

        fn dispose(&self) {
            self.obj().stop();
        }
    }

    impl WidgetImpl for ScCountdownBar {
        fn map(&self) {
            self.parent_map();
            self.obj().sync_timer();
        }

        fn unmap(&self) {
            self.obj().cancel_timer();
            self.watches.borrow_mut().detach();
            self.parent_unmap();
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            if width > 0 && self.last_width.replace(width) != width && self.window.get().is_some() {
                self.obj().sync_timer();
            }
        }

        fn measure(&self, orientation: gtk4::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            match orientation {
                gtk4::Orientation::Vertical => (SC_COUNTDOWN_H, SC_COUNTDOWN_H, -1, -1),
                gtk4::Orientation::Horizontal => (0, 0, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let w = obj.width() as f32;
            let h = obj.height() as f32;
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let frac = match self.window.get() {
                Some((start, end)) => live_sc::remaining_fraction(start, end, unix_now_ms()),
                None => 0.0,
            };
            let track = gdk::RGBA::new(0.0, 0.0, 0.0, 0.18);
            snapshot.append_color(&track, &graphene::Rect::new(0.0, 0.0, w, h));
            if frac > 0.0 {
                let fill_w = (w * frac as f32).clamp(0.0, w);
                if fill_w > 0.0 {
                    let fill = gdk::RGBA::new(1.0, 1.0, 1.0, 0.90);
                    snapshot.append_color(&fill, &graphene::Rect::new(0.0, 0.0, fill_w, h));
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct ScCountdownBar(ObjectSubclass<sc_countdown_imp::ScCountdownBar>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl ScCountdownBar {
    fn new() -> Self {
        glib::Object::new()
    }

    fn set_window(&self, window: Option<(i64, i64)>) {
        if self.imp().window.replace(window) == window {
            return;
        }
        self.queue_draw();
        self.sync_timer();
    }

    fn cancel_timer(&self) {
        if let Some(id) = self.imp().timer.borrow_mut().take() {
            id.remove();
        }
    }

    fn stop(&self) {
        self.imp().window.set(None);
        self.cancel_timer();
        self.imp().watches.borrow_mut().detach();
    }

    fn sync_timer(&self) {
        self.cancel_timer();
        let imp = self.imp();
        let Some((start, end)) = imp.window.get() else {
            imp.watches.borrow_mut().detach();
            return;
        };
        if !self.is_mapped() {
            imp.watches.borrow_mut().detach();
            return;
        }
        if !imp.watches.borrow().is_attached() {
            let weak = self.downgrade();
            imp.watches.borrow_mut().attach(
                self.upcast_ref(),
                false,
                || {},
                move || {
                    if let Some(bar) = weak.upgrade() {
                        bar.queue_draw();
                        bar.sync_timer();
                    }
                },
            );
        }
        if !can_play_widget(self.upcast_ref(), false) {
            return;
        }
        let now_ms = unix_now_ms();
        let end_ms = end.saturating_mul(1_000);
        if now_ms >= end_ms {
            return;
        }
        let scale = self
            .native()
            .and_then(|n| n.surface())
            .map_or_else(|| f64::from(self.scale_factor()), |s| s.scale())
            .max(1.0);
        let logical_w = if self.width() > 0 {
            f64::from(self.width())
        } else {
            320.0
        };
        let width_dev_px = logical_w * scale;
        let step_ms = live_sc::countdown_interval_ms(start, end, width_dev_px);
        let rem_ms = u64::try_from(end_ms.saturating_sub(now_ms).max(1)).unwrap_or(u64::MAX);
        let delay_ms = step_ms.min(rem_ms).max(16);
        let weak = self.downgrade();
        let id = glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
            let Some(bar) = weak.upgrade() else {
                return;
            };
            bar.imp().timer.borrow_mut().take();
            #[cfg(test)]
            bar.imp().ticks.set(bar.imp().ticks.get() + 1);
            if can_play_widget(bar.upcast_ref(), false) {
                bar.queue_draw();
            }
            bar.sync_timer();
        });
        *imp.timer.borrow_mut() = Some(id);
    }

    #[cfg(test)]
    fn has_timer(&self) -> bool {
        self.imp().timer.borrow().is_some()
    }
}

/// Slide-down entrance duration (ms) for a newly shown floating SC card.
const SC_SLIDE_IN_MS: u32 = 220;
/// Top margin (logical px) between the chat overlay edge and the SC card.
const SC_TOP_MARGIN: f32 = 8.0;

mod sc_slide_imp {
    use super::*;

    pub struct ScSlideBin {
        pub(super) child: RefCell<Option<gtk4::Widget>>,
        pub(super) progress: Cell<f64>,
        pub(super) pending_slide: Cell<bool>,
        pub(super) anim: RefCell<Option<adw::TimedAnimation>>,
    }

    impl Default for ScSlideBin {
        fn default() -> Self {
            Self {
                child: RefCell::new(None),
                progress: Cell::new(1.0),
                pending_slide: Cell::new(false),
                anim: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ScSlideBin {
        const NAME: &'static str = "BilinuxScSlideBin";
        type Type = super::ScSlideBin;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for ScSlideBin {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_layout_manager(Some(gtk4::BinLayout::new()));
            obj.set_halign(gtk4::Align::Fill);
            obj.set_valign(gtk4::Align::Start);
            obj.set_margin_top(SC_TOP_MARGIN as i32);
            obj.set_margin_start(12);
            obj.set_margin_end(12);
            obj.set_visible(false);
            obj.add_css_class(theme::SC_STRIP);
        }

        fn dispose(&self) {
            self.obj().stop_animation();
            if let Some(child) = self.child.borrow_mut().take() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for ScSlideBin {
        fn map(&self) {
            self.parent_map();
            if self.pending_slide.replace(false) {
                self.obj().start_slide_animation();
            }
        }

        fn unmap(&self) {
            self.obj().stop_animation();
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let Some(child) = self.child.borrow().clone() else {
                return;
            };
            let p = self.progress.get().clamp(0.0, 1.0);
            if p >= 1.0 {
                self.obj().snapshot_child(&child, snapshot);
                return;
            }
            let h = self.obj().height() as f32;
            let offset_y = -((1.0 - p) as f32) * (h + SC_TOP_MARGIN);
            snapshot.save();
            snapshot.translate(&graphene::Point::new(0.0, offset_y));
            self.obj().snapshot_child(&child, snapshot);
            snapshot.restore();
        }
    }
}

glib::wrapper! {
    pub struct ScSlideBin(ObjectSubclass<sc_slide_imp::ScSlideBin>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl ScSlideBin {
    fn new(child: &impl IsA<gtk4::Widget>) -> Self {
        let obj: Self = glib::Object::new();
        child.set_parent(&obj);
        *obj.imp().child.borrow_mut() = Some(child.clone().upcast());
        obj
    }

    fn play_slide_in(&self) {
        self.clear_anim();
        if !self.is_mapped() {
            self.imp().progress.set(0.0);
            self.imp().pending_slide.set(true);
            return;
        }
        self.start_slide_animation();
    }

    fn start_slide_animation(&self) {
        self.clear_anim();
        self.imp().progress.set(0.0);
        let weak = self.downgrade();
        let target = adw::CallbackAnimationTarget::new(move |value| {
            let Some(obj) = weak.upgrade() else {
                return;
            };
            obj.imp().progress.set(value.clamp(0.0, 1.0));
            obj.queue_draw();
        });
        let anim = adw::TimedAnimation::new(self, 0.0, 1.0, SC_SLIDE_IN_MS, target);
        anim.set_easing(adw::Easing::EaseOutCubic);
        {
            let weak = self.downgrade();
            anim.connect_done(move |_| {
                if let Some(obj) = weak.upgrade() {
                    obj.imp().progress.set(1.0);
                    obj.imp().anim.borrow_mut().take();
                    obj.queue_draw();
                }
            });
        }
        *self.imp().anim.borrow_mut() = Some(anim.clone());
        anim.play();
    }

    fn clear_anim(&self) {
        self.imp().pending_slide.set(false);
        if let Some(anim) = self.imp().anim.borrow_mut().take() {
            anim.pause();
        }
    }

    fn stop_animation(&self) {
        self.clear_anim();
        self.imp().progress.set(1.0);
        self.queue_draw();
    }

    fn reset_hidden(&self) {
        self.clear_anim();
        self.imp().progress.set(1.0);
    }

    #[cfg(test)]
    fn is_animating(&self) -> bool {
        self.imp()
            .anim
            .borrow()
            .as_ref()
            .is_some_and(|a| a.state() == adw::AnimationState::Playing)
    }

    #[cfg(test)]
    fn progress(&self) -> f64 {
        self.imp().progress.get()
    }
}

fn unix_now() -> i64 {
    glib::real_time() / 1_000_000
}

fn unix_now_ms() -> i64 {
    glib::real_time() / 1_000
}

fn truncate_uname(uname: &str) -> Cow<'_, str> {
    if uname.chars().nth(MAX_UNAME_CHARS).is_none() {
        return Cow::Borrowed(uname);
    }
    let truncated: String = uname.chars().take(MAX_UNAME_CHARS).collect();
    Cow::Owned(format!("{truncated}…"))
}

fn rgba_hex(rgba: gdk::RGBA) -> String {
    let r = (rgba.red().clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgba.green().clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgba.blue().clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Logical box `(width, height)` for a standalone big/room emote in the chat
/// list: fixed height `44 px`, width aspect-preserved and clamped to `[24, 120]`.
pub fn big_emote_box_size(width: Option<u32>, height: Option<u32>) -> (i32, i32) {
    const H: i32 = 44;
    let w = match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => {
            ((f64::from(H) * f64::from(w) / f64::from(h)).round() as i32).clamp(24, 120)
        }
        _ => H,
    };
    (w, H)
}

/// Split a live chat message into text and emote pieces (longest trigger match
/// first). Falls back to plain text when `allow_images` is `false`.
pub fn split_live_chat_pieces(
    text: &str,
    emotes: &LiveDanmakuEmotes,
    allow_images: bool,
) -> Vec<LiveChatPiece> {
    if !allow_images {
        return vec![LiveChatPiece::Text(text.to_owned())];
    }
    match emotes {
        LiveDanmakuEmotes::None => vec![LiveChatPiece::Text(text.to_owned())],
        LiveDanmakuEmotes::Big(em) => vec![LiveChatPiece::Emote(LiveChatEmoteSpec {
            name: text.to_owned(),
            url: em.url.clone(),
            anim_url: em.anim_url.clone(),
            box_size: Some(big_emote_box_size(em.width, em.height)),
            bare_static: true,
        })],
        LiveDanmakuEmotes::Inline(list) => {
            if list.is_empty() {
                return vec![LiveChatPiece::Text(text.to_owned())];
            }
            let mut sorted: Vec<_> = list.iter().filter(|e| !e.text.is_empty()).collect();
            sorted.sort_by_key(|e| std::cmp::Reverse(e.text.len()));
            let mut out = Vec::new();
            let mut plain_start = 0usize;
            let mut pos = 0usize;
            let mut matched_any = false;
            while pos < text.len() {
                if let Some(em) = sorted.iter().find(|e| text[pos..].starts_with(&e.text)) {
                    if pos > plain_start {
                        out.push(LiveChatPiece::Text(text[plain_start..pos].to_owned()));
                    }
                    out.push(LiveChatPiece::Emote(LiveChatEmoteSpec {
                        name: em.text.clone(),
                        url: em.url.clone(),
                        anim_url: em.anim_url.clone(),
                        box_size: None,
                        bare_static: false,
                    }));
                    pos += em.text.len();
                    plain_start = pos;
                    matched_any = true;
                } else if let Some(ch) = text[pos..].chars().next() {
                    pos += ch.len_utf8();
                } else {
                    break;
                }
            }
            if !matched_any {
                return vec![LiveChatPiece::Text(text.to_owned())];
            }
            if plain_start < text.len() {
                out.push(LiveChatPiece::Text(text[plain_start..].to_owned()));
            }
            out
        }
    }
}

/// How one batch lands in a list capped at `cap`: skip the first `skip`
/// batch items (a batch alone over the cap) and remove `remove_front`
/// rows from the front after appending the rest.
#[derive(Debug, PartialEq, Eq)]
pub struct TrimPlan {
    pub skip: u32,
    pub remove_front: u32,
}

pub fn trim_plan(len: u32, added: u32, cap: u32) -> TrimPlan {
    let excess = (len + added).saturating_sub(cap);
    let remove_front = excess.min(len);
    TrimPlan {
        skip: excess - remove_front,
        remove_front,
    }
}

/// The viewport shows the end of the list, give or take one average row
/// (`upper / rows`). An empty or not yet scrollable list counts as at the
/// bottom.
pub fn at_bottom(value: f64, page: f64, upper: f64, rows: u32) -> bool {
    if rows == 0 || upper <= page {
        return true;
    }
    let row = upper / f64::from(rows);
    value + page >= upper - row.max(1.0)
}

pub struct LiveChatPanel {
    /// `Box(V)[strip.root, overlay(widget, jump_bottom), accent_probe]`.
    root: gtk4::Box,
    widget: gtk4::ScrolledWindow,
    list: gtk4::ListView,
    store: gio::ListStore,
    jump_bottom: gtk4::Button,
    /// Hidden probe inheriting `--accent-color` so chat row markup follows
    /// all 3 palette modes × dark/light without hardcoded colors.
    accent_probe: gtk4::Label,
    accent_hex: Rc<RefCell<String>>,
    /// Follow the bottom on the next batch. Read before appending while
    /// mapped; kept as is while unmapped (no layout to read) and while a
    /// follow is still pending.
    stick: Cell<bool>,
    /// Pending follow: a one-shot frame clock `layout` handler (see
    /// [`Self::follow_after_layout`]).
    follow_hook: RefCell<Option<(gdk::FrameClock, glib::SignalHandlerId)>>,
    /// Adjustment handlers (`value-changed`, `changed`) for `jump_bottom`.
    adj_handlers: RefCell<
        Option<(
            gtk4::Adjustment,
            glib::SignalHandlerId,
            glib::SignalHandlerId,
        )>,
    >,
    /// `StyleManager::dark` handler disconnected on teardown / drop.
    dark_handler: RefCell<Option<glib::SignalHandlerId>>,
    /// Palette / UI-style change subscription disconnected on teardown / drop.
    appearance_sub: Cell<Option<u64>>,
    /// Suppresses `sync_jump_button` during programmatic store splices or
    /// `scroll_to_end()` calls so intermediate adjustment values never flip
    /// `stick` or flash the 「回到最新」 button.
    suppress_sync: Cell<bool>,
    strip: ScStrip,
    sc: RefCell<ScSet>,
    /// Recently seen SC ids, oldest first (bounded by [`SC_SEEN_CAP`]).
    sc_seen: RefCell<VecDeque<u64>>,
    /// The one-shot expiry timer for the earliest `end_time`.
    expiry: RefCell<Option<glib::SourceId>>,
    covers: Option<Rc<CoverCache>>,
    torn_down: Cell<bool>,
}

/// The floating Super Chat card overlaid at the top of the list; hidden
/// while empty.
struct ScStrip {
    root: ScSlideBin,
    card: gtk4::Box,
    countdown: ScCountdownBar,
    avatar: adw::Avatar,
    name: gtk4::Label,
    price: gtk4::Label,
    message: gtk4::Label,
    pager: gtk4::Box,
    prev: gtk4::Button,
    next: gtk4::Button,
    page: gtk4::Label,
    /// SC id the card shows (avatar results for another id are dropped).
    shown: Cell<Option<u64>>,
    /// Tier class on `card`.
    tier: Cell<Option<&'static str>>,
}

impl ScStrip {
    fn new() -> Self {
        let page = gtk4::Label::builder()
            .xalign(0.5)
            .valign(gtk4::Align::Center)
            .build();
        let pager_button = |icon: &str, tip: &str| {
            gtk4::Button::builder()
                .icon_name(icon)
                .tooltip_text(tip)
                .focus_on_click(false)
                .valign(gtk4::Align::Center)
                .css_classes(["flat", theme::SC_NAV])
                .build()
        };
        let prev = pager_button(crate::icons::CHEVRON_LEFT, "上一条醒目留言");
        let next = pager_button(crate::icons::CHEVRON_RIGHT, "下一条醒目留言");
        let pager = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(2)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Center)
            .visible(false)
            .css_classes([theme::SC_PAGER])
            .build();
        pager.append(&prev);
        pager.append(&page);
        pager.append(&next);

        let avatar = adw::Avatar::new(SC_AVATAR, None, true);
        avatar.set_valign(gtk4::Align::Center);
        let name = gtk4::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes([theme::SC_NAME])
            .build();
        let price = gtk4::Label::builder()
            .xalign(1.0)
            .valign(gtk4::Align::Center)
            .css_classes([theme::SC_AMOUNT])
            .build();
        let card_top = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .build();
        card_top.append(&avatar);
        card_top.append(&name);
        card_top.append(&price);

        // Fixed two-line height (min-height 40 px with 20 px line-height) so
        // paging between 1-line and 2-line Super Chats never changes card height.
        let message = gtk4::Label::builder()
            .xalign(0.0)
            .yalign(0.0)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .lines(2)
            .width_chars(1)
            .css_classes([theme::SC_MSG])
            .build();

        let countdown = ScCountdownBar::new();
        let body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(4)
            .css_classes([theme::SC_BODY])
            .build();
        body.append(&card_top);
        body.append(&message);
        body.append(&pager);

        let card = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .overflow(gtk4::Overflow::Hidden)
            .css_classes([theme::SC_CARD])
            .build();
        card.append(&countdown);
        card.append(&body);

        let root = ScSlideBin::new(&card);

        Self {
            root,
            card,
            countdown,
            avatar,
            name,
            price,
            message,
            pager,
            prev,
            next,
            page,
            shown: Cell::new(None),
            tier: Cell::new(None),
        }
    }

    fn set_tier(&self, class: &'static str) {
        if self.tier.get() == Some(class) {
            return;
        }
        if let Some(old) = self.tier.replace(Some(class)) {
            self.card.remove_css_class(old);
        }
        self.card.add_css_class(class);
    }
}

impl LiveChatPanel {
    /// Without avatar loading (Super Chat cards show initials).
    #[cfg(test)]
    pub fn new() -> Rc<Self> {
        Self::with_covers(None)
    }

    /// `covers` loads Super Chat avatars.
    pub fn with_covers(covers: Option<Rc<CoverCache>>) -> Rc<Self> {
        // The tier fills and `transition: none` live in the token provider;
        // a live-only session builds nothing else that installs it.
        theme::install();
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let accent_probe = gtk4::Label::builder()
            .visible(false)
            .css_classes(["accent", theme::LIVE_CHAT_PROBE])
            .build();
        let accent_hex = Rc::new(RefCell::new(String::new()));

        let factory = gtk4::SignalListItemFactory::new();
        {
            let covers = covers.clone();
            factory.connect_setup(move |_, object| {
                let Some(item) = object.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                item.set_activatable(false);
                item.set_selectable(false);
                item.set_focusable(false);
                let row = row_widget();
                if let (Some(covers), Some(body)) =
                    (&covers, row.last_child().and_downcast::<ReplyText>())
                {
                    body.set_cache(covers);
                }
                item.set_child(Some(&row));
            });
        }
        {
            let has_covers = covers.is_some();
            factory.connect_bind(move |_, object| {
                let Some(item) = object.downcast_ref::<gtk4::ListItem>() else {
                    return;
                };
                let (Some(obj), Some(row)) = (
                    item.item().and_downcast::<glib::BoxedAnyObject>(),
                    item.child().and_downcast::<gtk4::Box>(),
                ) else {
                    return;
                };
                let data = obj.borrow::<ChatRow>();
                let (Some(chip), Some(body)) = (
                    row.first_child().and_downcast::<gtk4::Label>(),
                    row.last_child().and_downcast::<ReplyText>(),
                ) else {
                    return;
                };
                bind_price_chip(&chip, data.price);
                let uname_trunc = truncate_uname(&data.uname);
                let pieces = split_live_chat_pieces(&data.text, &data.emotes, has_covers);
                body.set_live_chat(&uname_trunc, &pieces);
            });
        }
        factory.connect_unbind(|_, object| {
            if let Some(item) = object.downcast_ref::<gtk4::ListItem>()
                && let Some(row) = item.child().and_downcast::<gtk4::Box>()
                && let Some(body) = row.last_child().and_downcast::<ReplyText>()
            {
                body.clear();
            }
        });
        let list = gtk4::ListView::builder()
            .model(&gtk4::NoSelection::new(Some(store.clone())))
            .factory(&factory)
            .css_classes([theme::LIVE_CHAT_LIST])
            .build();
        let widget = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            // Not an overlay indicator: see the module docs.
            .overlay_scrolling(false)
            .vexpand(true)
            .css_classes([theme::LIVE_CHAT_SCROLL])
            .child(&list)
            .build();
        crate::widgets::smooth_scroll::install(&widget);
        let jump_content = adw::ButtonContent::builder()
            .icon_name(crate::icons::ARROW_DOWN)
            .label("回到最新")
            .build();
        let jump_bottom = gtk4::Button::builder()
            .child(&jump_content)
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::End)
            .margin_end(12)
            .margin_bottom(12)
            .focus_on_click(false)
            .visible(false)
            .css_classes(["pill", theme::LIVE_JUMP_BTN])
            .build();
        let strip = ScStrip::new();
        let overlay = gtk4::Overlay::new();
        overlay.set_vexpand(true);
        overlay.set_overflow(gtk4::Overflow::Hidden);
        overlay.set_child(Some(&widget));
        overlay.add_overlay(&strip.root);
        overlay.add_overlay(&jump_bottom);

        let root = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .css_classes([theme::PANEL_SURFACE])
            .build();
        root.append(&overlay);
        root.append(&accent_probe);

        let panel = Rc::new(Self {
            root,
            widget,
            list,
            store,
            jump_bottom,
            accent_probe,
            accent_hex,
            stick: Cell::new(true),
            follow_hook: RefCell::new(None),
            adj_handlers: RefCell::new(None),
            dark_handler: RefCell::new(None),
            appearance_sub: Cell::new(None),
            suppress_sync: Cell::new(false),
            strip,
            sc: RefCell::new(ScSet::default()),
            sc_seen: RefCell::new(VecDeque::new()),
            expiry: RefCell::new(None),
            covers,
            torn_down: Cell::new(false),
        });
        for (button, delta) in [(&panel.strip.prev, -1), (&panel.strip.next, 1)] {
            let weak = Rc::downgrade(&panel);
            button.connect_clicked(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.sc.borrow_mut().step(delta);
                    panel.apply_strip(false);
                }
            });
        }
        {
            let weak = Rc::downgrade(&panel);
            panel.jump_bottom.connect_clicked(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.jump_to_latest();
                }
            });
        }
        {
            let adj = panel.widget.vadjustment();
            let weak_v = Rc::downgrade(&panel);
            let h_val = adj.connect_value_changed(move |_| {
                if let Some(panel) = weak_v.upgrade() {
                    panel.sync_jump_button(true);
                }
            });
            let weak_c = Rc::downgrade(&panel);
            let h_chg = adj.connect_changed(move |_| {
                if let Some(panel) = weak_c.upgrade() {
                    panel.sync_jump_button(false);
                }
            });
            *panel.adj_handlers.borrow_mut() = Some((adj, h_val, h_chg));
        }
        {
            let weak = Rc::downgrade(&panel);
            let id = adw::StyleManager::default().connect_dark_notify(move |_| {
                let weak = weak.clone();
                // Wait one idle cycle so theme providers finish reloading.
                glib::idle_add_local_once(move || {
                    if let Some(panel) = weak.upgrade()
                        && !panel.torn_down.get()
                    {
                        panel.refresh_theme_colors();
                    }
                });
            });
            *panel.dark_handler.borrow_mut() = Some(id);
        }
        {
            let weak = Rc::downgrade(&panel);
            let sub = theme::subscribe_appearance(move || {
                let weak = weak.clone();
                // Wait one idle cycle so palette providers finish restyling.
                glib::idle_add_local_once(move || {
                    if let Some(panel) = weak.upgrade()
                        && !panel.torn_down.get()
                    {
                        panel.refresh_theme_colors();
                    }
                });
            });
            panel.appearance_sub.set(Some(sub));
        }
        {
            // Back on screen: resolve real accent color and catch up with what
            // arrived while unmapped.
            let weak = Rc::downgrade(&panel);
            panel.list.connect_map(move |_| {
                if let Some(panel) = weak.upgrade() {
                    panel.refresh_theme_colors();
                    if panel.stick.get() {
                        panel.follow_after_layout();
                    }
                }
            });
        }
        panel
    }

    pub fn widget(&self) -> gtk4::Widget {
        self.root.clone().upcast()
    }

    fn refresh_theme_colors(&self) {
        let next = rgba_hex(self.accent_probe.color());
        if *self.accent_hex.borrow() == next {
            return;
        }
        *self.accent_hex.borrow_mut() = next;
        // `ReplyText` detects the updated accent in `snapshot()` and rebuilds
        // its attributes automatically without re-binding the entire model.
        self.list.queue_draw();
    }

    fn jump_to_latest(self: &Rc<Self>) {
        self.stick.set(true);
        if self.jump_bottom.is_visible() {
            self.jump_bottom.set_visible(false);
        }
        self.scroll_to_end();
        self.follow_after_layout();
    }

    fn sync_jump_button(&self, allow_show: bool) {
        if self.torn_down.get()
            || self.suppress_sync.get()
            || !self.list.is_mapped()
            || self.follow_hook.borrow().is_some()
        {
            return;
        }
        let adj = self.widget.vadjustment();
        let bottom = at_bottom(
            adj.value(),
            adj.page_size(),
            adj.upper(),
            self.store.n_items(),
        );
        if bottom {
            self.stick.set(true);
            if self.jump_bottom.is_visible() {
                self.jump_bottom.set_visible(false);
            }
        } else if allow_show || !self.stick.get() {
            self.stick.set(false);
            if !self.jump_bottom.is_visible() {
                self.jump_bottom.set_visible(true);
            }
        }
    }

    /// One drained batch: append, trim the front to [`CHAT_CAP`] (one
    /// removal splice), then follow the bottom if it was there before.
    pub fn push(self: &Rc<Self>, events: &[LiveDanmakuEvent]) {
        self.append_rows(events.len(), events.iter().map(ChatRow::from_event));
    }

    /// One drained Super Chat batch: new SCs go to the strip (showing the
    /// newest) and to the list as SC rows; withdrawn ones leave the strip
    /// only (their rows stay). Duplicate ids are ignored.
    pub fn push_sc(self: &Rc<Self>, events: &[LiveScEvent]) {
        if self.torn_down.get() || events.is_empty() {
            return;
        }
        let now = unix_now();
        let mut rows = Vec::new();
        let mut changed = false;
        let mut added_live = false;
        {
            let mut set = self.sc.borrow_mut();
            for ev in events {
                match ev {
                    LiveScEvent::Add(sc) => {
                        if !self.remember_sc(sc.id) {
                            continue;
                        }
                        let card = ScCard::from(sc);
                        rows.push(ChatRow::from_sc(&card));
                        if set.insert(card, now, true) {
                            changed = true;
                            added_live = true;
                        }
                    }
                    LiveScEvent::Delete(ids) => changed |= set.remove(ids),
                }
            }
        }
        if changed {
            self.sc_changed(added_live);
        }
        self.append_rows(rows.len(), rows.into_iter());
    }

    /// The room's Super Chats at open: strip only, not the list.
    pub fn add_snapshot(self: &Rc<Self>, items: &[LiveSuperChatItem]) {
        if self.torn_down.get() {
            return;
        }
        let now = unix_now();
        let mut added = 0usize;
        {
            let mut set = self.sc.borrow_mut();
            for item in items {
                if self.remember_sc(item.id) && set.insert(ScCard::from(item), now, false) {
                    added += 1;
                }
            }
            set.ensure_current();
        }
        tracing::debug!(
            items = items.len(),
            added,
            "live super chat snapshot applied"
        );
        if added > 0 {
            self.sc_changed(true);
        }
    }

    /// False when `id` was seen before.
    fn remember_sc(&self, id: u64) -> bool {
        let mut seen = self.sc_seen.borrow_mut();
        if seen.contains(&id) {
            return false;
        }
        if seen.len() >= SC_SEEN_CAP {
            seen.pop_front();
        }
        seen.push_back(id);
        true
    }

    fn sc_changed(self: &Rc<Self>, animate_entrance: bool) {
        self.refresh_strip(animate_entrance);
        self.reschedule_expiry();
    }

    /// Re-arms the one-shot timer for the earliest `end_time` (none while
    /// the strip is empty).
    fn reschedule_expiry(self: &Rc<Self>) {
        if let Some(id) = self.expiry.borrow_mut().take() {
            id.remove();
        }
        let Some(deadline) = self.sc.borrow().next_deadline() else {
            return;
        };
        if self.torn_down.get() {
            return;
        }
        let secs = u32::try_from((deadline - unix_now()).max(1)).unwrap_or(u32::MAX);
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_seconds_local_once(secs, move || {
            let Some(panel) = weak.upgrade() else {
                return;
            };
            // This source is done; dropping the id must not remove it.
            panel.expiry.borrow_mut().take();
            let expired = panel.sc.borrow_mut().expire(unix_now());
            if expired {
                panel.refresh_strip(false);
            }
            panel.reschedule_expiry();
        });
        *self.expiry.borrow_mut() = Some(id);
    }

    /// Brings the floating card to the shown SC. It overlays the list and
    /// never changes the list's viewport height.
    fn refresh_strip(self: &Rc<Self>, animate_entrance: bool) {
        self.apply_strip(animate_entrance);
    }

    /// Card widgets ← shown SC. Setters only run on change.
    fn apply_strip(self: &Rc<Self>, animate_entrance: bool) {
        let strip = &self.strip;
        let set = self.sc.borrow();
        let Some((index, card)) = set.current() else {
            strip.shown.set(None);
            strip.countdown.set_window(None);
            strip.root.reset_hidden();
            if strip.pager.is_visible() {
                strip.pager.set_visible(false);
            }
            if strip.root.is_visible() {
                strip.root.set_visible(false);
            }
            return;
        };
        let len = set.len();
        let card_changed = strip.shown.get() != Some(card.id);
        if card_changed {
            strip.shown.set(Some(card.id));
            strip.set_tier(live_sc::tier_class(card.price));
            strip.name.set_label(&card.uname);
            strip.price.set_label(&live_sc::price_text(card.price));
            strip.message.set_label(&card.message);
            strip.avatar.set_text(
                Some(&card.uname)
                    .filter(|n| !n.is_empty())
                    .map(|n| n.as_str()),
            );
            strip.avatar.set_custom_image(None::<&gdk::Paintable>);
            strip
                .countdown
                .set_window(Some((card.start_time, card.end_time)));
            self.request_avatar(card.id, &card.face);
        }
        let show_pager = len >= 2;
        if strip.pager.is_visible() != show_pager {
            strip.pager.set_visible(show_pager);
        }
        let page_text = format!("{}/{len}", index + 1);
        if strip.page.label() != page_text {
            strip.page.set_label(&page_text);
        }
        let can_prev = index > 0;
        if strip.prev.is_sensitive() != can_prev {
            strip.prev.set_sensitive(can_prev);
        }
        let can_next = index + 1 < len;
        if strip.next.is_sensitive() != can_next {
            strip.next.set_sensitive(can_next);
        }
        if !strip.root.is_visible() {
            strip.root.set_visible(true);
        }
        if animate_entrance && card_changed {
            strip.root.play_slide_in();
        }
    }

    fn request_avatar(self: &Rc<Self>, id: u64, face: &str) {
        let Some(covers) = &self.covers else {
            return;
        };
        if face.is_empty() {
            return;
        }
        let url = crate::cover_cache::avatar_url(face);
        let weak = Rc::downgrade(self);
        covers.request_once(&url, move |texture| {
            if let Some(panel) = weak.upgrade()
                && !panel.torn_down.get()
                && panel.strip.shown.get() == Some(id)
                && let Some(texture) = texture
            {
                crate::cover_cache::set_avatar_image(&panel.strip.avatar, texture);
            }
        });
    }

    /// Appends `added` rows (the batch, oldest first): trim the front to
    /// [`CHAT_CAP`] (one removal splice), then follow the bottom if it was
    /// there before.
    fn append_rows(self: &Rc<Self>, added: usize, rows: impl Iterator<Item = ChatRow>) {
        if added == 0 {
            return;
        }
        let mapped = self.list.is_mapped();
        let len = self.store.n_items();
        // A pending follow has not scrolled yet: the adjustment still
        // shows the state before it, so keep `stick` as it is.
        if mapped && self.follow_hook.borrow().is_none() {
            let adj = self.widget.vadjustment();
            self.stick
                .set(at_bottom(adj.value(), adj.page_size(), adj.upper(), len));
        }
        let added = u32::try_from(added).unwrap_or(u32::MAX);
        let plan = trim_plan(len, added, CHAT_CAP);
        let rows: Vec<glib::BoxedAnyObject> = rows
            .skip(plan.skip as usize)
            .map(glib::BoxedAnyObject::new)
            .collect();
        self.suppress_sync.set(true);
        self.store.splice(len, 0, &rows);
        if plan.remove_front > 0 {
            self.store
                .splice(0, plan.remove_front, &[] as &[glib::Object]);
        }
        self.suppress_sync.set(false);
        if mapped && self.stick.get() {
            self.follow_after_layout();
        }
    }

    /// Scrolls to the last row once the pending layout has run. Right
    /// after a splice the new rows have no allocation yet: `scroll_to`
    /// would anchor the last row's top to the viewport's bottom edge and
    /// leave that row below the fold. The handler runs after GTK's own
    /// layout handler; its scroll queues another layout pass in the same
    /// frame, so the batch still costs one painted frame, and it removes
    /// itself. No timer, no tick callback.
    fn follow_after_layout(self: &Rc<Self>) {
        if self.follow_hook.borrow().is_some() {
            return;
        }
        let Some(clock) = self.list.frame_clock() else {
            self.scroll_to_end();
            return;
        };
        let weak = Rc::downgrade(self);
        let id = clock.connect_layout(move |_| {
            if let Some(panel) = weak.upgrade() {
                panel.release_follow();
                // Unmapped since it was armed (fullscreen hid the panel):
                // `stick` is kept and `map` follows again.
                if panel.list.is_mapped() {
                    panel.scroll_to_end();
                }
            }
        });
        *self.follow_hook.borrow_mut() = Some((clock, id));
        // From `map` there may be no layout pass pending.
        self.list.queue_allocate();
    }

    fn release_follow(&self) {
        let hook = self.follow_hook.borrow_mut().take();
        if let Some((clock, id)) = hook {
            clock.disconnect(id);
        }
    }

    fn release_handlers(&self) {
        if let Some((adj, h_val, h_chg)) = self.adj_handlers.borrow_mut().take() {
            adj.disconnect(h_val);
            adj.disconnect(h_chg);
        }
        if let Some(id) = self.dark_handler.borrow_mut().take() {
            adw::StyleManager::default().disconnect(id);
        }
        if let Some(id) = self.appearance_sub.take() {
            theme::unsubscribe_appearance(id);
        }
    }

    fn scroll_to_end(&self) {
        let n = self.store.n_items();
        if n > 0 {
            self.suppress_sync.set(true);
            self.list
                .scroll_to(n - 1, gtk4::ListScrollFlags::NONE, None);
            self.suppress_sync.set(false);
        }
    }

    pub fn teardown(&self) {
        self.torn_down.set(true);
        self.release_follow();
        self.release_handlers();
        self.cancel_expiry();
        self.strip.countdown.stop();
        self.strip.root.stop_animation();
        self.sc.borrow_mut().clear();
        self.strip.shown.set(None);
        self.strip.pager.set_visible(false);
        self.strip.root.set_visible(false);
        self.jump_bottom.set_visible(false);
        self.store.remove_all();
    }

    fn cancel_expiry(&self) {
        if let Some(id) = self.expiry.borrow_mut().take() {
            id.remove();
        }
    }
}

impl Drop for LiveChatPanel {
    /// A pending follow handler only holds a weak reference: left on the
    /// frame clock it could no longer remove itself. Same for the expiry
    /// timer and external signal handlers.
    fn drop(&mut self) {
        self.release_follow();
        self.release_handlers();
        self.cancel_expiry();
        self.strip.countdown.stop();
        self.strip.root.stop_animation();
    }
}

/// Price chip of a chat row: shown with its tier fill on SC rows only.
fn bind_price_chip(chip: &gtk4::Label, price: Option<u32>) {
    let Some(price) = price else {
        if chip.is_visible() {
            chip.set_visible(false);
        }
        return;
    };
    let target = live_sc::tier_class(price);
    for class in live_sc::TIER_CLASSES {
        if class != target && chip.has_css_class(class) {
            chip.remove_css_class(class);
        }
    }
    if !chip.has_css_class(target) {
        chip.add_css_class(target);
    }
    let text = live_sc::price_text(price);
    if chip.label() != text {
        chip.set_label(&text);
    }
    if !chip.is_visible() {
        chip.set_visible(true);
    }
}

fn row_widget() -> gtk4::Box {
    let chip = gtk4::Label::builder()
        .valign(gtk4::Align::Start)
        .margin_top(1)
        .visible(false)
        .css_classes([theme::SC_PRICE])
        .build();
    let body = ReplyText::new();
    body.set_valign(gtk4::Align::Center);
    body.set_hexpand(true);
    body.set_line_height(Some(20));
    body.set_small_emote(20);
    body.add_css_class(theme::LIVE_CHAT_TEXT);
    let row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .css_classes([theme::LIVE_CHAT_ROW])
        .build();
    row.append(&chip);
    row.append(&body);
    row
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn trim_keeps_the_newest_cap_rows() {
        assert_eq!(
            trim_plan(0, 5, 200),
            TrimPlan {
                skip: 0,
                remove_front: 0
            }
        );
        assert_eq!(
            trim_plan(198, 5, 200),
            TrimPlan {
                skip: 0,
                remove_front: 3
            }
        );
        assert_eq!(
            trim_plan(200, 1, 200),
            TrimPlan {
                skip: 0,
                remove_front: 1
            }
        );
        // A batch alone over the cap replaces everything with its tail.
        assert_eq!(
            trim_plan(50, 250, 200),
            TrimPlan {
                skip: 50,
                remove_front: 50
            }
        );
        for len in [0, 1, 100, 200] {
            for added in [0, 1, 199, 200, 201, 1000] {
                let p = trim_plan(len, added, 200);
                let kept = len + added - p.skip - p.remove_front;
                assert_eq!(kept, (len + added).min(200), "{len} + {added}");
                assert!(p.remove_front <= len && p.skip <= added);
            }
        }
    }

    #[test]
    fn at_bottom_within_one_row() {
        // 100 rows of 20 px, 400 px viewport: bottom is value 1600.
        assert!(at_bottom(1600.0, 400.0, 2000.0, 100));
        assert!(at_bottom(1585.0, 400.0, 2000.0, 100));
        assert!(!at_bottom(1500.0, 400.0, 2000.0, 100));
        assert!(!at_bottom(0.0, 400.0, 2000.0, 100));
        // Empty / fits in the viewport.
        assert!(at_bottom(0.0, 400.0, 0.0, 0));
        assert!(at_bottom(0.0, 400.0, 300.0, 10));
    }

    #[test]
    fn truncate_uname_caps_at_12_chars() {
        assert_eq!(truncate_uname("用户甲"), "用户甲");
        assert_eq!(truncate_uname("123456789012"), "123456789012");
        assert_eq!(truncate_uname("1234567890123"), "123456789012…");
        assert_eq!(
            truncate_uname("一二三四五六七八九十甲乙丙"),
            "一二三四五六七八九十甲乙…"
        );
    }

    #[test]
    fn split_live_chat_pieces_longest_match_and_big_box() {
        assert_eq!(big_emote_box_size(None, None), (44, 44));
        assert_eq!(big_emote_box_size(Some(162), Some(162)), (44, 44));
        assert_eq!(big_emote_box_size(Some(324), Some(162)), (88, 44));
        assert_eq!(big_emote_box_size(Some(1000), Some(100)), (120, 44));
        assert_eq!(big_emote_box_size(Some(10), Some(100)), (24, 44));

        let em = |t: &str, url: &str, anim: Option<&str>, w: Option<u32>, h: Option<u32>| {
            bili_live::LiveEmote {
                text: t.into(),
                url: url.into(),
                anim_url: anim.map(str::to_owned),
                width: w,
                height: h,
                is_dynamic: anim.is_some(),
                in_player_area: true,
            }
        };
        let inline = LiveDanmakuEmotes::Inline(vec![
            em("[a]", "https://i0.hdslb.com/a.png", None, None, None),
            em(
                "[ab]",
                "https://i0.hdslb.com/ab.png",
                Some("https://i0.hdslb.com/ab.webp"),
                Some(40),
                Some(40),
            ),
        ]);
        let pieces = split_live_chat_pieces("hi[ab][a]!", &inline, true);
        assert_eq!(pieces.len(), 4);
        assert_eq!(pieces[0], LiveChatPiece::Text("hi".into()));
        assert!(matches!(
            &pieces[1],
            LiveChatPiece::Emote(s) if s.name == "[ab]" && !s.bare_static && s.box_size.is_none()
        ));
        assert!(matches!(
            &pieces[2],
            LiveChatPiece::Emote(s) if s.name == "[a]"
        ));
        assert_eq!(pieces[3], LiveChatPiece::Text("!".into()));

        // Disabled images keep plain text.
        assert_eq!(
            split_live_chat_pieces("hi[ab]", &inline, false),
            vec![LiveChatPiece::Text("hi[ab]".into())]
        );

        let big = LiveDanmakuEmotes::Big(em(
            "[room_hi]",
            "https://i0.hdslb.com/room.png",
            None,
            Some(324),
            Some(162),
        ));
        let big_pieces = split_live_chat_pieces("[room_hi]", &big, true);
        assert_eq!(big_pieces.len(), 1);
        assert!(matches!(
            &big_pieces[0],
            LiveChatPiece::Emote(s)
                if s.name == "[room_hi]" && s.bare_static && s.box_size == Some((88, 44))
        ));
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn live_chat_emotes_render_and_gate_frames() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();

        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let panel = LiveChatPanel::with_covers(Some(cache));
        let window = gtk4::Window::new();
        window.set_default_size(360, 320);
        window.set_child(Some(&panel.widget()));
        window.present();
        pump(Duration::from_millis(500));

        let mut ev1 = event(1);
        ev1.text = "hello [doge] world".into();
        ev1.emotes = LiveDanmakuEmotes::Inline(vec![bili_live::LiveEmote {
            text: "[doge]".into(),
            url: "https://i0.hdslb.com/bfs/emote/doge.png".into(),
            anim_url: None,
            width: Some(40),
            height: Some(40),
            is_dynamic: false,
            in_player_area: true,
        }]);
        let mut ev2 = event(2);
        ev2.text = "[room_hi]".into();
        ev2.emotes = LiveDanmakuEmotes::Big(bili_live::LiveEmote {
            text: "[room_hi]".into(),
            url: "https://i0.hdslb.com/bfs/live/room_hi.png".into(),
            anim_url: Some("https://i0.hdslb.com/bfs/live/room_hi.webp".into()),
            width: Some(324),
            height: Some(162),
            is_dynamic: true,
            in_player_area: true,
        });
        panel.push(&[ev1, ev2]);
        pump(Duration::from_millis(400));
        assert_eq!(panel.store.n_items(), 2);

        // No idle frames while still (failed/unfetched offline URLs degrade quietly).
        let clock = window.frame_clock().expect("realized window");
        let drawn = Rc::new(Cell::new(0u32));
        let h = clock.connect_paint({
            let drawn = Rc::clone(&drawn);
            move |_| drawn.set(drawn.get() + 1)
        });
        pump(Duration::from_millis(1000));
        assert_eq!(drawn.get(), 0, "still emote rows must not run idle frames");
        clock.disconnect(h);

        // Unbinding / teardown clears cleanly without panics.
        panel.teardown();
        assert_eq!(panel.store.n_items(), 0);
    }

    fn event(i: u32) -> LiveDanmakuEvent {
        LiveDanmakuEvent {
            text: format!("chat line {i}"),
            mode: bili_live::DanmakuMode::Scroll,
            font_size: 25,
            color: 0xff_ffff,
            sent_unix_ms: None,
            received: Instant::now(),
            source: bili_live::LiveCommand::DanmuMsg,
            sender: Some(bili_live::LiveSender {
                uid: 1,
                uname: format!("user{i}"),
            }),
            emotes: bili_live::LiveDanmakuEmotes::None,
        }
    }

    fn batch(from: u32, n: u32) -> Vec<LiveDanmakuEvent> {
        (from..from + n).map(event).collect()
    }

    /// Runs the main loop for `d` without asking for frames itself.
    fn pump(d: Duration) {
        let ctx = glib::MainContext::default();
        let end = Instant::now() + d;
        while Instant::now() < end {
            while ctx.iteration(false) {}
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Frame-count probe: what chat batches cost on the window's frame
    /// clock, that nothing runs between batches, that the list follows
    /// the bottom only while it is there, and that the 「回到最新」 button
    /// appears/disappears cleanly with 0 idle frames. Two counts: `paint`
    /// emissions (frames drawn) and `after-paint` emissions (frame clock
    /// cycles, the `paints` stat). GTK runs one more cycle after a list
    /// change that only has the update phase (no layout, no paint), so a
    /// batch reads as 1 drawn frame and 2 cycles.
    // Xvfb: env -u WAYLAND_DISPLAY GDK_BACKEND=x11 xvfb-run -a -s "-screen 0 1920x1080x24" \
    //   cargo test -p bilinux panels::live_chat::tests::chat_batch_frames_are_bounded \
    //   -- --ignored --exact --test-threads=1 --nocapture
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn chat_batch_frames_are_bounded() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        // The user's session has both on; Xvfb has no settings daemon.
        let settings = gtk4::Settings::default().expect("settings");
        settings.set_gtk_enable_animations(true);
        settings.set_gtk_overlay_scrolling(true);

        let panel = LiveChatPanel::new();
        let window = gtk4::Window::new();
        window.set_default_size(360, 300);
        window.set_child(Some(&panel.widget()));
        window.present();
        pump(Duration::from_millis(800));
        assert!(!panel.jump_bottom.is_visible(), "empty list: jump hidden");

        let clock = window.frame_clock().expect("realized window");
        let drawn = Rc::new(Cell::new(0u32));
        let cycles = Rc::new(RefCell::new(Vec::<Instant>::new()));
        let paint_handler = clock.connect_paint({
            let drawn = Rc::clone(&drawn);
            move |_| drawn.set(drawn.get() + 1)
        });
        let cycle_handler = clock.connect_after_paint({
            let cycles = Rc::clone(&cycles);
            move |_| cycles.borrow_mut().push(Instant::now())
        });
        // (drawn frames, cycles) since the last call; cycles per 500 ms
        // from `t0` go to the log.
        let take = |what: &str, t0: Instant| {
            let stamps = std::mem::take(&mut *cycles.borrow_mut());
            let mut buckets = [0u32; 14];
            for t in &stamps {
                let i = (t.duration_since(t0).as_millis() / 500) as usize;
                buckets[i.min(13)] += 1;
            }
            let drawn = drawn.replace(0);
            eprintln!(
                "chat frames probe: ({what}) drawn={drawn} cycles={} per 500 ms {buckets:?}",
                stamps.len()
            );
            (drawn, stamps.len())
        };
        let adj = panel.widget.vadjustment();
        // Distance from the viewport's end to the list's end.
        let gap = || adj.upper() - adj.value() - adj.page_size();

        let t0 = Instant::now();
        pump(Duration::from_secs(1));
        let idle = take("idle", t0);

        // (a) one batch that overflows the viewport, then 5 s.
        let t0 = Instant::now();
        panel.push(&batch(0, 60));
        pump(Duration::from_secs(5));
        let a = take("a", t0);
        let gap_a = gap();
        let overflows = adj.upper() > adj.page_size() * 2.0;
        let jump_after_a = panel.jump_bottom.is_visible();

        // (b) nothing arrives for 4 s.
        let t0 = Instant::now();
        pump(Duration::from_secs(4));
        let b = take("b", t0);

        // (c) ten batches 100 ms apart (past the cap), then 5 s.
        let t0 = Instant::now();
        let mut gaps_c = Vec::new();
        for k in 0..10 {
            panel.push(&batch(60 + k * 20, 20));
            pump(Duration::from_millis(100));
            gaps_c.push(gap());
        }
        pump(Duration::from_secs(5));
        let c = take("c", t0);
        let rows_c = panel.store.n_items();
        let jump_after_c = panel.jump_bottom.is_visible();
        eprintln!(
            "chat frames probe: gap_a={gap_a} gaps_c={gaps_c:?} end gap={} (value {} page {} \
             upper {})",
            gap(),
            adj.value(),
            adj.page_size(),
            adj.upper()
        );

        // Scrolled up (key binding path): batches no longer move the view,
        // and 「回到最新」 becomes visible with 0 idle frames.
        let before = adj.value();
        let handled = panel
            .widget
            .emit_scroll_child(gtk4::ScrollType::PageBackward, false);
        pump(Duration::from_millis(300));
        let paged = before - adj.value();
        let jump_when_up = panel.jump_bottom.is_visible();
        take("page up", Instant::now());
        let t0 = Instant::now();
        pump(Duration::from_secs(1));
        let idle_with_jump = take("idle with jump", t0);

        panel.push(&batch(1000, 5));
        pump(Duration::from_millis(300));
        let gap_up = gap();
        assert!(
            panel.jump_bottom.is_visible(),
            "jump stays visible on batch"
        );

        // Clicking 「回到最新」 returns to the bottom, hides the button, and
        // resumes following on subsequent batches.
        panel.jump_bottom.emit_clicked();
        pump(Duration::from_millis(300));
        let jump_after_click = panel.jump_bottom.is_visible();
        let gap_after_click = gap();
        panel.push(&batch(2000, 5));
        pump(Duration::from_millis(300));
        let gap_back = gap();

        // Manual scroll up + manual scroll back to bottom also hides jump.
        panel
            .widget
            .emit_scroll_child(gtk4::ScrollType::PageBackward, false);
        pump(Duration::from_millis(200));
        assert!(panel.jump_bottom.is_visible());
        adj.set_value(adj.upper() - adj.page_size());
        pump(Duration::from_millis(200));
        let jump_after_manual_bottom = panel.jump_bottom.is_visible();

        // Unmapped: the model takes the batch, the frame clock stays idle;
        // mapping again catches up with the bottom.
        panel.widget.set_visible(false);
        pump(Duration::from_millis(300));
        take("scroll + hide", Instant::now());
        let t0 = Instant::now();
        panel.push(&batch(3000, 30));
        let last_hidden = panel
            .store
            .item(CHAT_CAP - 1)
            .and_downcast::<glib::BoxedAnyObject>()
            .map(|o| o.borrow::<ChatRow>().text.clone());
        pump(Duration::from_secs(1));
        let hidden = take("unmapped", t0);
        panel.widget.set_visible(true);
        pump(Duration::from_millis(500));
        let gap_remap = gap();
        eprintln!(
            "chat frames probe: scroll-child handled={handled} paged={paged} gap_up={gap_up} \
             gap_after_click={gap_after_click} gap_back={gap_back} gap_remap={gap_remap}"
        );
        clock.disconnect(paint_handler);
        clock.disconnect(cycle_handler);

        assert!(overflows, "the list overflows the viewport");
        assert_eq!(idle, (0, 0), "an idle chat list runs no frame");
        assert!(a.0 <= 2 && a.1 <= 4, "one batch: (drawn, cycles) = {a:?}");
        assert!(!jump_after_a, "at bottom after a: jump must stay hidden");
        assert_eq!(b, (0, 0), "frames without a batch");
        assert!(
            c.0 <= 10 + 2 && c.1 <= 20 + 4,
            "ten batches: (drawn, cycles) = {c:?}"
        );
        assert!(!jump_after_c, "at bottom after c: jump must stay hidden");
        assert_eq!(rows_c, CHAT_CAP);
        assert!(gap_a < 1.0, "a: {gap_a} px short of the bottom");
        assert!(
            gaps_c.iter().all(|g| *g < 1.0),
            "c: short of the bottom after a batch: {gaps_c:?}"
        );
        assert!(paged > 0.0, "Page Up scrolls the list");
        assert!(jump_when_up, "scrolled up: jump button must appear");
        assert_eq!(
            idle_with_jump,
            (0, 0),
            "visible jump button must not run idle frames"
        );
        assert!(
            gap_up > paged / 2.0,
            "a batch pulled a scrolled-up list down"
        );
        assert!(!jump_after_click, "clicking jump must hide it");
        assert!(
            gap_after_click < 1.0,
            "clicking jump: {gap_after_click} px short"
        );
        assert!(gap_back < 1.0, "back at the bottom: {gap_back} px short");
        assert!(
            !jump_after_manual_bottom,
            "scrolling back to bottom must hide jump"
        );
        assert_eq!(hidden, (0, 0), "an unmapped list ran frames");
        assert_eq!(last_hidden.as_deref(), Some("chat line 3029"));
        assert_eq!(panel.store.n_items(), CHAT_CAP);
        assert!(gap_remap < 1.0, "mapped again: {gap_remap} px short");
        // Switching palette mode refreshes probe-derived accent color without
        // requiring a dark/light flip, and teardown disconnects all handlers.
        assert!(panel.appearance_sub.get().is_some());
        crate::theme::apply_appearance(
            crate::appearance::UiStyle::Bilinux,
            crate::appearance::PaletteMode::Design,
        );
        pump(Duration::from_millis(100));
        let design_hex = panel.accent_hex.borrow().clone();
        assert!(
            design_hex == "#f27aa6" || design_hex == "#c2306a",
            "expected design palette accent hex, got {design_hex}"
        );
        panel.teardown();
        assert!(panel.appearance_sub.get().is_none());
        assert!(panel.dark_handler.borrow().is_none());
        assert!(panel.adj_handlers.borrow().is_none());
    }

    fn sc_add_msg(id: u64, price: u32, end_in: i64, message: String) -> LiveScEvent {
        let now = unix_now();
        LiveScEvent::Add(bili_live::LiveSuperChat {
            id,
            uid: 1,
            uname: format!("sc user {id}"),
            face: String::new(),
            price,
            message,
            start_time: now - 10 + id as i64,
            end_time: now + end_in,
        })
    }

    fn sc_add(id: u64, price: u32, end_in: i64) -> LiveScEvent {
        sc_add_msg(id, price, end_in, format!("super chat {id}"))
    }

    /// Super Chat strip probe: a still strip runs no frame, paging and
    /// withdraw work, card height stays fixed across 1-line and 2-line
    /// messages, the card leaves at `end_time` through the one-shot timer,
    /// and a list at the bottom stays there when the strip appears.
    // Xvfb: env -u WAYLAND_DISPLAY GDK_BACKEND=x11 xvfb-run -a -s "-screen 0 1920x1080x24" \
    //   cargo test -p bilinux panels::live_chat::tests::sc_strip_is_still_and_expires \
    //   -- --ignored --exact --test-threads=1 --nocapture
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn sc_strip_is_still_and_expires() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        // The app's stack on a live-only session (style=Bilinux,
        // palette=Design, dark; user gtk.css loads as usual). No
        // `theme::install()` here: the panel must install the tokens itself.
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        crate::theme::apply_appearance(
            crate::appearance::UiStyle::Bilinux,
            crate::appearance::PaletteMode::Design,
        );
        let settings = gtk4::Settings::default().expect("settings");
        settings.set_gtk_enable_animations(true);
        settings.set_gtk_overlay_scrolling(true);

        let panel = LiveChatPanel::new();
        let window = gtk4::Window::new();
        window.set_default_size(360, 300);
        window.set_child(Some(&panel.widget()));
        window.present();
        pump(Duration::from_millis(800));
        assert!(!panel.strip.root.is_visible(), "empty strip is hidden");
        assert_eq!(panel.strip.root.height(), 0, "empty strip takes no height");

        panel.push(&batch(0, 60));
        pump(Duration::from_millis(500));
        let list_height_before = panel.widget.height();
        let adj = panel.widget.vadjustment();
        let gap = || adj.upper() - adj.value() - adj.page_size();

        let clock = window.frame_clock().expect("realized window");
        let drawn = Rc::new(Cell::new(0u32));
        let cycles = Rc::new(Cell::new(0u32));
        let h1 = clock.connect_paint({
            let drawn = Rc::clone(&drawn);
            move |_| drawn.set(drawn.get() + 1)
        });
        let h2 = clock.connect_after_paint({
            let cycles = Rc::clone(&cycles);
            move |_| cycles.set(cycles.get() + 1)
        });
        let take = |what: &str| {
            let r = (drawn.replace(0), cycles.replace(0));
            eprintln!("sc strip probe: ({what}) drawn={} cycles={}", r.0, r.1);
            r
        };

        // First SC (1-line message, 60 s lifetime): slides down cleanly in
        // 220 ms, list height is untouched, single-SC pager is hidden at the
        // bottom-left of the card body.
        panel.push_sc(&[sc_add(1, 30, 60)]);
        pump(Duration::from_millis(500));
        let first = take("first sc");
        let gap_first = gap();
        assert!(panel.strip.root.is_visible() && panel.strip.root.height() > 0);
        assert!(
            !panel.strip.root.is_animating() && (panel.strip.root.progress() - 1.0).abs() < 1e-6,
            "slide-in animation must finish cleanly"
        );
        assert_eq!(
            panel.widget.height(),
            list_height_before,
            "floating SC must not compress the chat list"
        );
        assert!(
            !panel.strip.pager.is_visible(),
            "pager stays hidden with a single SC"
        );
        assert_eq!(
            panel.strip.pager.halign(),
            gtk4::Align::Start,
            "pager sits at the bottom-left inside the card"
        );
        assert_eq!(
            panel.strip.pager.parent().and_then(|p| p.last_child()),
            Some(panel.strip.pager.clone().upcast::<gtk4::Widget>()),
            "pager sits below the SC message"
        );
        let fill_first = card_fill(&window, &panel.strip.card);

        // The avatar image arrives (CoverCache): no fade.
        let face = gdk::MemoryTexture::new(
            24,
            24,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(vec![200u8; 24 * 24 * 4]),
            24 * 4,
        );
        panel.strip.avatar.set_custom_image(Some(&face));
        pump(Duration::from_millis(300));
        let avatar = take("avatar image");
        assert_eq!(panel.strip.page.label(), "1/1");
        assert!(!panel.strip.prev.is_sensitive() && !panel.strip.next.is_sensitive());
        assert_eq!(panel.store.n_items(), 61);
        assert!(panel.expiry.borrow().is_some());
        assert!(panel.strip.countdown.has_timer());

        // Continuous adaptive subpixel countdown (~0.5 dev px per redraw,
        // 33..=5000 ms): smooth for a 60 s SC yet well below 240 Hz.
        let ticks_before = panel.strip.countdown.imp().ticks.get();
        pump(Duration::from_millis(1500));
        let countdown_ticks = take("countdown");
        let timer_fires = panel.strip.countdown.imp().ticks.get() - ticks_before;
        eprintln!(
            "sc strip probe: countdown timer_fires={timer_fires} bar_w={} mapped={} has_timer={}",
            panel.strip.countdown.width(),
            panel.strip.countdown.is_mapped(),
            panel.strip.countdown.has_timer()
        );

        // Second SC (long multi-line message), `_JPN` duplicate, then page
        // back and withdraw. Card height stays fixed across 2-line / 1-line
        // while the pager is visible.
        let long_msg =
            "这是一条超过两行长度的醒目留言内容用于验证卡片固定两行高度翻页时不跳动且超长自动省略"
                .to_owned();
        panel.push_sc(&[
            sc_add_msg(2, 2000, 300, long_msg.clone()),
            sc_add_msg(2, 2000, 300, long_msg),
        ]);
        pump(Duration::from_millis(350));
        assert!(
            !panel.strip.root.is_animating() && (panel.strip.root.progress() - 1.0).abs() < 1e-6,
            "second SC slide-in animation must finish cleanly"
        );
        assert_eq!(panel.store.n_items(), 62, "duplicate id adds no row");
        assert!(
            panel.strip.pager.is_visible(),
            "pager appears when 2+ SCs exist"
        );
        assert_eq!(panel.strip.page.label(), "2/2", "new SC is shown");
        let card_height_2line = panel.strip.card.height();
        let fill_second = card_fill(&window, &panel.strip.card);
        assert!(!panel.strip.next.is_sensitive() && panel.strip.prev.is_sensitive());
        panel.strip.prev.emit_clicked();
        pump(Duration::from_millis(200));
        assert_eq!(panel.strip.page.label(), "1/2");
        assert_eq!(
            card_height_2line,
            panel.strip.card.height(),
            "SC card height must stay fixed across 1-line and 2-line messages"
        );
        assert!(!panel.strip.prev.is_sensitive() && panel.strip.next.is_sensitive());
        panel.push_sc(&[LiveScEvent::Delete(vec![2])]);
        pump(Duration::from_millis(200));
        assert!(
            !panel.strip.pager.is_visible(),
            "pager hides again when back to 1 SC"
        );
        assert_eq!(panel.strip.page.label(), "1/1");
        assert!(!panel.strip.prev.is_sensitive() && !panel.strip.next.is_sensitive());
        assert_eq!(panel.store.n_items(), 62, "withdraw keeps the row");
        let paged = take("page + withdraw");

        // Expiry: withdraw card 1 and insert a short 2 s SC to verify expiry
        // hides the card and stops both the countdown timer and slide anim.
        panel.push_sc(&[LiveScEvent::Delete(vec![1]), sc_add(3, 30, 2)]);
        pump(Duration::from_millis(300));
        let t0 = Instant::now();
        while panel.strip.root.is_visible() && t0.elapsed() < Duration::from_secs(4) {
            pump(Duration::from_millis(100));
        }
        let expired_after = t0.elapsed();
        pump(Duration::from_millis(300));
        let after_expiry = take("expiry");
        assert!(!panel.strip.root.is_visible(), "expired card still shown");
        assert!(panel.expiry.borrow().is_none(), "no timer while empty");
        assert!(
            !panel.strip.countdown.has_timer(),
            "no countdown timer while empty"
        );
        assert!(
            !panel.strip.root.is_animating(),
            "no slide animation while empty"
        );
        pump(Duration::from_millis(1000));
        let idle = take("empty idle");
        eprintln!(
            "sc strip probe: gap_first={gap_first} expired_after={expired_after:?} \
             after_expiry={after_expiry:?}"
        );

        // Six SC rows of mixed tiers (recycled rows change tier): no fade.
        for (k, price) in [30, 2000, 100, 50, 1000, 500].into_iter().enumerate() {
            panel.push_sc(&[sc_add(10 + k as u64, price, 30)]);
            pump(Duration::from_millis(300));
        }
        let rows = take("six sc rows");
        // Unmapping stops the countdown timer and animation completely (0 frames).
        panel.strip.root.set_visible(false);
        pump(Duration::from_millis(100));
        assert!(
            !panel.strip.countdown.has_timer(),
            "hidden SC stops countdown timer"
        );
        assert!(
            !panel.strip.root.is_animating(),
            "hidden SC stops slide animation"
        );
        take("hide sc");
        pump(Duration::from_millis(1200));
        let hidden_idle = take("hidden sc idle");
        clock.disconnect(h1);
        clock.disconnect(h2);
        eprintln!("sc strip probe: fill first={fill_first:?} second={fill_second:?}");

        assert_eq!(fill_first, [0x2A, 0x60, 0xB2, 0xFF], "tier 1 fill");
        assert_eq!(fill_second, [0xAB, 0x1A, 0x32, 0xFF], "tier 6 fill");
        assert!((1..=45).contains(&first.0), "first sc: {first:?}");
        assert!(avatar.0 >= 1, "avatar image: {avatar:?}");
        assert!(rows.0 >= 1, "six sc rows: {rows:?}");
        assert!(paged.0 >= 1, "page + withdraw: {paged:?}");
        assert!(
            gap_first < 1.0,
            "strip pushed the list off the bottom: {gap_first}"
        );
        assert!(
            (10..=35).contains(&timer_fires),
            "continuous countdown timer must fire smoothly (~10..=35 in 1.5s for 60s SC): {timer_fires}"
        );
        assert!(
            countdown_ticks.0 <= 45,
            "continuous countdown must stay far below 240 Hz: {countdown_ticks:?}"
        );
        assert_eq!(idle, (0, 0), "an empty strip ran frames");
        assert_eq!(hidden_idle, (0, 0), "a hidden SC ran frames");
        panel.teardown();
    }

    /// RGBA of the card's fill as rendered: left padding, half height
    /// (clear of the rounded corners, the avatar and the text).
    fn card_fill(window: &gtk4::Window, card: &gtk4::Box) -> [u8; 4] {
        let (w, h) = (card.width().max(1), card.height().max(1));
        let snap = gtk4::Snapshot::new();
        gtk4::WidgetPaintable::new(Some(card)).snapshot(&snap, f64::from(w), f64::from(h));
        let Some(node) = snap.to_node() else {
            return [0; 4];
        };
        let bounds = gtk4::graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
        let renderer = window.renderer().expect("renderer");
        let tex = renderer.render_texture(&node, Some(&bounds));
        let stride = tex.width() as usize * 4;
        let mut buf = vec![0u8; stride * tex.height() as usize];
        // Native-endian ARGB32 (premultiplied; the fills are opaque).
        tex.download(&mut buf, stride);
        let o = (tex.height() as usize / 2) * stride + 3 * 4;
        [buf[o + 2], buf[o + 1], buf[o], buf[o + 3]]
    }
}
