//! One user-result card: avatar, name, signature and follower/upload
//! counts, a recycled `GridView` item (user search). Activation (click or
//! Enter) is the grid's `activate`, which opens the UP's space page.
//!
//! Same structure and motion as `FeedCard` (see `card_motion` and
//! visual system): `UserCard` draws the shadow and the
//! hover lift / press scale around its single child `surface` (the visible
//! card, inset by [`FEED_CARD_MARGIN`]); hover also zooms the avatar.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use gtk4::gdk;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::feed_model::{FEED_CARD_MARGIN, format_views};
use crate::widgets::bili_badge::{LevelBadge, OfficialBadge};
use crate::widgets::card_motion::{CardMotion, snapshot_card};
use crate::widgets::zoom_bin::ZoomBin;

// gio list-store item wrapping a bili_api::UserSearchItem (read-only).
glib::wrapper! {
    pub struct UserObject(ObjectSubclass<imp::UserObjectImp>);
}

mod imp {
    use super::*;

    pub struct UserObjectImp {
        pub item: OnceCell<bili_api::UserSearchItem>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for UserObjectImp {
        type ParentType = glib::Object;
        type Type = super::UserObject;
        const NAME: &'static str = "BilinuxUserObject";

        fn new() -> Self {
            Self {
                item: OnceCell::new(),
            }
        }
    }

    impl ObjectImpl for UserObjectImp {}
}

impl UserObject {
    pub(crate) fn new(item: bili_api::UserSearchItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("user item set once");
        this
    }

    pub fn item(&self) -> &bili_api::UserSearchItem {
        self.imp().item.get().expect("user item set in constructor")
    }
}

// gio list-store item wrapping a bili_api::LiveUserItem (read-only).
glib::wrapper! {
    pub struct LiveUserObject(ObjectSubclass<live_imp::LiveUserObjectImp>);
}

mod live_imp {
    use super::*;

    pub struct LiveUserObjectImp {
        pub item: OnceCell<bili_api::LiveUserItem>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LiveUserObjectImp {
        type ParentType = glib::Object;
        type Type = super::LiveUserObject;
        const NAME: &'static str = "BilinuxLiveUserObject";

        fn new() -> Self {
            Self {
                item: OnceCell::new(),
            }
        }
    }

    impl ObjectImpl for LiveUserObjectImp {}
}

impl LiveUserObject {
    pub(crate) fn new(item: bili_api::LiveUserItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("live user item set once");
        this
    }

    pub fn item(&self) -> &bili_api::LiveUserItem {
        self.imp()
            .item
            .get()
            .expect("live user item set in constructor")
    }
}

mod card_imp {
    use super::*;

    pub struct UserCard {
        /// The visible card; UserCard's only child.
        pub(super) surface: gtk4::Box,
        pub(super) avatar: adw::Avatar,
        /// Hover zoom around the avatar (follows `motion`'s hover value).
        pub(super) avatar_zoom: ZoomBin,
        pub(super) name: gtk4::Label,
        pub(super) level: LevelBadge,
        pub(super) verified: OfficialBadge,
        pub(super) live_badge: gtk4::Label,
        pub(super) sign: gtk4::Label,
        pub(super) stats: gtk4::Label,
        /// Avatar URL requested for this bind cycle; guards against a late
        /// download landing on a card rebound to another user.
        pub(super) request_url: RefCell<Option<String>>,
        /// `notify::dark` handler on the style manager (shadow set switch);
        /// disconnected in `dispose`.
        pub(super) dark_handler: RefCell<Option<glib::SignalHandlerId>>,
        /// Hover lift / press scale state and animations.
        pub(super) motion: Rc<CardMotion>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for UserCard {
        type ParentType = gtk4::Widget;
        type Type = super::UserCard;
        const NAME: &'static str = "BilinuxUserCard";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }

        fn new() -> Self {
            let avatar = adw::Avatar::new(48, None, true);
            let verified = OfficialBadge::avatar(16);
            let avatar_zoom = ZoomBin::new(&verified.overlay(&avatar));
            avatar_zoom.set_valign(gtk4::Align::Center);
            let name = gtk4::Label::builder()
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .css_classes(["bilinux-feed-title"])
                .build();
            // Reuse the top-3 rank accent pill without adding a CSS class.
            let live_badge = gtk4::Label::builder()
                .label("直播中")
                .valign(gtk4::Align::Center)
                .visible(false)
                .css_classes(["bilinux-duration", "bilinux-rank", "bilinux-rank-top"])
                .build();
            let level = LevelBadge::new(14);
            level.set_visible(false);
            let sign = gtk4::Label::builder()
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .css_classes(["bilinux-feed-caption", "dim-label"])
                .single_line_mode(true)
                .build();
            let stats = gtk4::Label::builder()
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .css_classes(["bilinux-feed-caption", "dim-label"])
                .build();
            Self {
                surface: gtk4::Box::new(gtk4::Orientation::Horizontal, 12),
                avatar,
                avatar_zoom,
                verified,
                name,
                level,
                live_badge,
                sign,
                stats,
                request_url: RefCell::new(None),
                dark_handler: RefCell::new(None),
                motion: CardMotion::new(),
            }
        }
    }

    impl ObjectImpl for UserCard {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            let name_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
            name_row.append(&self.name);
            name_row.append(&self.level);
            name_row.append(&self.live_badge);

            let lines = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(2)
                .valign(gtk4::Align::Center)
                .hexpand(true)
                .build();
            lines.append(&name_row);
            lines.append(&self.stats);
            lines.append(&self.sign);

            // Same surface / margin split as FeedCard: the margin holds the
            // shadow drawn by `snapshot`.
            self.surface
                .set_css_classes(&["bilinux-feed-card", crate::theme::USER_CARD]);
            self.surface.set_margin_top(FEED_CARD_MARGIN);
            self.surface.set_margin_bottom(FEED_CARD_MARGIN);
            self.surface.set_margin_start(FEED_CARD_MARGIN);
            self.surface.set_margin_end(FEED_CARD_MARGIN);
            self.surface.append(&self.avatar_zoom);
            self.surface.append(&lines);
            self.surface.set_parent(&*obj);

            // Hover also zooms the avatar; weak so the closure (owned by
            // the card) does not hold the child.
            let zoom = self.avatar_zoom.downgrade();
            self.motion.install(&*obj, move |value| {
                if let Some(zoom) = zoom.upgrade() {
                    zoom.set_zoom(value);
                }
            });

            // Dark / light flip picks the other shadow set: redraw once.
            let weak = obj.downgrade();
            let handler = adw::StyleManager::default().connect_dark_notify(move |_| {
                if let Some(card) = weak.upgrade() {
                    card.queue_draw();
                }
            });
            *self.dark_handler.borrow_mut() = Some(handler);
        }

        fn dispose(&self) {
            if let Some(handler) = self.dark_handler.borrow_mut().take() {
                adw::StyleManager::default().disconnect(handler);
            }
            self.stop_motion();
            self.surface.unparent();
        }
    }

    impl WidgetImpl for UserCard {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            snapshot_card(
                &*self.obj(),
                &self.surface,
                snapshot,
                self.motion.hover(),
                self.motion.press(),
            );
        }
    }

    impl UserCard {
        /// Stop every animation (no further callbacks) and return hover /
        /// press / avatar zoom to rest. Recycled cards start clean.
        pub(super) fn stop_motion(&self) {
            self.motion.stop();
            self.avatar_zoom.set_zoom(0.0);
        }
    }
}

glib::wrapper! {
    pub struct UserCard(ObjectSubclass<card_imp::UserCard>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl UserCard {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Fill the card from a user item and fetch the avatar through the
    /// shared texture cache (initials remain until the texture lands).
    pub fn bind(&self, item: &UserObject, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let data = item.item();
        imp.name.set_label(&data.uname);
        imp.level.set_level(data.level, data.is_senior_member);
        imp.verified.set_search_type(data.official_type);
        imp.level.set_visible(data.level > 0);
        imp.live_badge.set_visible(false);
        imp.sign.set_label(&data.usign);
        imp.sign.set_visible(!data.usign.is_empty());
        imp.stats.set_label(&format!(
            "{} 粉丝 · {} 投稿",
            format_views(data.fans),
            format_views(data.videos)
        ));
        self.load_avatar(&data.uname, &data.avatar, cache);
    }

    /// Fill the card from a live-streamer search item.
    pub fn bind_live_user(&self, item: &LiveUserObject, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let data = item.item();
        imp.name.set_label(&data.uname);
        imp.verified.set_kind(None);
        imp.level.set_visible(false);
        imp.live_badge.set_visible(data.is_live);
        imp.sign.set_label("");
        imp.sign.set_visible(false);
        imp.stats
            .set_label(&live_user_stats(data.attentions, &data.area));
        self.load_avatar(&data.uname, &data.face, cache);
    }

    fn load_avatar(&self, uname: &str, avatar_url: &str, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        imp.avatar.set_text(Some(uname));
        imp.avatar.set_custom_image(None::<&gdk::Texture>);
        if avatar_url.is_empty() {
            *imp.request_url.borrow_mut() = None;
            return;
        }
        // Avatars are square; the suffix only bounds the download size.
        let url = crate::cover_cache::avatar_url(avatar_url);
        *imp.request_url.borrow_mut() = Some(url.clone());
        let alive_weak = self.downgrade();
        let alive_guard = url.clone();
        let weak = self.downgrade();
        let guard = url.clone();
        cache.request_while(
            &url,
            move || {
                alive_weak.upgrade().is_some_and(|card| {
                    card.imp().request_url.borrow().as_deref() == Some(alive_guard.as_str())
                })
            },
            move |texture| {
                if let Some(card) = weak.upgrade()
                    && card.imp().request_url.borrow().as_deref() == Some(guard.as_str())
                    && let Some(texture) = texture
                {
                    crate::cover_cache::set_avatar_image(&card.imp().avatar, texture);
                }
            },
        );
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        imp.stop_motion();
        *imp.request_url.borrow_mut() = None;
        imp.avatar.set_custom_image(None::<&gdk::Texture>);
        imp.name.set_label("");
        imp.verified.set_kind(None);
        imp.level.set_visible(false);
        imp.live_badge.set_visible(false);
        imp.sign.set_label("");
        imp.stats.set_label("");
    }
}

fn live_user_stats(attentions: u64, area: &str) -> String {
    let fans = format!("{} 粉丝", format_views(attentions));
    if area.is_empty() {
        fans
    } else {
        format!("{fans} · {area}")
    }
}

impl Default for UserCard {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_user_stats_formats_fans_and_optional_area() {
        assert_eq!(live_user_stats(12_345, "英雄联盟"), "1.2万 粉丝 · 英雄联盟");
        assert_eq!(live_user_stats(500, ""), "500 粉丝");
    }

    // GDK_BACKEND=x11 xvfb-run -a cargo test -p bilinux user_card -- --ignored --test-threads=1
    // One test: GTK may only be initialised on one thread per process.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn user_card_widget_checks() {
        adw::init().expect("display");
        unbind_resets_motion();
        surface_is_inset_by_the_card_margin();
        user_bind_renders_level_and_line_order();
        live_user_bind_updates_badge_and_unbind_clears();
    }

    fn user_bind_renders_level_and_line_order() {
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let card = UserCard::new();
        let imp = card.imp();
        let obj = UserObject::new(bili_api::UserSearchItem {
            mid: 7,
            uname: "tester".into(),
            usign: "bio".into(),
            fans: 1200,
            videos: 8,
            level: 5,
            official_type: 0,
            ..bili_api::UserSearchItem::default()
        });
        card.bind(&obj, &cache);
        assert_eq!(imp.level.tooltip_text().as_deref(), Some("Lv5"));
        assert!(imp.verified.is_visible());
        assert_eq!(imp.verified.tooltip_text().as_deref(), Some("个人认证"));
        assert!(imp.level.is_visible());
        assert!(!imp.live_badge.is_visible());
        assert!(imp.stats.is_visible());
        assert!(imp.sign.is_visible());
        assert_eq!(
            imp.stats.next_sibling().as_ref(),
            Some(imp.sign.upcast_ref())
        );

        let zero_lvl = UserObject::new(bili_api::UserSearchItem {
            mid: 8,
            uname: "zero".into(),
            level: 0,
            ..bili_api::UserSearchItem::default()
        });
        card.bind(&zero_lvl, &cache);
        assert!(!imp.verified.is_visible());
        assert!(!imp.level.is_visible());

        card.unbind();
        assert!(!imp.level.is_visible());
        assert!(!imp.verified.is_visible());
    }

    fn unbind_resets_motion() {
        let card = UserCard::new();
        let imp = card.imp();
        imp.motion.animate_hover(true);
        imp.motion.animate_press();
        imp.motion.set_progress(0.6, 0.4);
        imp.avatar_zoom.set_zoom(0.6);
        card.unbind();
        assert_eq!(imp.motion.hover(), 0.0);
        assert_eq!(imp.motion.press(), 0.0);
        assert!(!imp.motion.pressing());
        assert_eq!(imp.avatar_zoom.zoom(), 0.0);
        assert!(!imp.motion.is_animating());
    }

    fn surface_is_inset_by_the_card_margin() {
        let card = UserCard::new();
        let imp = card.imp();
        // `measure` includes the child's margins: the card adds nothing
        // around its surface, the shadow margin is the surface's own.
        let (card_min, _, _, _) = card.measure(gtk4::Orientation::Horizontal, -1);
        let (surface_min, _, _, _) = imp.surface.measure(gtk4::Orientation::Horizontal, -1);
        assert_eq!(card_min, surface_min);
        for margin in [
            imp.surface.margin_top(),
            imp.surface.margin_bottom(),
            imp.surface.margin_start(),
            imp.surface.margin_end(),
        ] {
            assert_eq!(margin, FEED_CARD_MARGIN);
        }
        assert!(imp.surface.has_css_class("bilinux-feed-card"));
    }

    fn live_user_bind_updates_badge_and_unbind_clears() {
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let card = UserCard::new();
        let imp = card.imp();
        assert!(!imp.live_badge.is_visible());
        let live_obj = LiveUserObject::new(bili_api::LiveUserItem {
            uid: 10,
            uname: "直播主播".into(),
            face: String::new(),
            room_id: 888,
            is_live: true,
            attentions: 12_345,
            area: "英雄联盟".into(),
        });
        card.bind_live_user(&live_obj, &cache);
        assert_eq!(imp.name.label(), "直播主播");
        assert!(imp.live_badge.is_visible());
        assert!(!imp.sign.is_visible());
        assert_eq!(imp.stats.label(), "1.2万 粉丝 · 英雄联盟");

        card.unbind();
        assert!(!imp.live_badge.is_visible());
        assert_eq!(imp.name.label(), "");
        assert_eq!(imp.stats.label(), "");
    }
}
