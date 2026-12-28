//! One live-room or article search result: 16:9 cover (two optional badges
//! along its bottom edge), a two-line title and one or two caption lines.
//! A recycled `GridView` item in the search page's 直播 / 专栏 tabs; the
//! grid's `activate` opens the room / article.
//!
//! - live room: cover badges = area (left) and "N 人在线" (right); caption
//!   = streamer name.
//! - article: no badges; captions = "author · date" and "N 阅读 · N 评论".
//!
//! Same shell and motion as `FeedCard` (see `card_motion` and
//! visual system): the card draws the shadow and the
//! hover lift / press scale around its single child `surface`, inset by
//! [`FEED_CARD_MARGIN`] inside the [`FEED_CELL_WIDTH`] cell; hover zooms the
//! cover. The cover is requested at the width the cover reports while
//! drawing (`CoverCache::request_picture`).

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio};

use crate::cover_cache::CoverCache;
use crate::feed_model::{FEED_CARD_MARGIN, FEED_CELL_WIDTH, format_card_pubdate, format_views};
use crate::player_tabs::TabSpec;
use crate::tab_open::TabOpenHooks;
use crate::widgets::card_motion::{CardMotion, snapshot_media_card};
use crate::widgets::cover_picture::CoverPicture;
use crate::widgets::feed_card::{COVER_RADIUS, TITLE_PROBE};
use crate::widgets::stats_row::local_now;

// gio list-store item wrapping a bili_api::LiveRoomItem (read-only).
glib::wrapper! {
    pub struct LiveRoomObject(ObjectSubclass<objects::LiveRoomObjectImp>);
}

// gio list-store item wrapping a bili_api::ArticleItem (read-only).
glib::wrapper! {
    pub struct ArticleObject(ObjectSubclass<objects::ArticleObjectImp>);
}

// gio list-store item wrapping a bili_api::SpaceArticleItem (read-only).
glib::wrapper! {
    pub struct SpaceArticleObject(ObjectSubclass<objects::SpaceArticleObjectImp>);
}

mod objects {
    use super::*;

    #[derive(Default)]
    pub struct LiveRoomObjectImp {
        pub item: OnceCell<bili_api::LiveRoomItem>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LiveRoomObjectImp {
        type ParentType = glib::Object;
        type Type = super::LiveRoomObject;
        const NAME: &'static str = "BilinuxLiveRoomObject";
    }

    impl ObjectImpl for LiveRoomObjectImp {}

    #[derive(Default)]
    pub struct ArticleObjectImp {
        pub item: OnceCell<bili_api::ArticleItem>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ArticleObjectImp {
        type ParentType = glib::Object;
        type Type = super::ArticleObject;
        const NAME: &'static str = "BilinuxArticleObject";
    }

    impl ObjectImpl for ArticleObjectImp {}

    #[derive(Default)]
    pub struct SpaceArticleObjectImp {
        pub item: OnceCell<bili_api::SpaceArticleItem>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SpaceArticleObjectImp {
        type ParentType = glib::Object;
        type Type = super::SpaceArticleObject;
        const NAME: &'static str = "BilinuxSpaceArticleObject";
    }

    impl ObjectImpl for SpaceArticleObjectImp {}
}

impl LiveRoomObject {
    pub(crate) fn new(item: bili_api::LiveRoomItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("live item set once");
        this
    }

    pub fn item(&self) -> &bili_api::LiveRoomItem {
        self.imp().item.get().expect("live item set in constructor")
    }
}

impl ArticleObject {
    pub(crate) fn new(item: bili_api::ArticleItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("article item set once");
        this
    }

    pub fn item(&self) -> &bili_api::ArticleItem {
        self.imp()
            .item
            .get()
            .expect("article item set in constructor")
    }
}

impl SpaceArticleObject {
    pub(crate) fn new(item: bili_api::SpaceArticleItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp()
            .item
            .set(item)
            .expect("space article item set once");
        this
    }

    pub fn item(&self) -> &bili_api::SpaceArticleItem {
        self.imp()
            .item
            .get()
            .expect("space article item set in constructor")
    }
}

/// "N 人在线" badge text.
pub fn online_text(online: u64) -> String {
    format!("{} 人在线", format_views(online))
}

/// Article caption "author · date" (date omitted when missing).
pub fn article_byline(author: &str, pubdate: i64, now: i64, utc_offset: i64) -> String {
    match format_card_pubdate(pubdate, now, utc_offset) {
        Some(date) if !author.is_empty() => format!("{author} · {date}"),
        Some(date) => date,
        None => author.to_owned(),
    }
}

/// Article stats caption "N 阅读 · N 评论".
pub fn article_stats(view: u64, reply: u64) -> String {
    format!("{} 阅读 · {} 评论", format_views(view), format_views(reply))
}

mod imp {
    use super::*;

    pub struct SearchResultCard {
        /// The visible card; the card's only child.
        pub(super) surface: gtk4::Box,
        pub(super) cover: CoverPicture,
        /// Bottom-left cover badge (live: area).
        pub(super) badge_start: gtk4::Label,
        /// Bottom-right cover badge (live: online count).
        pub(super) badge_end: gtk4::Label,
        pub(super) title: gtk4::Label,
        pub(super) caption: gtk4::Label,
        /// Second caption line (article stats); hidden for live rooms.
        pub(super) caption2: gtk4::Label,
        /// Cover URL without a size suffix for the bound item.
        pub(super) base_url: RefCell<String>,
        /// Full URL requested for this bind cycle (late-result guard).
        pub(super) request_url: Rc<RefCell<Option<String>>>,
        pub(super) cache: RefCell<Option<Rc<CoverCache>>>,
        pub(super) motion: Rc<CardMotion>,
        pub(super) bound_tab: RefCell<Option<TabSpec>>,
        pub(super) tab_open: RefCell<Option<TabOpenHooks>>,
        pub(super) menu_model: gio::Menu,
        pub(super) popover: RefCell<Option<gtk4::PopoverMenu>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SearchResultCard {
        type ParentType = gtk4::Widget;
        type Type = super::SearchResultCard;
        const NAME: &'static str = "BilinuxSearchResultCard";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }

        fn new() -> Self {
            let badge = |halign| {
                gtk4::Label::builder()
                    .css_classes(["bilinux-duration"])
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .halign(halign)
                    .valign(gtk4::Align::End)
                    .margin_bottom(6)
                    .margin_start(6)
                    .margin_end(6)
                    .visible(false)
                    .build()
            };
            let caption = || {
                gtk4::Label::builder()
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .css_classes(["bilinux-feed-caption", "dim-label"])
                    .build()
            };
            Self {
                surface: gtk4::Box::new(gtk4::Orientation::Vertical, 0),
                cover: CoverPicture::new(),
                badge_start: badge(gtk4::Align::Start),
                badge_end: badge(gtk4::Align::End),
                title: gtk4::Label::builder()
                    .wrap(true)
                    .lines(2)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .yalign(0.0)
                    .halign(gtk4::Align::Fill)
                    .css_classes(["bilinux-feed-title"])
                    .build(),
                caption: caption(),
                caption2: caption(),
                base_url: RefCell::new(String::new()),
                request_url: Rc::new(RefCell::new(None)),
                cache: RefCell::new(None),
                motion: CardMotion::new(),
                bound_tab: RefCell::new(None),
                tab_open: RefCell::new(None),
                menu_model: gio::Menu::new(),
                popover: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for SearchResultCard {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            self.cover.add_css_class("bilinux-cover");
            self.cover.set_radius(COVER_RADIUS);
            let overlay = gtk4::Overlay::new();
            overlay.set_child(Some(&self.cover));
            // Overlay children take no part in the size request: long area
            // names never widen the card.
            overlay.add_overlay(&self.badge_start);
            overlay.add_overlay(&self.badge_end);

            let body = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .margin_top(8)
                .margin_bottom(4)
                .margin_start(0)
                .margin_end(0)
                .build();
            // Two-line title slot, as in FeedCard: one-line titles keep the
            // caption rows where two-line titles put them.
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
            body.append(&self.caption);
            body.append(&self.caption2);

            self.surface.add_css_class("bilinux-feed-card");
            self.surface.add_css_class(crate::theme::MEDIA_CARD);
            self.surface.set_margin_top(FEED_CARD_MARGIN);
            self.surface.set_margin_bottom(FEED_CARD_MARGIN);
            self.surface.set_margin_start(FEED_CARD_MARGIN);
            self.surface.set_margin_end(FEED_CARD_MARGIN);
            self.surface.append(&overlay);
            self.surface.append(&body);
            self.surface.set_parent(&*obj);
            obj.set_width_request(FEED_CELL_WIDTH);

            // The cover reports its drawn width (first layout, resize,
            // rebind): request at that width.
            let weak = obj.downgrade();
            self.cover.set_width_callback(move |w| {
                if let Some(card) = weak.upgrade() {
                    card.imp().request_cover(w);
                }
            });

            let cover = self.cover.downgrade();
            self.motion.install(&*obj, move |value| {
                if let Some(cover) = cover.upgrade() {
                    cover.set_zoom(value);
                }
            });
        }

        fn dispose(&self) {
            if let Some(popover) = self.popover.borrow_mut().take() {
                popover.popdown();
                if popover.parent().is_some() {
                    popover.unparent();
                }
            }
            self.motion.stop();
            self.surface.unparent();
        }
    }

    impl WidgetImpl for SearchResultCard {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            snapshot_media_card(
                &*self.obj(),
                &self.surface,
                snapshot,
                self.motion.hover(),
                self.motion.press(),
            );
        }
    }

    impl SearchResultCard {
        pub(super) fn request_cover(&self, cover_w: i32) {
            let Some(cache) = self.cache.borrow().clone() else {
                return;
            };
            let base = self.base_url.borrow().clone();
            cache.request_picture(&self.cover, &self.request_url, &base, cover_w);
        }
    }
}

glib::wrapper! {
    pub struct SearchResultCard(ObjectSubclass<imp::SearchResultCard>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl SearchResultCard {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn set_tab_open(&self, hooks: TabOpenHooks) {
        let imp = self.imp();
        if imp.tab_open.borrow().is_some() {
            return;
        }
        *imp.tab_open.borrow_mut() = Some(hooks.clone());
        let group = gio::SimpleActionGroup::new();
        {
            let action = gio::SimpleAction::new("open-bg", None);
            let weak = self.downgrade();
            let hooks = hooks.clone();
            action.connect_activate(move |_, _| {
                if let Some(card) = weak.upgrade()
                    && let Some(spec) = card.imp().bound_tab.borrow().clone()
                {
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
                if let Some(card) = weak.upgrade()
                    && let Some(spec) = card.imp().bound_tab.borrow().clone()
                {
                    hooks.replace_active(spec);
                }
            });
            group.add_action(&action);
        }
        self.insert_action_group("result-card", Some(&group));

        let click = gtk4::GestureClick::new();
        click.set_button(gdk::BUTTON_SECONDARY);
        click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let weak = self.downgrade();
            click.connect_pressed(move |gesture, _, x, y| {
                let Some(card) = weak.upgrade() else {
                    return;
                };
                if card.imp().bound_tab.borrow().is_none() {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                    return;
                }
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                card.popup_menu(Some((x, y)));
            });
        }
        self.add_controller(click);

        let weak_guard = self.downgrade();
        let weak_fire = self.downgrade();
        crate::tab_open::install_middle_click(
            self,
            move || {
                weak_guard
                    .upgrade()
                    .is_some_and(|card| card.imp().bound_tab.borrow().is_some())
            },
            move || {
                if let Some(card) = weak_fire.upgrade()
                    && let Some(spec) = card.imp().bound_tab.borrow().clone()
                {
                    hooks.open_background(spec);
                }
            },
        );
    }

    pub fn popup_menu(&self, at: Option<(f64, f64)>) {
        let imp = self.imp();
        let Some(hooks) = imp.tab_open.borrow().clone() else {
            return;
        };
        if imp.bound_tab.borrow().is_none() {
            return;
        }
        imp.menu_model.remove_all();
        crate::tab_open::append_tab_menu_section(
            &imp.menu_model,
            "result-card",
            hooks.can_replace_active(),
        );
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

    pub fn bind_live(&self, object: &LiveRoomObject, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let item = object.item();
        *imp.bound_tab.borrow_mut() = crate::tab_open::spec_from_live_room_item(item);
        imp.title.set_label(&item.title);
        imp.caption.set_label(&item.uname);
        imp.caption2.set_visible(false);
        imp.badge_start.set_label(&item.area);
        imp.badge_start.set_visible(!item.area.is_empty());
        imp.badge_end.set_label(&online_text(item.online));
        // Followed rooms may report 0 (no count): no badge then.
        imp.badge_end.set_visible(item.online > 0);
        self.bind_cover(&item.cover, cache);
    }

    pub fn bind_article(&self, object: &ArticleObject, cache: &Rc<CoverCache>) {
        *self.imp().bound_tab.borrow_mut() = None;
        let item = object.item();
        self.bind_article_fields(
            &item.title,
            &item.author,
            item.pubdate,
            item.view,
            item.reply,
            &item.cover,
            cache,
        );
    }

    pub fn bind_space_article(&self, object: &SpaceArticleObject, cache: &Rc<CoverCache>) {
        *self.imp().bound_tab.borrow_mut() = None;
        let item = object.item();
        self.bind_article_fields(
            &item.title,
            &item.category,
            item.pubdate,
            item.view,
            item.reply,
            &item.cover,
            cache,
        );
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "shared field setter for search and space article items"
    )]
    fn bind_article_fields(
        &self,
        title: &str,
        byline_head: &str,
        pubdate: i64,
        view: u64,
        reply: u64,
        cover: &str,
        cache: &Rc<CoverCache>,
    ) {
        let imp = self.imp();
        let (now, offset) = local_now();
        imp.title.set_label(title);
        imp.caption
            .set_label(&article_byline(byline_head, pubdate, now, offset));
        imp.caption.set_visible(true);
        imp.caption2.set_label(&article_stats(view, reply));
        imp.caption2.set_visible(true);
        imp.badge_start.set_visible(false);
        imp.badge_end.set_visible(false);
        self.bind_cover(cover, cache);
    }

    /// New cover for this bind cycle: drop the old texture and make the
    /// next draw report the width again (it requests then); a recycled,
    /// allocated card requests at once.
    fn bind_cover(&self, base: &str, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        imp.cover.set_texture(None);
        *imp.base_url.borrow_mut() = base.to_owned();
        *imp.request_url.borrow_mut() = None;
        *imp.cache.borrow_mut() = Some(Rc::clone(cache));
        imp.cover.forget_reported_width();
        imp.cover.queue_draw();
        if imp.cover.width() > 0 {
            imp.request_cover(imp.cover.width());
        }
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        if let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
        *imp.bound_tab.borrow_mut() = None;
        imp.motion.stop();
        imp.cover.reset_motion();
        imp.cover.set_texture(None);
        imp.base_url.borrow_mut().clear();
        *imp.request_url.borrow_mut() = None;
        *imp.cache.borrow_mut() = None;
        imp.title.set_label("");
        imp.caption.set_label("");
        imp.caption2.set_label("");
        imp.badge_start.set_label("");
        imp.badge_end.set_label("");
    }
}

impl Default for SearchResultCard {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CST: i64 = 8 * 3600;

    #[test]
    fn captions_format_counts_and_dates() {
        assert_eq!(
            online_text(12_345),
            format!("{} 人在线", format_views(12_345))
        );
        assert_eq!(
            article_stats(10, 2),
            format!("{} 阅读 · {} 评论", format_views(10), format_views(2))
        );
        let now = 1_795_000_000;
        assert_eq!(article_byline("作者", 0, now, CST), "作者");
        assert_eq!(article_byline("作者", now - 30, now, CST), "作者 · 刚刚");
        assert_eq!(article_byline("", now - 30, now, CST), "刚刚");
        assert_eq!(article_byline("数码", now - 30, now, CST), "数码 · 刚刚");
        assert_eq!(article_byline("", 0, now, CST), "");
    }
}
