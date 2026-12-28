//! Portrait 3:4 PGC poster card for home Bangumi/Cinema channels and PGC
//! search results. Shares `CardMotion`, `snapshot_card` and existing badge
//! CSS classes with `FeedCard` and `SearchResultCard`.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, pango};

use crate::cover_cache::CoverCache;
use crate::feed_model::{FEED_CARD_MARGIN, PGC_CELL_WIDTH};
use crate::pages::home::FEED_GRID;
use crate::player_tabs::TabSpec;
use crate::tab_open::TabOpenHooks;
use crate::widgets::card_motion::{CardMotion, snapshot_media_card};
use crate::widgets::cover_picture::CoverPicture;
use crate::widgets::feed_card::{COVER_RADIUS, TITLE_PROBE};

const POSTER_RATIO: f64 = 3.0 / 4.0;

glib::wrapper! {
    pub struct PgcCardObject(ObjectSubclass<objects::PgcCardObjectImp>);
}

glib::wrapper! {
    pub struct PgcSearchObject(ObjectSubclass<objects::PgcSearchObjectImp>);
}

glib::wrapper! {
    pub struct PgcFollowObject(ObjectSubclass<objects::PgcFollowObjectImp>);
}

mod objects {
    use super::*;

    #[derive(Default)]
    pub struct PgcCardObjectImp {
        pub item: OnceCell<bili_api::PgcCardItem>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PgcCardObjectImp {
        type ParentType = glib::Object;
        type Type = super::PgcCardObject;
        const NAME: &'static str = "BilinuxPgcCardObject";
    }

    impl ObjectImpl for PgcCardObjectImp {}

    #[derive(Default)]
    pub struct PgcSearchObjectImp {
        pub item: OnceCell<bili_api::PgcSearchItem>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PgcSearchObjectImp {
        type ParentType = glib::Object;
        type Type = super::PgcSearchObject;
        const NAME: &'static str = "BilinuxPgcSearchObject";
    }

    impl ObjectImpl for PgcSearchObjectImp {}

    #[derive(Default)]
    pub struct PgcFollowObjectImp {
        pub item: OnceCell<bili_api::PgcFollowItem>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PgcFollowObjectImp {
        type ParentType = glib::Object;
        type Type = super::PgcFollowObject;
        const NAME: &'static str = "BilinuxPgcFollowObject";
    }

    impl ObjectImpl for PgcFollowObjectImp {}
}

impl PgcCardObject {
    pub(crate) fn new(item: bili_api::PgcCardItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("pgc card item set once");
        this
    }

    pub fn item(&self) -> &bili_api::PgcCardItem {
        self.imp()
            .item
            .get()
            .expect("pgc card item set in constructor")
    }
}

impl PgcSearchObject {
    pub(crate) fn new(item: bili_api::PgcSearchItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("pgc search item set once");
        this
    }

    pub fn item(&self) -> &bili_api::PgcSearchItem {
        self.imp()
            .item
            .get()
            .expect("pgc search item set in constructor")
    }
}

impl PgcFollowObject {
    pub(crate) fn new(item: bili_api::PgcFollowItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("pgc follow item set once");
        this
    }

    pub fn item(&self) -> &bili_api::PgcFollowItem {
        self.imp()
            .item
            .get()
            .expect("pgc follow item set in constructor")
    }
}

/// `(bottom_badge, caption1, caption2)` for a channel card.
pub fn card_captions(item: &bili_api::PgcCardItem) -> (String, String, String) {
    let bottom = if !item.score.is_empty() {
        item.score.clone()
    } else {
        item.index_show.clone()
    };
    let cap1 = if !item.index_show.is_empty() && item.index_show != bottom {
        item.index_show.clone()
    } else if !item.subtitle.is_empty() {
        item.subtitle.clone()
    } else {
        item.index_show.clone()
    };
    let cap2 = if !item.subtitle.is_empty() && item.subtitle != cap1 {
        item.subtitle.clone()
    } else {
        String::new()
    };
    (bottom, cap1, cap2)
}

/// `(bottom_badge, caption1, caption2)` for a search card.
pub fn search_captions(item: &bili_api::PgcSearchItem) -> (String, String, String) {
    let bottom = item
        .score
        .filter(|s| s.is_finite() && *s > 0.0)
        .map(|s| format!("{s:.1}分"))
        .unwrap_or_default();
    let meta = [&item.season_type_name, &item.areas, &item.styles]
        .into_iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let cap1 = if !meta.is_empty() {
        meta
    } else {
        item.index_show.clone()
    };
    let cap2 = if !item.index_show.is_empty() && item.index_show != cap1 {
        item.index_show.clone()
    } else {
        String::new()
    };
    (bottom, cap1, cap2)
}

/// `(bottom_badge, caption1, caption2)` for a follow-list poster card.
pub fn follow_captions(item: &bili_api::PgcFollowItem) -> (String, String, String) {
    let bottom = item.season_type_name.clone();
    let cap1 = if !item.progress.is_empty() {
        item.progress.clone()
    } else {
        item.index_show.clone()
    };
    let cap2 =
        if !item.progress.is_empty() && !item.index_show.is_empty() && item.index_show != cap1 {
            item.index_show.clone()
        } else {
            [&item.areas, &item.summary]
                .into_iter()
                .map(|s| s.trim())
                .find(|s| !s.is_empty() && *s != cap1)
                .unwrap_or("")
                .to_owned()
        };
    (bottom, cap1, cap2)
}

mod imp {
    use super::*;

    pub struct PgcCard {
        pub(super) surface: gtk4::Box,
        pub(super) cover: CoverPicture,
        pub(super) rank_badge: gtk4::Label,
        pub(super) top_badge: gtk4::Label,
        pub(super) bottom_badge: gtk4::Label,
        pub(super) title: gtk4::Label,
        pub(super) caption: gtk4::Label,
        pub(super) caption2: gtk4::Label,
        pub(super) base_url: RefCell<String>,
        pub(super) request_url: Rc<RefCell<Option<String>>>,
        pub(super) cache: RefCell<Option<Rc<CoverCache>>>,
        pub(super) motion: Rc<CardMotion>,
        pub(super) bound_tab: RefCell<Option<TabSpec>>,
        pub(super) tab_open: RefCell<Option<TabOpenHooks>>,
        pub(super) menu_model: gio::Menu,
        pub(super) popover: RefCell<Option<gtk4::PopoverMenu>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PgcCard {
        type ParentType = gtk4::Widget;
        type Type = super::PgcCard;
        const NAME: &'static str = "BilinuxPgcCard";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }

        fn new() -> Self {
            let badge = |halign, valign, classes: &[&str]| {
                gtk4::Label::builder()
                    .css_classes(classes.to_vec())
                    .ellipsize(pango::EllipsizeMode::End)
                    .halign(halign)
                    .valign(valign)
                    .margin_top(6)
                    .margin_bottom(6)
                    .margin_start(6)
                    .margin_end(6)
                    .visible(false)
                    .build()
            };
            let caption = || {
                gtk4::Label::builder()
                    .ellipsize(pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .css_classes(["bilinux-feed-caption", "dim-label"])
                    .build()
            };
            Self {
                surface: gtk4::Box::new(gtk4::Orientation::Vertical, 0),
                cover: CoverPicture::new(),
                rank_badge: badge(
                    gtk4::Align::Start,
                    gtk4::Align::Start,
                    &["bilinux-duration", "bilinux-rank"],
                ),
                top_badge: badge(gtk4::Align::End, gtk4::Align::Start, &["bilinux-duration"]),
                bottom_badge: badge(gtk4::Align::End, gtk4::Align::End, &["bilinux-duration"]),
                title: gtk4::Label::builder()
                    .wrap(true)
                    .lines(2)
                    .ellipsize(pango::EllipsizeMode::End)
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

    impl ObjectImpl for PgcCard {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            self.cover.add_css_class("bilinux-cover");
            self.cover.set_radius(COVER_RADIUS);
            self.cover.set_aspect_ratio(POSTER_RATIO);
            let overlay = gtk4::Overlay::new();
            overlay.set_child(Some(&self.cover));
            overlay.add_overlay(&self.rank_badge);
            overlay.add_overlay(&self.top_badge);
            overlay.add_overlay(&self.bottom_badge);

            let body = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .margin_top(8)
                .margin_bottom(4)
                .margin_start(0)
                .margin_end(0)
                .build();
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
            obj.set_width_request(PGC_CELL_WIDTH);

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

    impl WidgetImpl for PgcCard {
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

    impl PgcCard {
        pub(super) fn request_cover(&self, cover_w: i32) {
            let Some(cache) = self.cache.borrow().clone() else {
                return;
            };
            let base = self.base_url.borrow().clone();
            cache.request_poster(&self.cover, &self.request_url, &base, cover_w);
        }
    }
}

glib::wrapper! {
    pub struct PgcCard(ObjectSubclass<imp::PgcCard>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl PgcCard {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn bind_card(&self, object: &PgcCardObject, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let item = object.item();
        *imp.bound_tab.borrow_mut() = crate::tab_open::spec_from_pgc_card(item);
        let (bottom, cap1, cap2) = card_captions(item);
        self.apply_fields(
            item.rank,
            &item.badge,
            &bottom,
            &item.title,
            &cap1,
            &cap2,
            &item.cover,
            cache,
        );
    }

    pub fn bind_search(&self, object: &PgcSearchObject, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let item = object.item();
        *imp.bound_tab.borrow_mut() = crate::tab_open::spec_from_pgc_search(item);
        let (bottom, cap1, cap2) = search_captions(item);
        self.apply_fields(
            None,
            &item.badge,
            &bottom,
            &item.title,
            &cap1,
            &cap2,
            &item.cover,
            cache,
        );
    }

    pub fn bind_follow(&self, object: &PgcFollowObject, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let item = object.item();
        *imp.bound_tab.borrow_mut() = crate::tab_open::spec_from_pgc_follow(item);
        let (bottom, cap1, cap2) = follow_captions(item);
        self.apply_fields(
            None,
            &item.badge,
            &bottom,
            &item.title,
            &cap1,
            &cap2,
            &item.cover,
            cache,
        );
    }

    fn install_secondary_click(&self) {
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

    pub fn set_tab_open(&self, hooks: TabOpenHooks) {
        let imp = self.imp();
        if imp.tab_open.borrow().is_some() {
            return;
        }
        *imp.tab_open.borrow_mut() = Some(hooks.clone());
        let group = gio::SimpleActionGroup::new();
        self.insert_action_group("pgc-card", Some(&group));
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
        self.install_secondary_click();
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
            "pgc-card",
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

    #[allow(
        clippy::too_many_arguments,
        reason = "shared field setter for channel and search PGC cards"
    )]
    fn apply_fields(
        &self,
        rank: Option<u32>,
        top_badge: &str,
        bottom_badge: &str,
        title: &str,
        cap1: &str,
        cap2: &str,
        cover: &str,
        cache: &Rc<CoverCache>,
    ) {
        let imp = self.imp();
        match rank.filter(|&r| r > 0) {
            Some(r) => {
                imp.rank_badge.set_label(&r.to_string());
                imp.rank_badge.set_visible(true);
                if r <= 3 {
                    imp.rank_badge.add_css_class("bilinux-rank-top");
                } else {
                    imp.rank_badge.remove_css_class("bilinux-rank-top");
                }
            }
            None => {
                imp.rank_badge.set_label("");
                imp.rank_badge.set_visible(false);
                imp.rank_badge.remove_css_class("bilinux-rank-top");
            }
        }
        imp.top_badge.set_label(top_badge);
        imp.top_badge.set_visible(!top_badge.is_empty());
        imp.bottom_badge.set_label(bottom_badge);
        imp.bottom_badge.set_visible(!bottom_badge.is_empty());
        imp.title.set_label(title);
        imp.caption.set_label(cap1);
        imp.caption.set_visible(!cap1.is_empty());
        imp.caption2.set_label(cap2);
        imp.caption2.set_visible(!cap2.is_empty());
        self.bind_cover(cover, cache);
    }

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
        imp.rank_badge.set_label("");
        imp.rank_badge.set_visible(false);
        imp.rank_badge.remove_css_class("bilinux-rank-top");
        imp.top_badge.set_label("");
        imp.top_badge.set_visible(false);
        imp.bottom_badge.set_label("");
        imp.bottom_badge.set_visible(false);
        imp.title.set_label("");
        imp.caption.set_label("");
        imp.caption2.set_label("");
    }
}

impl Default for PgcCard {
    fn default() -> Self {
        Self::new()
    }
}

/// Virtualized `GridView` for [`PgcCard`] items (`1–8` columns).
pub(crate) fn build_pgc_grid(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    bind: fn(&PgcCard, &glib::Object, &Rc<CoverCache>),
    tab_open: Option<TabOpenHooks>,
) -> gtk4::GridView {
    let selection = gtk4::NoSelection::new(Some(items.clone()));
    let has_menu = tab_open.is_some();
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(move |_, object| {
        if let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() {
            let card = PgcCard::new();
            if let Some(tab_open) = tab_open.as_ref() {
                card.set_tab_open(tab_open.clone());
            }
            list_item.set_child(Some(&card));
        }
    });
    {
        let cache = Rc::clone(cache);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let Some(card) = list_item.child().and_downcast::<PgcCard>() else {
                return;
            };
            if let Some(item) = list_item.item() {
                bind(&card, &item, &cache);
            }
        });
    }
    factory.connect_unbind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        if let Some(card) = list_item.child().and_downcast::<PgcCard>() {
            card.unbind();
        }
    });
    let grid = gtk4::GridView::new(Some(selection), Some(factory));
    grid.add_css_class(FEED_GRID);
    grid.set_min_columns(1);
    grid.set_max_columns(8);
    grid.set_single_click_activate(true);
    grid.set_hexpand(true);
    grid.set_vexpand(true);
    if has_menu {
        crate::tab_open::install_grid_menu_keys::<PgcCard>(&grid, |card| card.popup_menu(None));
    }
    grid
}

#[cfg(test)]
mod tests {
    use super::*;
    use libadwaita as adw;

    fn sample_card(rank: Option<u32>) -> bili_api::PgcCardItem {
        bili_api::PgcCardItem {
            season_id: 42_290,
            season_type: 1,
            title: "测试番剧".into(),
            cover: String::new(),
            badge: "大会员".into(),
            index_show: "全12话".into(),
            subtitle: "2.2亿播放".into(),
            score: "9.4分".into(),
            rank,
        }
    }

    fn sample_search(score: Option<f64>) -> bili_api::PgcSearchItem {
        bili_api::PgcSearchItem {
            season_id: 41_863,
            media_id: 28_337_700,
            season_type: 3,
            season_type_name: "纪录片".into(),
            title: "世界历史".into(),
            cover: String::new(),
            areas: "中国大陆".into(),
            styles: "历史/人文".into(),
            index_show: "全100集".into(),
            desc: String::new(),
            pubtime: 0,
            fix_pubtime_str: String::new(),
            badge: "大会员".into(),
            score,
            ep_size: 100,
        }
    }

    #[test]
    fn captions_handle_scores_and_missing_values() {
        let (bottom, cap1, cap2) = card_captions(&sample_card(None));
        assert_eq!(bottom, "9.4分");
        assert_eq!(cap1, "全12话");
        assert_eq!(cap2, "2.2亿播放");

        let (bottom, cap1, cap2) = search_captions(&sample_search(Some(8.7)));
        assert_eq!(bottom, "8.7分");
        assert_eq!(cap1, "纪录片 · 中国大陆 · 历史/人文");
        assert_eq!(cap2, "全100集");

        let (bottom, _, _) = search_captions(&sample_search(None));
        assert_eq!(bottom, "", "missing score omits badge");

        let follow = bili_api::PgcFollowItem {
            season_id: 40551,
            media_id: 28236256,
            season_type: 4,
            season_type_name: "国创".into(),
            title: "测试国创".into(),
            cover: String::new(),
            badge: "大会员".into(),
            index_show: "更新至第12话".into(),
            progress: "看到第3话".into(),
            areas: "中国大陆".into(),
            summary: "简介".into(),
            is_finish: false,
            total_count: 150,
        };
        assert_eq!(
            follow_captions(&follow),
            (
                "国创".to_owned(),
                "看到第3话".to_owned(),
                "更新至第12话".to_owned()
            )
        );
        let follow_no_prog = bili_api::PgcFollowItem {
            progress: String::new(),
            ..follow
        };
        assert_eq!(
            follow_captions(&follow_no_prog),
            (
                "国创".to_owned(),
                "更新至第12话".to_owned(),
                "中国大陆".to_owned()
            )
        );
    }

    #[test]
    #[ignore = "requires an X11/Wayland display (run under xvfb-run)"]
    fn pgc_card_widget_checks() {
        adw::init().expect("display");
        crate::theme::install();
        crate::pages::home::install_css();
        let client =
            bili_api::Client::new(bili_api::ClientConfig::default()).expect("bili-api client");
        let cache = CoverCache::new(client);
        let card = PgcCard::new();
        assert_eq!(card.width_request(), PGC_CELL_WIDTH);

        card.bind_card(&PgcCardObject::new(sample_card(Some(2))), &cache);
        let imp = card.imp();
        assert!(imp.rank_badge.is_visible());
        assert_eq!(imp.rank_badge.label().as_str(), "2");
        assert!(imp.rank_badge.has_css_class("bilinux-rank-top"));
        assert!(imp.top_badge.is_visible());
        assert_eq!(imp.bottom_badge.label().as_str(), "9.4分");

        card.bind_card(&PgcCardObject::new(sample_card(Some(4))), &cache);
        assert!(!imp.rank_badge.has_css_class("bilinux-rank-top"));

        card.bind_search(&PgcSearchObject::new(sample_search(None)), &cache);
        assert!(!imp.rank_badge.is_visible());
        assert!(!imp.bottom_badge.is_visible());

        let follow_obj = PgcFollowObject::new(bili_api::PgcFollowItem {
            season_id: 40551,
            media_id: 28236256,
            season_type: 4,
            season_type_name: "国创".into(),
            title: "追番条目".into(),
            cover: String::new(),
            badge: "大会员".into(),
            index_show: "全12话".into(),
            progress: "看到第2话".into(),
            areas: "中国大陆".into(),
            summary: String::new(),
            is_finish: true,
            total_count: 12,
        });
        card.bind_follow(&follow_obj, &cache);
        assert_eq!(imp.bottom_badge.label().as_str(), "国创");
        assert_eq!(imp.caption.label().as_str(), "看到第2话");
        assert_eq!(imp.caption2.label().as_str(), "全12话");
        assert!(imp.bound_tab.borrow().is_some());

        card.unbind();
        assert!(imp.bound_tab.borrow().is_none());
        assert!(!imp.rank_badge.is_visible());
        assert!(!imp.rank_badge.has_css_class("bilinux-rank-top"));
        assert!(!imp.top_badge.is_visible());
        assert!(!imp.bottom_badge.is_visible());
        assert_eq!(imp.title.label().as_str(), "");
    }
}
