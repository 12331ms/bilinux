//! One recommendation card: rounded cover with a duration badge, title,
//! stats row (configurable, see `appearance::CardStat`) and owner (last
//! line). The grid factory binds and unbinds `FeedObject`s onto recycled
//! cards.
//!
//! `FeedCard` itself draws no background: its single child `surface` is the
//! visible card (`.bilinux-feed-card`), inset by [`FEED_CARD_MARGIN`] inside
//! the 296px width request (the whole GridView cell: the feed grid clears
//! libadwaita's child padding). `FeedCard::snapshot` draws the shadow in that
//! margin and applies the hover lift / press scale (shared code in
//! `card_motion`). Motion is one-shot libadwaita animations whose callbacks
//! only `queue_draw`; geometry and timings are in
//! card visual system.
//!
//! With a [`CardMenu`] installed, a secondary click (or the grid's Menu /
//! Shift+F10, see `pages/home.rs` `build_grid`) opens the context menu
//! (稍后再看; plus 内容不感兴趣 / 不想看此UP主 when the menu has a
//! [`DislikeMenu`] and the bound item carries a dislike target). The popover
//! is built lazily once per card and reused.
//!
//! A ranking item shows its position in a badge at the cover's top-left. A
//! "not interested" item (`FeedObject::dislike_state`, which lives on the
//! list item so it survives recycling) is dimmed under a mask with 撤销;
//! the mask swallows clicks and the menu does not open for it.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use bili_api::FeedItem;
use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::appearance::AppearanceState;
use crate::cover_cache::CoverCache;
use crate::feed_model::{
    FEED_CARD_MARGIN, FEED_CELL_WIDTH, FEED_COVER_MIN_WIDTH, cover_size, format_duration,
};
use crate::pages::home::FeedObject;
use crate::widgets::card_motion::{CardMotion, snapshot_media_card};
use crate::widgets::cover_picture::CoverPicture;
use crate::widgets::stats_row::StatsRow;

/// Cover corner radius: card radius minus the 4px card padding.
pub(crate) const COVER_RADIUS: f32 = 10.0;
/// Two-line stand-in measured next to the title; CJK and Latin on each
/// line so it is as tall as any two-line title.
pub(crate) const TITLE_PROBE: &str = "国A\n国A";

/// Whether the dislike mask's swallow gesture claims a press at (`x`, `y`)
/// in `mask` coordinates. Not on 撤销 (or inside it): claiming on the
/// ancestor cancels the button's own click gesture, which emits `clicked`
/// only on release. GtkButton claims that sequence on release, so the grid
/// item's single-click activation (also on release, an ancestor) is
/// cancelled; the grid's activate handler also ignores disliked items.
pub fn mask_claims_press(
    mask: &impl IsA<gtk4::Widget>,
    undo: &impl IsA<gtk4::Widget>,
    x: f64,
    y: f64,
) -> bool {
    !mask
        .pick(x, y, gtk4::PickFlags::DEFAULT)
        .is_some_and(|hit| hit == *undo.upcast_ref() || hit.is_ancestor(undo))
}

/// Context-menu actions of a card (`None` in the grid options: no menu).
#[derive(Clone)]
pub struct CardMenu {
    /// 稍后再看 on the bound item.
    pub on_watch_later: Rc<dyn Fn(&FeedItem)>,
    /// Whether the item is enabled right now (session present); read each
    /// time the menu opens. Also gates the dislike items.
    pub enabled: Rc<dyn Fn() -> bool>,
    /// "Not interested" items and the mask's 撤销 (home recommend only).
    pub dislike: Option<DislikeMenu>,
    /// Cross-window background-open and conditional replace-active hooks.
    pub tab_open: Option<crate::tab_open::TabOpenHooks>,
}

/// Submits a `reason_id` for a list item.
pub type DislikeFn = Rc<dyn Fn(&FeedObject, u8)>;

/// "Not interested" callbacks of a [`CardMenu`]; they get the bound list
/// item, whose `dislike-state` / `dislike-busy` the card follows.
#[derive(Clone)]
pub struct DislikeMenu {
    /// Submit `reason_id` for the item.
    pub on_dislike: DislikeFn,
    /// 撤销 on the mask: cancel the submitted reason.
    pub on_undo: Rc<dyn Fn(&FeedObject)>,
}

/// Menu-item labels, action names and `reason_id`s, in menu order.
const DISLIKE_ITEMS: [(&str, &str, u8); 2] = [
    (
        "内容不感兴趣",
        "dislike-content",
        bili_api::DISLIKE_REASON_CONTENT,
    ),
    ("不想看此UP主", "dislike-up", bili_api::DISLIKE_REASON_UP),
];

mod imp {
    use super::*;

    pub struct FeedCard {
        /// The visible card; FeedCard's only child.
        pub(super) surface: gtk4::Box,
        /// Cover + text column under the dislike mask (dimmed with it).
        pub(super) content: gtk4::Box,
        pub(super) cover: CoverPicture,
        pub(super) placeholder: Cell<bool>,
        pub(super) duration: gtk4::Label,
        /// Leaderboard position badge; hidden unless the item has a rank.
        pub(super) rank: gtk4::Label,
        /// "Not interested" mask over `content`; hidden while normal.
        pub(super) mask: OnceCell<gtk4::Box>,
        /// 撤销 on the mask.
        pub(super) undo: OnceCell<gtk4::Button>,
        /// `notify` handler on the bound `FeedObject` (dislike state / busy);
        /// disconnected on unbind.
        pub(super) item_handler: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) title: gtk4::Label,
        pub(super) owner: gtk4::Label,
        pub(super) stats: StatsRow,
        /// Bound item, kept so a `card-stats` change can rebuild the row.
        pub(super) bound: RefCell<Option<FeedObject>>,
        /// `notify::card-stats` handler on the shared `AppearanceState`;
        /// disconnected in `dispose` so dead cards leave no handler.
        pub(super) stats_handler: RefCell<Option<glib::SignalHandlerId>>,
        /// Owner mid of the bound item; 0 while unbound or when the source
        /// payload carries no owner id (the owner click is a no-op then).
        pub(super) owner_mid: Cell<i64>,
        /// Full URL (with size suffix) requested for this bind cycle; guards
        /// against late arrivals for a different item.
        pub(super) request_url: RefCell<Option<String>>,
        pub(super) request_size: Cell<(u32, u32)>,
        pub(super) cache: RefCell<Option<Rc<CoverCache>>>,
        /// Hover lift / press scale state and animations.
        pub(super) motion: Rc<CardMotion>,
        /// Context-menu callbacks; set once by the grid factory.
        pub(super) menu: RefCell<Option<CardMenu>>,
        /// `card.watch-later`; its enabled state follows `CardMenu::enabled`.
        pub(super) watch_later: RefCell<Option<gio::SimpleAction>>,
        /// `card.dislike-*`, in [`DISLIKE_ITEMS`] order; empty without a
        /// [`DislikeMenu`].
        pub(super) dislike_actions: RefCell<Vec<gio::SimpleAction>>,
        /// The popover's model; rebuilt whenever `(with_tab, with_replace,
        /// with_dislike)` changes.
        pub(super) menu_model: gio::Menu,
        pub(super) menu_shape: Cell<(bool, bool, bool)>,
        /// Lazily built on the first open, reused; unparented in `dispose`.
        pub(super) popover: RefCell<Option<gtk4::PopoverMenu>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FeedCard {
        type ParentType = gtk4::Widget;
        type Type = super::FeedCard;
        const NAME: &'static str = "BilinuxFeedCard";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }

        fn new() -> Self {
            let cover = CoverPicture::new();
            let duration = gtk4::Label::builder()
                .css_classes(["bilinux-duration"])
                .build();
            let title = gtk4::Label::builder()
                .wrap(true)
                .lines(2)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .yalign(0.0)
                .halign(gtk4::Align::Fill)
                .css_classes(["bilinux-feed-title"])
                .build();
            let owner = gtk4::Label::builder()
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .css_classes(["bilinux-feed-caption", "dim-label"])
                .build();
            let rank = gtk4::Label::builder()
                .css_classes(["bilinux-duration", "bilinux-rank"])
                .visible(false)
                .build();
            Self {
                surface: gtk4::Box::new(gtk4::Orientation::Vertical, 0),
                content: gtk4::Box::new(gtk4::Orientation::Vertical, 0),
                cover,
                placeholder: Cell::new(false),
                duration,
                rank,
                mask: OnceCell::new(),
                undo: OnceCell::new(),
                item_handler: RefCell::new(None),
                title,
                owner,
                stats: StatsRow::new(),
                bound: RefCell::new(None),
                stats_handler: RefCell::new(None),
                owner_mid: Cell::new(0),
                request_url: RefCell::new(None),
                request_size: Cell::default(),
                cache: RefCell::new(None),
                motion: CardMotion::new(),
                menu: RefCell::new(None),
                watch_later: RefCell::new(None),
                dislike_actions: RefCell::new(Vec::new()),
                menu_model: gio::Menu::new(),
                menu_shape: Cell::new((false, false, false)),
                popover: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for FeedCard {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("owner-activated")
                        .param_types([i64::static_type(), String::static_type()])
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            self.cover.add_css_class("bilinux-cover");
            self.cover.set_radius(COVER_RADIUS);
            let overlay = gtk4::Overlay::new();
            overlay.set_child(Some(&self.cover));
            self.duration.set_halign(gtk4::Align::End);
            self.duration.set_valign(gtk4::Align::End);
            self.duration.set_margin_bottom(6);
            self.duration.set_margin_end(6);
            overlay.add_overlay(&self.duration);
            // Overlay children do not take part in the size request: the
            // badge never widens the card.
            self.rank.set_halign(gtk4::Align::Start);
            self.rank.set_valign(gtk4::Align::Start);
            self.rank.set_margin_top(6);
            self.rank.set_margin_start(6);
            overlay.add_overlay(&self.rank);

            // Text area: flush with cover edges, 8 top, 4 bottom.
            let body = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .margin_top(8)
                .margin_bottom(4)
                .margin_start(0)
                .margin_end(0)
                .build();
            self.stats.add_css_class("bilinux-feed-caption");
            // The title slot is always two lines tall: a vertically
            // homogeneous stack sizes to a hidden two-line probe in the
            // same style, so a one-line title leaves the stats and owner
            // rows where a two-line title puts them.
            let probe = gtk4::Label::builder()
                .label(TITLE_PROBE)
                .css_classes(["bilinux-feed-title"])
                .build();
            let title_slot = gtk4::Stack::builder()
                .hhomogeneous(false)
                .vhomogeneous(true)
                .build();
            title_slot.add_child(&probe);
            title_slot.add_child(&self.title);
            title_slot.set_visible_child(&self.title);
            body.append(&title_slot);
            body.append(&self.stats);
            body.append(&self.owner);

            // The cover derives its 16:9 height from the assigned width
            // (height-for-width); an AspectFrame would not enforce the
            // ratio in its own size request.
            self.surface.add_css_class("bilinux-feed-card");
            self.surface.add_css_class(crate::theme::MEDIA_CARD);
            self.surface.set_margin_top(FEED_CARD_MARGIN);
            self.surface.set_margin_bottom(FEED_CARD_MARGIN);
            self.surface.set_margin_start(FEED_CARD_MARGIN);
            self.surface.set_margin_end(FEED_CARD_MARGIN);
            self.content.append(&overlay);
            self.content.append(&body);
            let masked = gtk4::Overlay::new();
            masked.set_child(Some(&self.content));
            self.surface.append(&masked);
            self.surface.set_parent(&*obj);

            // The card takes the whole cell (the feed grid clears the child
            // padding) and the margin is inside it: cell width and column
            // count are unchanged (see feed_model tests).
            obj.set_width_request(FEED_CELL_WIDTH);

            // Covers are requested only once the card has a real
            // allocation: on first layout, map fires before the card is
            // allocated, so request_cover's unallocated guard drops
            // that early call and the cover's snapshot callback below
            // issues the first request at the real width. Recycled
            // cards are mapped and allocated at bind time and request
            // directly. All entry points share the request_url de-dup.
            obj.connect_map(|w| w.imp().request_cover());
            self.cover.set_requester(&obj);

            // The owner line is clickable: it opens the UP's upload list
            // instead of the video. Claiming the sequence on press denies
            // the click to the GridView's own gesture, so single-click
            // activate does not fire for the same click.
            let owner_click = gtk4::GestureClick::new();
            {
                let weak = obj.downgrade();
                owner_click.connect_pressed(move |gesture, _, _, _| {
                    let Some(card) = weak.upgrade() else {
                        return;
                    };
                    if card.imp().owner_mid.get() != 0 {
                        gesture.set_state(gtk4::EventSequenceState::Claimed);
                    }
                });
            }
            {
                let weak = obj.downgrade();
                owner_click.connect_released(move |_, _, _, _| {
                    let Some(card) = weak.upgrade() else {
                        return;
                    };
                    let imp = card.imp();
                    let mid = imp.owner_mid.get();
                    let name = imp.owner.label().to_string();
                    if mid != 0 && !name.is_empty() {
                        card.emit_by_name::<()>("owner-activated", &[&mid.to_value(), &name]);
                    }
                });
            }
            self.owner.add_controller(owner_click);

            // Hover also zooms the cover; weak so the closure (owned by
            // the card) does not hold the child.
            let cover = self.cover.downgrade();
            self.motion.install(&*obj, move |value| {
                if let Some(cover) = cover.upgrade() {
                    cover.set_zoom(value);
                }
            });

            // Settings changes rebuild only this card's stats row, once.
            let handler = AppearanceState::get().connect_card_stats_while(&*obj, |card, stats| {
                let imp = card.imp();
                if let Some(bound) = imp.bound.borrow().as_ref() {
                    imp.stats.show_item(stats, bound.item());
                } else if imp.placeholder.get() {
                    imp.reserve_stats(stats);
                }
            });
            *self.stats_handler.borrow_mut() = Some(handler);
        }

        fn dispose(&self) {
            if let Some(handler) = self.stats_handler.borrow_mut().take() {
                AppearanceState::get().disconnect(handler);
            }
            if let Some(handler) = self.item_handler.borrow_mut().take()
                && let Some(bound) = self.bound.borrow().as_ref()
            {
                bound.disconnect(handler);
            }
            self.stop_motion();
            if let Some(popover) = self.popover.borrow_mut().take() {
                popover.popdown();
                if popover.parent().is_some() {
                    popover.unparent();
                }
            }
            self.surface.unparent();
        }
    }

    impl WidgetImpl for FeedCard {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            if self.placeholder.get() {
                self.snapshot_placeholder(snapshot);
                return;
            }
            snapshot_media_card(
                &*self.obj(),
                &self.surface,
                snapshot,
                self.motion.hover(),
                self.motion.press(),
            );
            if let Some(item) = self.bound.borrow().as_ref()
                && !item.cover_displayed()
                && self.cover.has_texture()
            {
                item.mark_cover_displayed();
            }
        }
    }

    impl FeedCard {
        // Measure the same stats line as a real item when it is enabled.
        pub(super) fn reserve_stats(&self, stats: &[crate::appearance::CardStat]) {
            if let Some(&stat) = stats.first() {
                self.stats.set_entries(&[(stat, String::new())]);
            } else {
                self.stats.clear();
            }
        }

        fn snapshot_placeholder(&self, snapshot: &gtk4::Snapshot) {
            use gtk4::{graphene::Rect, gsk::RoundedRect};
            let card = self.obj();
            let Some(cover) = self.cover.compute_bounds(&*card) else {
                return;
            };
            let mut tint = card.color();
            tint.set_alpha(0.12);
            let block = |rect: Rect, radius| {
                snapshot.push_rounded_clip(&RoundedRect::from_rect(rect, radius));
                snapshot.append_color(&tint, &rect);
                snapshot.pop();
            };
            block(cover, COVER_RADIUS);
            let (x, width) = (cover.x(), cover.width());
            let title = cover.y() + cover.height() + 12.0;
            block(Rect::new(x, title, width * 0.87, 12.0), 4.0);
            block(Rect::new(x, title + 18.0, width * 0.64, 12.0), 4.0);
            if let Some(owner) = self.owner.compute_bounds(&*card) {
                let end = owner.y() + owner.height();
                if self.stats.is_visible() {
                    block(Rect::new(x, end - 30.0, 30.0, 30.0), 15.0);
                    block(Rect::new(x + 38.0, end - 28.0, width * 0.38, 10.0), 4.0);
                    block(Rect::new(x + 38.0, end - 12.0, width * 0.54, 10.0), 4.0);
                } else {
                    block(Rect::new(x, end - 12.0, width * 0.42, 10.0), 4.0);
                }
            }
        }

        /// The "not interested" mask: centered notice + 撤销, hidden until
        /// the bound item is disliked. It claims primary presses so a click
        /// on it neither activates the grid item (playback) nor reaches the
        /// owner line underneath. A press on 撤销 is left alone (see
        /// [`super::mask_claims_press`]).
        fn build_mask(&self) {
            let undo = gtk4::Button::builder()
                .label("撤销")
                .css_classes([crate::theme::NEUTRAL_PILL])
                .halign(gtk4::Align::Center)
                .build();
            let mask = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
            let notice = gtk4::Label::builder()
                .label("已不感兴趣")
                .wrap(true)
                .justify(gtk4::Justification::Center)
                .css_classes(["bilinux-feed-title"])
                .build();
            let hint = gtk4::Label::builder()
                .label("将减少此类内容推荐")
                .wrap(true)
                .justify(gtk4::Justification::Center)
                .css_classes(["bilinux-feed-caption", "dim-label"])
                .build();
            let column = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .halign(gtk4::Align::Center)
                .valign(gtk4::Align::Center)
                .vexpand(true)
                .margin_start(12)
                .margin_end(12)
                .build();
            column.append(&notice);
            column.append(&hint);
            undo.set_margin_top(4);
            column.append(&undo);
            mask.append(&column);
            mask.set_halign(gtk4::Align::Fill);
            mask.set_valign(gtk4::Align::Fill);
            mask.set_visible(false);

            let swallow = gtk4::GestureClick::new();
            let weak_undo = undo.downgrade();
            swallow.connect_pressed(move |gesture, _, x, y| {
                let Some(mask) = gesture.widget() else {
                    return;
                };
                let claim = weak_undo
                    .upgrade()
                    .is_none_or(|undo| super::mask_claims_press(&mask, &undo, x, y));
                if claim {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                }
            });
            mask.add_controller(swallow);

            let weak = self.obj().downgrade();
            undo.connect_clicked(move |_| {
                let Some(card) = weak.upgrade() else {
                    return;
                };
                let imp = card.imp();
                let Some(bound) = imp.bound.borrow().clone() else {
                    return;
                };
                let dislike = imp.menu.borrow().as_ref().and_then(|m| m.dislike.clone());
                if let Some(dislike) = dislike
                    && bound.is_disliked()
                    && !bound.dislike_busy()
                {
                    (dislike.on_undo)(&bound);
                }
            });
            let overlay = self
                .content
                .parent()
                .and_downcast::<gtk4::Overlay>()
                .expect("content overlay");
            overlay.add_overlay(&mask);
            self.mask.set(mask).expect("one dislike mask");
            self.undo.set(undo).expect("one undo button");
        }

        /// Show the bound item's dislike state: mask + dimmed content while
        /// disliked, 撤销 insensitive while a request is in flight.
        pub(super) fn sync_dislike(&self) {
            let bound = self.bound.borrow().clone();
            let (disliked, busy) = bound
                .as_ref()
                .map_or((false, false), |o| (o.is_disliked(), o.dislike_busy()));
            if disliked && self.mask.get().is_none() {
                self.build_mask();
            }
            let (Some(mask), Some(undo)) = (self.mask.get(), self.undo.get()) else {
                return;
            };
            if bound.is_some() && !disliked && mask.is_visible() && undo.has_focus() {
                // The focused 撤销 is about to hide after an undo: keep focus
                // on this grid item instead of dropping it (see the
                // focus-chain spec). Not on unbind: the item is going away
                // (refresh / recycling) and the shell's stale-focus reset
                // handles that.
                if self.obj().is_focusable() {
                    self.obj().grab_focus();
                } else if let Some(item) = self.obj().parent() {
                    item.grab_focus();
                }
            }
            mask.set_visible(disliked);
            if disliked {
                self.content.add_css_class("bilinux-feed-dimmed");
                if let Some(popover) = self.popover.borrow().as_ref() {
                    popover.popdown();
                }
            } else {
                self.content.remove_css_class("bilinux-feed-dimmed");
            }
            undo.set_sensitive(!busy);
        }

        /// Rebuild the menu model when the tab-open or dislike sections should
        /// appear or disappear for the bound item / player-window state.
        pub(super) fn sync_menu_model(
            &self,
            with_tab: bool,
            with_replace: bool,
            with_dislike: bool,
        ) {
            let shape = (with_tab, with_replace, with_dislike);
            if self.menu_shape.get() == shape && self.menu_model.n_items() > 0 {
                return;
            }
            self.menu_shape.set(shape);
            self.menu_model.remove_all();
            if with_tab {
                crate::tab_open::append_tab_menu_section(&self.menu_model, "card", with_replace);
            }
            let watch_section = gio::Menu::new();
            watch_section.append(Some("稍后再看"), Some("card.watch-later"));
            self.menu_model.append_section(None, &watch_section);
            if with_dislike {
                let dislike_section = gio::Menu::new();
                for (label, action, _) in DISLIKE_ITEMS {
                    dislike_section.append(Some(label), Some(&format!("card.{action}")));
                }
                self.menu_model.append_section(None, &dislike_section);
            }
        }

        /// Stop every animation (no further callbacks) and return hover /
        /// press / zoom / fade to rest. Recycled cards start clean.
        pub(super) fn stop_motion(&self) {
            self.motion.stop();
            self.cover.reset_motion();
        }

        /// Use the inner cover width on every path so the card padding
        /// cannot push recycled cards into another CDN bucket (bind and
        /// map entry points, for recycled cards that already hold a real
        /// allocation). First-layout and resize requests come from the
        /// cover's snapshot callback instead; see `request_cover_at`.
        /// Scale changes alone do not re-request (by design).
        pub(super) fn request_cover(&self) {
            let obj = self.obj();
            // width_request is FEED_CELL_WIDTH, so any real
            // allocation is at least this wide; a smaller width means
            // the card has not been allocated yet — wait for the
            // cover's snapshot report instead of requesting at a
            // guessed size. Using a 400px floor here would leave a
            // 296-wide card stuck as "unallocated" forever.
            if obj.width() < FEED_CELL_WIDTH {
                return;
            }
            self.request_cover_at(self.cover.width());
        }

        /// Snapshot-time request at the cover widget's own width — the
        /// authoritative first-layout and resize path, driven by
        /// `CoverPicture` reporting its size while drawing.
        pub(crate) fn request_cover_at(&self, cover_w: i32) {
            // The cover is inset by the card margins and padding, so its
            // floor is FEED_COVER_MIN_WIDTH; anything narrower is a
            // transient allocation, not a real card width.
            if cover_w < FEED_COVER_MIN_WIDTH {
                return;
            }
            self.request_at(cover_w.min(1280));
        }

        /// Shared tail of every entry point: build the URL for `logical`
        /// and fetch it unless this bind cycle already requested the
        /// same URL.
        fn request_at(&self, logical: i32) {
            let obj = self.obj();
            let Some(cache) = self.cache.borrow().clone() else {
                return;
            };
            let scale = crate::cover_cache::widget_scale(&*obj);
            let (w, h) = cover_size(logical, scale);
            if self.request_size.replace((w, h)) == (w, h) {
                return;
            }
            let url = {
                let bound = self.bound.borrow();
                let Some(item) = bound.as_ref() else {
                    return;
                };
                bili_api::cover_url(&item.item().cover, w, h)
            };
            *self.request_url.borrow_mut() = Some(url.clone());
            let card: &super::FeedCard = &obj;
            cache.request(&url, card);
        }
    }
}

glib::wrapper! {
    pub struct FeedCard(ObjectSubclass<imp::FeedCard>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl FeedCard {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Show or hide the owner line (single-UP pages hide it: every card
    /// would repeat the same name).
    pub fn set_show_owner(&self, show: bool) {
        self.imp().owner.set_visible(show);
    }

    pub(crate) fn has_visible_stats(&self) -> bool {
        self.imp().stats.is_visible()
    }

    /// Emitted when the user clicks the owner line of a bound card.
    #[allow(clippy::type_complexity)] // glib connect_local callback: Fn(&Self, i64, &str)
    pub fn connect_owner_activated<F: Fn(&Self, i64, &str) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("owner-activated", false, move |values| {
            let card = values[0].get::<FeedCard>().expect("card arg");
            let mid = values[1].get::<i64>().expect("mid arg");
            let name = values[2].get::<&str>().expect("name arg");
            f(&card, mid, name);
            None
        })
    }

    /// Install the context menu (once, from the grid factory's setup): a
    /// secondary click opens it at the pointer. The gesture runs in the
    /// capture phase and claims the sequence, so the grid never activates
    /// the card for it; the press animation only listens to the primary
    /// button and is not involved.
    pub fn set_menu(&self, menu: CardMenu) {
        let imp = self.imp();
        if imp.menu.borrow().is_some() {
            return;
        }
        *imp.menu.borrow_mut() = Some(menu);

        if let Some(hooks) = imp.menu.borrow().as_ref().and_then(|m| m.tab_open.clone()) {
            let weak_guard = self.downgrade();
            let weak_fire = self.downgrade();
            crate::tab_open::install_middle_click(
                self,
                move || {
                    weak_guard.upgrade().is_some_and(|card| {
                        card.imp().bound.borrow().as_ref().is_some_and(|bound| {
                            !bound.is_disliked()
                                && crate::tab_open::spec_from_feed_item(bound.item()).is_some()
                        })
                    })
                },
                move || {
                    let Some(card) = weak_fire.upgrade() else {
                        return;
                    };
                    let Some(bound) = card.imp().bound.borrow().clone() else {
                        return;
                    };
                    if bound.is_disliked() {
                        return;
                    }
                    if let Some(spec) = crate::tab_open::spec_from_feed_item(bound.item()) {
                        hooks.open_background(spec);
                    }
                },
            );
        }
        let click = gtk4::GestureClick::new();
        click.set_button(gdk::BUTTON_SECONDARY);
        click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let weak = self.downgrade();
            click.connect_pressed(move |gesture, _, x, y| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if let Some(card) = weak.upgrade() {
                    card.popup_menu(Some((x, y)));
                }
            });
        }
        self.add_controller(click);
    }

    // Only a card whose menu actually opens needs a GAction group.
    fn ensure_menu_actions(&self) {
        let imp = self.imp();
        if imp.watch_later.borrow().is_some() {
            return;
        }
        let group = gio::SimpleActionGroup::new();
        let action = gio::SimpleAction::new("watch-later", None);
        {
            let weak = self.downgrade();
            action.connect_activate(move |_, _| {
                let Some(card) = weak.upgrade() else {
                    return;
                };
                let imp = card.imp();
                let Some(bound) = imp.bound.borrow().clone() else {
                    return;
                };
                let Some(menu) = imp.menu.borrow().clone() else {
                    return;
                };
                (menu.on_watch_later)(bound.item());
            });
        }
        group.add_action(&action);
        *imp.watch_later.borrow_mut() = Some(action);
        if imp
            .menu
            .borrow()
            .as_ref()
            .is_some_and(|m| m.dislike.is_some())
        {
            let mut actions = Vec::new();
            for (_, name, reason) in DISLIKE_ITEMS {
                let action = gio::SimpleAction::new(name, None);
                let weak = self.downgrade();
                action.connect_activate(move |_, _| {
                    let Some(card) = weak.upgrade() else {
                        return;
                    };
                    let imp = card.imp();
                    let Some(bound) = imp.bound.borrow().clone() else {
                        return;
                    };
                    let dislike = imp.menu.borrow().as_ref().and_then(|m| m.dislike.clone());
                    if let Some(dislike) = dislike
                        && !bound.is_disliked()
                        && !bound.dislike_busy()
                    {
                        (dislike.on_dislike)(&bound, reason);
                    }
                });
                group.add_action(&action);
                actions.push(action);
            }
            *imp.dislike_actions.borrow_mut() = actions;
        }
        let tab_open = imp.menu.borrow().as_ref().and_then(|m| m.tab_open.clone());
        if let Some(hooks) = tab_open {
            {
                let action = gio::SimpleAction::new("open-bg", None);
                let weak = self.downgrade();
                let hooks = hooks.clone();
                action.connect_activate(move |_, _| {
                    let Some(card) = weak.upgrade() else {
                        return;
                    };
                    let Some(bound) = card.imp().bound.borrow().clone() else {
                        return;
                    };
                    if bound.is_disliked() {
                        return;
                    }
                    if let Some(spec) = crate::tab_open::spec_from_feed_item(bound.item()) {
                        hooks.open_background(spec);
                    }
                });
                group.add_action(&action);
            }
            {
                let action = gio::SimpleAction::new("replace-active", None);
                let weak = self.downgrade();
                let hooks = hooks.clone();
                action.connect_activate(move |_, _| {
                    let Some(card) = weak.upgrade() else {
                        return;
                    };
                    let Some(bound) = card.imp().bound.borrow().clone() else {
                        return;
                    };
                    if bound.is_disliked() {
                        return;
                    }
                    if let Some(spec) = crate::tab_open::spec_from_feed_item(bound.item()) {
                        hooks.replace_active(spec);
                    }
                });
                group.add_action(&action);
            }
        }
        self.insert_action_group("card", Some(&group));
    }

    /// Open the context menu at `at` (card coordinates) or the card's
    /// center. No-op without a menu or a bound item, and for a disliked
    /// item.
    pub fn popup_menu(&self, at: Option<(f64, f64)>) {
        let imp = self.imp();
        let Some(menu) = imp.menu.borrow().clone() else {
            return;
        };
        let Some(bound) = imp.bound.borrow().clone() else {
            return;
        };
        if bound.is_disliked() {
            return;
        }
        self.ensure_menu_actions();
        let enabled = (menu.enabled)();
        if let Some(action) = imp.watch_later.borrow().as_ref() {
            action.set_enabled(enabled);
        }
        let with_dislike = menu.dislike.is_some() && bound.item().dislike.is_some();
        for action in imp.dislike_actions.borrow().iter() {
            action.set_enabled(enabled && !bound.dislike_busy());
        }
        let with_tab =
            menu.tab_open.is_some() && crate::tab_open::spec_from_feed_item(bound.item()).is_some();
        let with_replace = with_tab
            && menu
                .tab_open
                .as_ref()
                .is_some_and(crate::tab_open::TabOpenHooks::can_replace_active);
        imp.sync_menu_model(with_tab, with_replace, with_dislike);
        let popover = imp
            .popover
            .borrow_mut()
            .get_or_insert_with(|| {
                let popover = gtk4::PopoverMenu::from_model(Some(&imp.menu_model));
                popover.set_has_arrow(false);
                popover.set_halign(gtk4::Align::Start);
                popover.set_parent(self);
                popover
            })
            .clone();
        let (x, y) = at.unwrap_or_else(|| {
            (
                f64::from(self.width()) / 2.0,
                f64::from(self.height()) / 2.0,
            )
        });
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.popup();
    }

    pub(crate) fn bind_placeholder(&self) {
        self.imp().placeholder.set(true);
        self.set_can_target(false);
        self.imp()
            .reserve_stats(&AppearanceState::get().card_stats());
        self.queue_draw();
    }

    pub fn bind(&self, item: &FeedObject, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        if imp.placeholder.replace(false) {
            self.set_can_target(true);
            self.queue_draw();
        }
        if let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
        imp.stop_motion();
        let data = item.item();
        if imp.title.label() != data.title.as_str() {
            imp.title.set_label(&data.title);
        }
        if imp.owner.label() != data.owner_name.as_str() {
            imp.owner.set_label(&data.owner_name);
        }
        imp.owner_mid.set(data.owner_mid);
        imp.stats
            .show_item(&AppearanceState::get().card_stats(), data);
        self.disconnect_item();
        *imp.bound.borrow_mut() = Some(item.clone());
        {
            let weak = self.downgrade();
            let handler = item.connect_notify_local(None, move |_, _| {
                if let Some(card) = weak.upgrade() {
                    card.imp().sync_dislike();
                }
            });
            *imp.item_handler.borrow_mut() = Some(handler);
        }
        imp.sync_dislike();
        match data.rank {
            Some(rank) => {
                let text = rank.to_string();
                if imp.rank.label() != text.as_str() {
                    imp.rank.set_label(&text);
                }
                if rank <= 3 {
                    imp.rank.add_css_class("bilinux-rank-top");
                } else {
                    imp.rank.remove_css_class("bilinux-rank-top");
                }
                imp.rank.set_visible(true);
            }
            None => imp.rank.set_visible(false),
        }
        let dur = format_duration(data.duration);
        if imp.duration.label() != dur.as_str() {
            imp.duration.set_label(&dur);
        }
        imp.request_size.set((0, 0));
        if let Some((texture, size)) = item.displayed_cover() {
            // A replacement can be bound before it has a usable allocation.
            // Keep the old image visible through any resolution upgrade.
            cache.touch(&bili_api::cover_url(&data.cover, size.0, size.1));
            imp.cover.set_texture_immediate(&texture);
            imp.request_size.set(size);
        } else {
            imp.cover.set_texture(None);
            if item.cover_displayed() {
                imp.cover.finish_fade();
            }
        }
        imp.cover.forget_reported_width();
        *imp.request_url.borrow_mut() = None;
        *imp.cache.borrow_mut() = Some(Rc::clone(cache));
        if self.is_mapped() {
            imp.request_cover();
        }
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        if imp.placeholder.replace(false) {
            self.set_can_target(true);
            self.queue_draw();
        }
        if let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
        imp.stop_motion();
        *imp.request_url.borrow_mut() = None;
        *imp.cache.borrow_mut() = None;
        imp.owner_mid.set(0);
        imp.cover.set_texture(None);
        imp.title.set_label("");
        imp.owner.set_label("");
        imp.stats.clear();
        self.disconnect_item();
        *imp.bound.borrow_mut() = None;
        imp.sync_dislike();
        imp.rank.set_visible(false);
        imp.rank.set_label("");
        imp.duration.set_label("");
    }

    /// Drop the `notify` handler on the bound item (before it changes).
    fn disconnect_item(&self) {
        let imp = self.imp();
        if let Some(handler) = imp.item_handler.borrow_mut().take()
            && let Some(bound) = imp.bound.borrow().as_ref()
        {
            bound.disconnect(handler);
        }
    }

    /// Reject late results from previous bindings without copying the URL.
    pub fn wants_cover(&self, url: &str) -> bool {
        self.imp().request_url.borrow().as_deref() == Some(url)
    }

    pub fn set_cover(&self, texture: &gdk::Texture) {
        let imp = self.imp();
        if let Some(item) = imp.bound.borrow().as_ref() {
            item.remember_cover(texture, imp.request_size.get());
        }
        imp.cover.set_texture(Some(texture));
    }
}

impl Default for FeedCard {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::CardStat;
    use crate::feed_model::{GRID_CELL_EXTRA, max_columns_for_grid_width};
    use libadwaita as adw;

    // GDK_BACKEND=x11 xvfb-run -a cargo test -p bilinux feed_card -- --ignored --test-threads=1
    // One test: GTK may only be initialised on one thread per process, and
    // libtest runs each test on its own thread.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn feed_card_widget_checks() {
        adw::init().expect("display");
        stopped_grid_preserves_covers();
        recycled_cover_keeps_its_first_display();
        all_stats_fit_the_minimum_card_width();
        unbind_resets_motion();
        feed_grid_cells_match_column_math();
        one_line_title_keeps_two_line_height();
        card_menu_follows_session_and_bound_item();
        tab_focus_finds_the_card_for_the_menu_key();
        rank_badge_keeps_the_card_width();
        dislike_mask_follows_the_item_across_recycling();
        dislike_menu_items_follow_menu_and_item();
        mask_leaves_undo_presses_to_the_button();
    }

    /// A real-size disliked card: the swallow gesture must not claim a
    /// press on 撤销 (that cancels the button's click, 2026-11-23 上屏),
    /// but still claims one elsewhere on the mask.
    fn mask_leaves_undo_presses_to_the_button() {
        crate::theme::install();
        crate::pages::home::install_css();
        let cache = test_cache();
        let window = gtk4::Window::new();
        window.set_default_size(FEED_CELL_WIDTH, -1);
        let card = FeedCard::new();

        card.set_valign(gtk4::Align::Start);
        let item = FeedObject::new(test_item("BVm", None, true));
        card.bind(&item, &cache);
        item.set_dislike_state(bili_api::DISLIKE_REASON_CONTENT);
        window.set_child(Some(&card));
        window.present();
        let imp = card.imp();
        let mask = imp.mask.get().unwrap();
        let undo = imp.undo.get().unwrap();
        assert!(undo.has_css_class(crate::theme::NEUTRAL_PILL));
        let ctx = glib::MainContext::default();
        for _ in 0..400 {
            while ctx.iteration(false) {}
            if mask.height() > 0 && undo.width() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(mask.is_visible() && mask.height() > 0, "mask laid out");
        let bounds = undo.compute_bounds(mask).expect("undo bounds");
        let (cx, cy) = (
            f64::from(bounds.x() + bounds.width() / 2.0),
            f64::from(bounds.y() + bounds.height() / 2.0),
        );
        assert!(
            !mask_claims_press(mask, undo, cx, cy),
            "press on 撤销 claimed by the mask"
        );
        // Top-left corner of the mask: far from the centred column.
        assert!(
            mask_claims_press(mask, undo, 4.0, 4.0),
            "press elsewhere on the mask not claimed"
        );
        card.unbind();
        window.destroy();
    }

    fn test_item(bvid: &str, rank: Option<u32>, dislike: bool) -> FeedItem {
        FeedItem {
            bvid: bvid.into(),
            cid: 0,
            title: String::new(),
            owner_name: String::new(),
            owner_mid: 0,
            cover: String::new(),
            duration: 0,
            view: 0,
            danmaku: None,
            like: None,
            pubdate: 0,
            rank,
            dislike: dislike.then(|| {
                Box::new(bili_api::DislikeTarget {
                    aid: 1,
                    goto: "av".into(),
                    track_id: "t".into(),
                    mid: 2,
                })
            }),
        }
    }

    /// No network: the card stays unmapped, so bind requests no cover.
    fn test_cache() -> Rc<CoverCache> {
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        CoverCache::new(client)
    }

    fn stopped_grid_preserves_covers() {
        use crate::pages::home::GridOptions;
        use crate::pages::settings::tests::settle;
        use crate::widgets::feed_grid_view::FeedGridView;
        crate::theme::install();
        crate::pages::home::install_css();
        let cache = test_cache();
        let texture: gdk::Texture = gdk::MemoryTexture::new(
            1,
            1,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_static(&[255; 4]),
            4,
        )
        .upcast();
        let items = crate::pages::home::RecommendationItems::new();
        let settings = gtk4::Settings::default().unwrap();
        let animations = settings.is_gtk_enable_animations();
        settings.set_gtk_enable_animations(true);
        let objects: Vec<_> = (0..228)
            .map(|i| {
                let mut data = test_item(&format!("BV{i}"), None, false);
                data.cover = format!("test-{i}");
                data.title = format!("Test {i}");
                for width in [320, 480, 672, 960, 1280] {
                    cache.insert_test_texture(
                        &bili_api::cover_url(&data.cover, width, width * 9 / 16),
                        texture.clone(),
                    );
                }
                FeedObject::new(data)
            })
            .collect();
        items.replace_loading(&objects[..180]);
        let grid = FeedGridView::new(
            &items.store,
            &cache,
            GridOptions {
                on_owner: None,
                hide_owner: false,
                card_menu: None,
            },
        );
        grid.set_max_columns(5);
        let scroll = gtk4::ScrolledWindow::builder()
            .child(&grid)
            .overlay_scrolling(false)
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .build();
        let window = gtk4::Window::builder()
            .default_width(1800)
            .default_height(950)
            .child(&scroll)
            .build();
        window.present();
        settle(350);
        let adj = scroll.vadjustment();
        adj.set_value(adj.upper() - adj.page_size() - 100.0);
        settle(600);
        let edge = adj.value();
        items.replace_loading(&objects[180..195]);
        settle(100);
        assert!(
            (adj.value() - edge).abs() <= 2.0,
            "append moved viewport from {edge} to {}",
            adj.value()
        );
        let clock = window.frame_clock().unwrap();
        let samples = Rc::new(RefCell::new(Vec::new()));
        let frames = samples.clone();
        let observed = grid.clone();
        let handler = clock.connect_after_paint(move |_| {
            let mut child = observed.first_child();
            let mut cards = Vec::new();
            while let Some(c) = child {
                child = c.next_sibling();
                if let Ok(card) = c.downcast::<FeedCard>()
                    && card.is_mapped()
                    && let Some(item) = card.imp().bound.borrow().clone()
                    && let Some(bounds) = card.compute_bounds(&observed)
                    // GTK also maps the next row exactly at the lower edge.
                    && bounds.y() < observed.height() as f32
                    && bounds.y() + bounds.height() > 0.0
                {
                    let cover = &card.imp().cover;
                    cards.push((item, bounds.y(), cover.has_texture(), cover.test_opacity()));
                }
            }
            frames.borrow_mut().push(cards);
        });
        // Scroll into newly appended cards. Another response lands after
        // they have appeared. Sample every paint, including the fade tail.
        adj.set_value(adj.upper() - adj.page_size());
        settle(500);
        let stopped = adj.value();
        assert!(stopped > 0.0);
        let landing = samples.borrow().len();
        items.replace_loading(&objects[195..213]);
        settle(850);
        clock.disconnect(handler);
        let samples = samples.borrow();
        assert!(
            landing > 1 && samples.len() > landing,
            "expected paints across pagination"
        );
        let mut last = std::collections::HashMap::new();
        let baseline = &samples[landing - 1];
        assert!(baseline.len() >= 10);
        for (i, cards) in samples.iter().enumerate() {
            if i >= landing {
                assert_eq!(cards.len(), baseline.len());
            }
            for (item, y, textured, opacity) in cards {
                assert!(textured, "cover lost on frame {i}");
                let previous = last
                    .insert(item.item().bvid.clone(), *opacity)
                    .unwrap_or(0.0);
                assert!(
                    *opacity >= previous,
                    "opacity dropped on frame {i} from {previous} to {opacity}"
                );
                if i >= landing {
                    let before = baseline
                        .iter()
                        .find(|(o, ..)| o == item)
                        .expect("visible video changed");
                    assert!((before.1 - y).abs() <= 2.0, "card jumped on frame {i}");
                    assert_eq!(*opacity, 1.0, "settled cover flashed");
                }
            }
        }
        assert!((adj.value() - stopped).abs() <= 2.0);
        let frame = clock.frame_counter();
        settle(300);
        assert_eq!(clock.frame_counter(), frame, "stopped grid must stay idle");
        // A 5-column grid with three videos in its last row needs two
        // placeholders there and five more underneath.
        items.show_loading(&grid);
        items.show_loading(&grid);
        assert_eq!(items.store.n_items(), 220);
        settle(100);
        adj.set_value(adj.upper() - adj.page_size());
        settle(600);
        let edge = adj.value();
        let positions = || {
            let mut child = grid.first_child();
            let mut result = Vec::new();
            while let Some(cell) = child {
                child = cell.next_sibling();
                if let Ok(card) = cell.downcast::<FeedCard>()
                    && card.is_mapped()
                    && let Some(bounds) = card.compute_bounds(&grid)
                    && bounds.y() < grid.height() as f32
                    && bounds.y() + bounds.height() > 0.0
                {
                    let imp = card.imp();
                    if imp.placeholder.get() {
                        assert!(imp.bound.borrow().is_none());
                        assert!(imp.cache.borrow().is_none());
                        assert!(!card.can_target());
                        assert!(!imp.cover.has_texture());
                    } else {
                        assert!(card.can_target());
                    }
                    result.push((
                        bounds.x(),
                        bounds.y(),
                        bounds.height(),
                        imp.bound.borrow().clone(),
                    ));
                }
            }
            result
        };
        let before = positions();
        assert_eq!(before.iter().filter(|v| v.3.is_none()).count(), 7);
        let frame = clock.frame_counter();
        settle(220);
        assert_eq!(
            clock.frame_counter(),
            frame,
            "loading placeholders painted while idle"
        );
        items.replace_loading(&objects[213..]);
        settle(400);
        assert_eq!(items.store.n_items(), 228);
        assert!(
            (adj.value() - edge).abs() <= 2.0,
            "replacing loading row moved grid from {edge} to {}",
            adj.value()
        );
        let after = positions();
        for (x, y, height, video) in before {
            let (_, _, new_height, replacement) = after
                .iter()
                .find(|v| v.0 == x && (v.1 - y).abs() <= 2.0)
                .expect("slot moved");
            assert_eq!(*new_height, height);
            assert!(replacement.is_some());
            if video.is_some() {
                assert_eq!(
                    video.as_ref(),
                    replacement.as_ref(),
                    "existing video changed"
                );
            }
        }
        items.show_loading(&grid);
        assert_eq!(items.store.n_items(), 235);
        grid.set_max_columns(4);
        items.show_loading(&grid);
        assert_eq!(items.store.n_items(), 232, "one row at four columns");
        items.replace_loading(&[]);
        assert_eq!(
            items.store.n_items(),
            228,
            "failure removes only placeholders"
        );
        settings.set_gtk_enable_animations(animations);
        window.destroy();
    }

    fn recycled_cover_keeps_its_first_display() {
        use crate::pages::settings::tests::settle;
        crate::theme::install();
        let settings = gtk4::Settings::default().unwrap();
        let animations = settings.is_gtk_enable_animations();
        settings.set_gtk_enable_animations(true);
        let cache = test_cache();
        let texture: gdk::Texture = gdk::MemoryTexture::new(
            1,
            1,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_static(&[255; 4]),
            4,
        )
        .upcast();
        let base = "cached-feed-cover";
        for width in [320, 480, 672, 960, 1280] {
            cache.insert_test_texture(
                &bili_api::cover_url(base, width, width * 9 / 16),
                texture.clone(),
            );
        }
        let mut data = test_item("BVrecycle", None, false);
        data.cover = base.into();
        let item = FeedObject::new(data);
        let card = FeedCard::new();
        card.set_valign(gtk4::Align::Start);
        card.bind(&item, &cache);
        let window = gtk4::Window::builder()
            .default_width(FEED_CELL_WIDTH)
            .default_height(400)
            .child(&card)
            .build();
        window.present();
        settle(80);
        assert!(card.imp().cover.has_texture(), "cached cover loaded");
        assert!(
            card.imp().cover.test_opacity() < 1.0,
            "first display still fades"
        );
        settle(350);
        assert_eq!(card.imp().cover.test_opacity(), 1.0);
        card.unbind();
        card.bind(&item, &cache);
        settle(50);
        assert_eq!(
            card.imp().cover.test_opacity(),
            1.0,
            "recycling a displayed item must not flash its cached cover"
        );
        let replacement = FeedCard::new();
        replacement.bind(&item, &cache);
        window.set_child(Some(&replacement));
        settle(50);
        assert_eq!(
            replacement.imp().cover.test_opacity(),
            1.0,
            "a different recycled widget must also preserve the item's displayed cover"
        );
        // A fresh empty cache simulates eviction during a widget handoff.
        // Even before allocation, the live displayed texture can be reused.
        let handoff = FeedCard::new();
        let empty = test_cache();
        handoff.bind(&item, &empty);
        assert!(
            handoff.imp().cover.has_texture(),
            "live cover lost on handoff"
        );
        window.set_child(Some(&handoff));
        settle(50);
        assert!(
            handoff.imp().request_url.borrow().is_none(),
            "same-size handoff fetched again"
        );
        assert_eq!(handoff.imp().cover.test_opacity(), 1.0);
        window.set_child(None::<&gtk4::Widget>);
        handoff.unbind();
        handoff.bind(&FeedObject::new(test_item("BVother", None, false)), &cache);
        assert!(
            !handoff.imp().cover.has_texture(),
            "unrelated item inherited the cover"
        );
        handoff.unbind();
        replacement.unbind();
        window.destroy();
        settings.set_gtk_enable_animations(animations);
    }

    /// The rank badge sits on the cover overlay: the card keeps its
    /// minimum width; top three get the accent class; recycling onto an
    /// unranked item hides it.
    fn rank_badge_keeps_the_card_width() {
        crate::pages::home::install_css();
        let cache = test_cache();
        let card = FeedCard::new();
        let imp = card.imp();
        let (plain_min, _, _, _) = card.measure(gtk4::Orientation::Horizontal, -1);
        card.bind(&FeedObject::new(test_item("BV1", Some(100), false)), &cache);
        assert!(imp.rank.is_visible());
        assert_eq!(imp.rank.label(), "100");
        assert!(!imp.rank.has_css_class("bilinux-rank-top"));
        let (ranked_min, _, _, _) = card.measure(gtk4::Orientation::Horizontal, -1);
        assert_eq!(ranked_min, plain_min, "badge widened the card");
        assert_eq!(ranked_min, FEED_CELL_WIDTH);
        card.unbind();
        assert!(!imp.rank.is_visible());
        card.bind(&FeedObject::new(test_item("BV2", Some(1), false)), &cache);
        assert!(imp.rank.has_css_class("bilinux-rank-top"));
        card.unbind();
        card.bind(&FeedObject::new(test_item("BV3", None, false)), &cache);
        assert!(!imp.rank.is_visible(), "unranked item shows no badge");
        card.unbind();
    }

    /// The dislike state lives on the list item: the mask follows it while
    /// bound, a recycled card bound to another item drops it, and binding
    /// the disliked item again brings it back.
    fn dislike_mask_follows_the_item_across_recycling() {
        let cache = test_cache();
        let card = FeedCard::new();
        let imp = card.imp();
        let a = FeedObject::new(test_item("BVa", None, true));
        let b = FeedObject::new(test_item("BVb", None, true));
        card.bind(&a, &cache);
        assert!(imp.mask.get().is_none(), "normal cards need no mask");
        a.set_dislike_state(bili_api::DISLIKE_REASON_CONTENT);
        let mask = imp.mask.get().unwrap();
        let undo = imp.undo.get().unwrap();
        assert!(mask.is_visible(), "notify shows the mask");
        assert!(imp.content.has_css_class("bilinux-feed-dimmed"));
        a.set_dislike_busy(true);
        assert!(!undo.is_sensitive(), "busy: 撤销 insensitive");
        a.set_dislike_busy(false);
        assert!(undo.is_sensitive());

        card.unbind();
        assert!(!mask.is_visible(), "unbound card is clean");
        card.bind(&b, &cache);
        assert!(!mask.is_visible(), "recycled onto a normal item");
        assert!(!imp.content.has_css_class("bilinux-feed-dimmed"));
        // The old item's changes no longer reach this card.
        a.set_dislike_state(0);
        a.set_dislike_state(bili_api::DISLIKE_REASON_UP);
        assert!(!mask.is_visible());
        card.unbind();

        card.bind(&a, &cache);
        assert!(mask.is_visible(), "state kept on the item");
        a.set_dislike_state(0);
        assert!(!mask.is_visible(), "undo restores the card");
        card.unbind();
    }

    /// The two dislike items appear only with a dislike menu and an item
    /// that has a target; disabled without a session; a disliked item opens
    /// no menu; activation passes the bound item and reason.
    fn dislike_menu_items_follow_menu_and_item() {
        let logged_in = Rc::new(Cell::new(false));
        let picked: Rc<RefCell<Vec<(String, u8)>>> = Rc::default();
        let card = FeedCard::new();
        card.set_menu(CardMenu {
            on_watch_later: Rc::new(|_: &FeedItem| {}),
            enabled: {
                let logged_in = Rc::clone(&logged_in);
                Rc::new(move || logged_in.get())
            },
            dislike: Some(DislikeMenu {
                on_dislike: {
                    let picked = Rc::clone(&picked);
                    Rc::new(move |obj: &FeedObject, reason| {
                        picked.borrow_mut().push((obj.item().bvid.clone(), reason));
                    })
                },
                on_undo: Rc::new(|_: &FeedObject| {}),
            }),
            tab_open: None,
        });
        let imp = card.imp();
        let window = gtk4::Window::new();
        window.set_child(Some(&card));
        window.present();

        // An item without a dislike target: only the watch-later section.
        let plain = FeedObject::new(test_item("BVp", None, false));
        *imp.bound.borrow_mut() = Some(plain);
        card.popup_menu(None);
        assert_eq!(imp.menu_model.n_items(), 1);
        assert_eq!(
            imp.menu_model
                .item_link(0, gio::MENU_LINK_SECTION)
                .expect("watch section")
                .n_items(),
            1
        );
        card.unbind();

        let item = FeedObject::new(test_item("BVd", None, true));
        *imp.bound.borrow_mut() = Some(item.clone());
        card.popup_menu(None);
        assert_eq!(
            imp.menu_model.n_items(),
            2,
            "watch-later section + dislike section"
        );
        assert_eq!(
            imp.menu_model
                .item_link(0, gio::MENU_LINK_SECTION)
                .expect("watch section")
                .n_items(),
            1
        );
        assert_eq!(
            imp.menu_model
                .item_link(1, gio::MENU_LINK_SECTION)
                .expect("dislike section")
                .n_items(),
            2
        );
        let actions = imp.dislike_actions.borrow().clone();
        assert_eq!(actions.len(), 2);
        assert!(
            actions.iter().all(|a| !a.is_enabled()),
            "logged out: disabled"
        );
        logged_in.set(true);
        card.popup_menu(None);
        assert!(actions.iter().all(|a| a.is_enabled()));
        actions[1].activate(None);
        assert_eq!(
            picked.borrow().as_slice(),
            [("BVd".to_owned(), bili_api::DISLIKE_REASON_UP)]
        );
        card.unbind();

        // Disliked: the menu stays shut.
        // (Not `bind`: the card is mapped, bind would request a cover.)
        item.set_dislike_state(bili_api::DISLIKE_REASON_CONTENT);
        *imp.bound.borrow_mut() = Some(item);
        let popover = imp.popover.borrow().clone().expect("popover built");
        popover.popdown();
        card.popup_menu(None);
        assert!(!popover.is_visible(), "disliked item opens no menu");
        card.unbind();
        window.destroy();
    }

    /// Tab into a grid lands on a list item widget; the menu-key handler
    /// resolves that to its `FeedCard` (`home::focused_card`).
    fn tab_focus_finds_the_card_for_the_menu_key() {
        let (window, grid) = card_grid_window(1141, true);
        // Presenting may already focus the first item; Tab then moves on.
        assert!(grid.child_focus(gtk4::DirectionType::TabForward));
        let ctx = glib::MainContext::default();
        while ctx.iteration(false) {}
        let focus = gtk4::prelude::GtkWindowExt::focus(&window).expect("focus");
        let card = crate::pages::home::focused_card(&grid).expect("focused card");
        assert_eq!(focus.first_child().and_downcast::<FeedCard>(), Some(card));
        window.destroy();
    }

    /// The menu's 稍后再看 is enabled per `CardMenu::enabled` at open time
    /// and activates with the bound item; unbinding closes the popover.
    fn card_menu_follows_session_and_bound_item() {
        let logged_in = Rc::new(Cell::new(false));
        let picked: Rc<RefCell<Vec<String>>> = Rc::default();
        let card = FeedCard::new();
        card.set_menu(CardMenu {
            on_watch_later: {
                let picked = Rc::clone(&picked);
                Rc::new(move |item: &FeedItem| picked.borrow_mut().push(item.bvid.clone()))
            },
            enabled: {
                let logged_in = Rc::clone(&logged_in);
                Rc::new(move || logged_in.get())
            },
            dislike: None,
            tab_open: None,
        });
        let imp = card.imp();
        // Unbound: no popover is built.
        card.popup_menu(None);
        assert!(imp.popover.borrow().is_none());
        assert!(imp.watch_later.borrow().is_none());

        *imp.bound.borrow_mut() = Some(FeedObject::new(test_item("BV1GJ411x7h7", None, false)));
        let window = gtk4::Window::new();
        window.set_child(Some(&card));
        window.present();
        card.popup_menu(None);
        let action = imp.watch_later.borrow().clone().expect("action");
        assert!(!action.is_enabled(), "logged out: disabled");
        logged_in.set(true);
        card.popup_menu(None);
        assert!(action.is_enabled(), "logged in: enabled");
        assert!(imp.popover.borrow().is_some(), "popover reused");
        action.activate(None);
        assert_eq!(picked.borrow().as_slice(), ["BV1GJ411x7h7"]);
        card.unbind();
        assert!(!imp.popover.borrow().as_ref().expect("popover").is_visible());
        window.destroy();
    }

    /// A GridView of `FeedCard`s; `feed_class` adds the feed-grid class.
    /// Cards are created but never bound (no covers, no network).
    fn card_grid_window(width: i32, feed_class: bool) -> (gtk4::Window, gtk4::GridView) {
        let factory = gtk4::SignalListItemFactory::new();
        factory.connect_setup(|_, object| {
            if let Some(item) = object.downcast_ref::<gtk4::ListItem>() {
                item.set_child(Some(&FeedCard::new()));
            }
        });
        let model = gtk4::StringList::new(&["x"; 12]);
        let grid = gtk4::GridView::new(Some(gtk4::NoSelection::new(Some(model))), Some(factory));
        if feed_class {
            grid.add_css_class(crate::pages::home::FEED_GRID);
        }
        grid.set_min_columns(1);
        grid.set_max_columns(6);
        let window = gtk4::Window::new();
        window.set_decorated(false);
        window.set_default_size(width, 900);
        window.set_child(Some(&grid));
        window.present();
        let ctx = glib::MainContext::default();
        for _ in 0..400 {
            while ctx.iteration(false) {}
            let ready = grid.width() == width
                && grid
                    .first_child()
                    .and_then(|c| c.first_child())
                    .is_some_and(|c| c.width() > 0);
            if ready {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(grid.width(), width, "grid not laid out at {width}");
        (window, grid)
    }

    /// (columns, cell min width, cell min − card min) of a laid-out grid.
    fn grid_cells(grid: &gtk4::GridView) -> (usize, i32, i32) {
        let mut xs = Vec::new();
        let mut cell_min = None;
        let mut inset = None;
        let mut child = grid.first_child();
        while let Some(cell) = child {
            child = cell.next_sibling();
            let Some(card) = cell.first_child().and_downcast::<FeedCard>() else {
                continue;
            };
            if cell.width() == 0 {
                continue;
            }
            let x = cell
                .compute_bounds(grid)
                .map(|b| b.x().round() as i32)
                .unwrap_or_default();
            if !xs.contains(&x) {
                xs.push(x);
            }
            // `width()` is the content box (padding excluded), so the
            // padding shows up in the measured minimum instead.
            let (min, _, _, _) = cell.measure(gtk4::Orientation::Horizontal, -1);
            let (card_min, _, _, _) = card.measure(gtk4::Orientation::Horizontal, -1);
            let d = min - card_min;
            assert_eq!(*cell_min.get_or_insert(min), min, "uneven cell min");
            assert_eq!(*inset.get_or_insert(d), d, "uneven cell inset");
        }
        (xs.len(), cell_min.unwrap_or(0), inset.unwrap_or(0))
    }

    fn feed_grid_cells_match_column_math() {
        crate::pages::home::install_css();
        // Control: without the class libadwaita's child padding (3px a
        // side) is what GRID_CELL_EXTRA measured.
        let (window, grid) = card_grid_window(1141, false);
        let (_, plain_min, plain_inset) = grid_cells(&grid);
        eprintln!("plain grid: cell min {plain_min}, cell - card {plain_inset}");
        assert_eq!(plain_min, FEED_CELL_WIDTH + GRID_CELL_EXTRA);
        assert_eq!(
            plain_inset, GRID_CELL_EXTRA,
            "child padding is not the extra"
        );
        window.destroy();

        for (width, want) in [(696, 2), (1141, 3), (1543, 5), (1781, 6)] {
            let (window, grid) = card_grid_window(width, true);
            let (cols, cell_min, inset) = grid_cells(&grid);
            eprintln!("feed grid {width}: {cols} columns, cell min {cell_min}, inset {inset}");
            assert_eq!(cell_min, FEED_CELL_WIDTH, "feed cell min at {width}");
            assert_eq!(inset, 0, "feed child padding not cleared at {width}");
            assert_eq!(cols, want, "columns at {width}");
            assert_eq!(cols as u32, max_columns_for_grid_width(width).min(6));
            window.destroy();
        }
    }

    fn test_texture() -> gdk::Texture {
        let bytes = glib::Bytes::from_owned(vec![255u8; 4 * 4 * 4]);
        gdk::MemoryTexture::new(4, 4, gdk::MemoryFormat::R8g8b8a8, &bytes, 16).upcast()
    }

    fn unbind_resets_motion() {
        let card = FeedCard::new();
        let imp = card.imp();
        imp.motion.animate_hover(true);
        imp.motion.animate_press();
        imp.motion.set_progress(0.6, 0.4);
        imp.cover.set_zoom(0.6);
        card.set_cover(&test_texture());
        card.unbind();
        assert_eq!(imp.motion.hover(), 0.0);
        assert_eq!(imp.motion.press(), 0.0);
        assert!(!imp.motion.pressing());
        assert_eq!(imp.cover.zoom(), 0.0);
        assert!(!imp.cover.has_texture());
        assert!(!imp.motion.is_animating());
    }

    fn all_stats_fit_the_minimum_card_width() {
        let card = FeedCard::new();
        let imp = card.imp();
        imp.title
            .set_label("一个非常非常长的标题，用来确认两行标题不会撑宽卡片，再长一点再长一点");
        imp.owner
            .set_label("名字很长很长很长很长很长很长的测试UP主");
        let long = "9999.9万".to_owned();
        imp.stats.set_entries(&[
            (CardStat::View, long.clone()),
            (CardStat::Danmaku, long.clone()),
            (CardStat::Like, long),
            (CardStat::Pubdate, "2025-12-31".to_owned()),
        ]);
        assert!(imp.stats.is_visible());

        let (card_min, _, _, _) = card.measure(gtk4::Orientation::Horizontal, -1);
        assert_eq!(
            card_min, FEED_CELL_WIDTH,
            "card min width {card_min} != {FEED_CELL_WIDTH} (margin must stay inside)"
        );
        let (row_min, row_nat, _, _) = imp.stats.measure(gtk4::Orientation::Horizontal, -1);
        eprintln!("stats row min {row_min}, natural {row_nat}");
        // Inside the cover-wide text column (no outer card padding): the
        // row truncates (ellipsizes) instead of requesting more width.
        assert!(row_min <= FEED_COVER_MIN_WIDTH, "stats row min {row_min}");

        // Single line at any width: the squeezed height equals the
        // unconstrained one.
        let (_, free_h, _, _) = imp.stats.measure(gtk4::Orientation::Vertical, -1);
        let (_, tight_h, _, _) = imp.stats.measure(gtk4::Orientation::Vertical, row_min);
        assert_eq!(tight_h, free_h, "stats row wrapped");

        imp.stats.clear();
        assert!(!imp.stats.is_visible(), "empty row hides");
    }

    fn one_line_title_keeps_two_line_height() {
        crate::pages::home::install_css();
        let window = gtk4::Window::new();
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        row.set_homogeneous(true);
        window.set_default_size(2 * FEED_CELL_WIDTH, -1);
        let short = FeedCard::new();
        let long = FeedCard::new();
        short.imp().title.set_label("短标题");
        long.imp()
            .title
            .set_label("一个非常非常长的标题，用来确认两行标题和一行标题占同样的高度，再长一点");
        for card in [&short, &long] {
            card.imp().owner.set_label("UP");
            card.imp()
                .stats
                .set_entries(&[(CardStat::View, "1.2万".to_owned())]);
            card.set_valign(gtk4::Align::Start);
            row.append(card);
        }
        window.set_child(Some(&row));
        window.present();
        let ctx = glib::MainContext::default();
        for _ in 0..400 {
            while ctx.iteration(false) {}
            if short.height() > 0 && long.width() == FEED_CELL_WIDTH {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let lines = |card: &FeedCard| card.imp().title.layout().line_count();
        assert_eq!((lines(&short), lines(&long)), (1, 2), "title line counts");
        let y = |card: &FeedCard, w: &gtk4::Label| {
            w.compute_bounds(card).map(|b| b.y()).unwrap_or_default()
        };
        eprintln!(
            "card heights: short {}, long {}; owner y: short {}, long {}",
            short.height(),
            long.height(),
            y(&short, &short.imp().owner),
            y(&long, &long.imp().owner)
        );
        assert_eq!(short.height(), long.height(), "one-line card is shorter");
        assert_eq!(
            y(&short, &short.imp().owner),
            y(&long, &long.imp().owner),
            "owner line moved up"
        );
        window.destroy();
    }
}
