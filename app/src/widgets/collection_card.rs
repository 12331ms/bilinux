//! One UP space collection (season, series or favourite folder) card:
//! 16:9 cover with an optional top-left badge and a bottom-right count,
//! a fixed two-line title slot, and an update-date caption.
//!
//! Shares the `CardMotion` + `snapshot_media_card` + `FEED_CELL_WIDTH` shell with
//! `FeedCard` and `SearchResultCard`.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use bili_api::{CollectionKind, FavFolder, SpaceCollection};
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::cover_cache::CoverCache;
use crate::feed_model::{FEED_CARD_MARGIN, FEED_CELL_WIDTH, format_card_pubdate, format_views};
use crate::theme;
use crate::widgets::card_motion::{CardMotion, snapshot_media_card};
use crate::widgets::cover_picture::CoverPicture;
use crate::widgets::fav_folder_card::folder_sub2;
use crate::widgets::feed_card::{COVER_RADIUS, TITLE_PROBE};
use crate::widgets::stats_row::local_now;

// gio list-store item wrapping a bili_api::SpaceCollection (read-only).
glib::wrapper! {
    pub struct CollectionObject(ObjectSubclass<objects::CollectionObjectImp>);
}

mod objects {
    use super::*;

    #[derive(Default)]
    pub struct CollectionObjectImp {
        pub item: OnceCell<SpaceCollection>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CollectionObjectImp {
        type ParentType = glib::Object;
        type Type = super::CollectionObject;
        const NAME: &'static str = "BilinuxCollectionObject";
    }

    impl ObjectImpl for CollectionObjectImp {}
}

impl CollectionObject {
    pub(crate) fn new(item: SpaceCollection) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("collection item set once");
        this
    }

    pub fn item(&self) -> &SpaceCollection {
        self.imp()
            .item
            .get()
            .expect("collection item set in constructor")
    }
}

/// Cover bottom-right count badge text.
pub fn collection_count_text(total: u64) -> String {
    format!("{} 个视频", format_views(total))
}

/// Update-date caption (`None` when timestamp is missing/non-positive).
pub fn collection_updated_text(updated_at: i64, now: i64, utc_offset: i64) -> Option<String> {
    format_card_pubdate(updated_at, now, utc_offset).map(|date| format!("更新于 {date}"))
}

mod imp {
    use super::*;

    pub struct CollectionCard {
        pub(super) surface: gtk4::Box,
        pub(super) cover: CoverPicture,
        pub(super) kind_badge: gtk4::Label,
        pub(super) count_badge: gtk4::Label,
        pub(super) title: gtk4::Label,
        pub(super) caption: gtk4::Label,
        pub(super) base_url: RefCell<String>,
        pub(super) request_url: Rc<RefCell<Option<String>>>,
        pub(super) cache: RefCell<Option<Rc<CoverCache>>>,
        pub(super) motion: Rc<CardMotion>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CollectionCard {
        type ParentType = gtk4::Widget;
        type Type = super::CollectionCard;
        const NAME: &'static str = "BilinuxCollectionCard";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }

        fn new() -> Self {
            let kind_badge = gtk4::Label::builder()
                .css_classes(["bilinux-duration"])
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .halign(gtk4::Align::Start)
                .valign(gtk4::Align::Start)
                .margin_top(6)
                .margin_start(6)
                .margin_end(6)
                .build();
            let count_badge = gtk4::Label::builder()
                .css_classes(["bilinux-duration"])
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .halign(gtk4::Align::End)
                .valign(gtk4::Align::End)
                .margin_bottom(6)
                .margin_start(6)
                .margin_end(6)
                .build();
            Self {
                surface: gtk4::Box::new(gtk4::Orientation::Vertical, 0),
                cover: CoverPicture::new(),
                kind_badge,
                count_badge,
                title: gtk4::Label::builder()
                    .wrap(true)
                    .lines(2)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .yalign(0.0)
                    .halign(gtk4::Align::Fill)
                    .css_classes(["bilinux-feed-title"])
                    .build(),
                caption: gtk4::Label::builder()
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .css_classes(["bilinux-feed-caption", "dim-label"])
                    .build(),
                base_url: RefCell::new(String::new()),
                request_url: Rc::new(RefCell::new(None)),
                cache: RefCell::new(None),
                motion: CardMotion::new(),
            }
        }
    }

    impl ObjectImpl for CollectionCard {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            self.cover.add_css_class("bilinux-cover");
            self.cover.set_radius(COVER_RADIUS);
            let overlay = gtk4::Overlay::new();
            overlay.set_child(Some(&self.cover));
            overlay.add_overlay(&self.kind_badge);
            overlay.add_overlay(&self.count_badge);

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

            self.surface.add_css_class("bilinux-feed-card");
            self.surface.add_css_class(theme::MEDIA_CARD);
            self.surface.set_margin_top(FEED_CARD_MARGIN);
            self.surface.set_margin_bottom(FEED_CARD_MARGIN);
            self.surface.set_margin_start(FEED_CARD_MARGIN);
            self.surface.set_margin_end(FEED_CARD_MARGIN);
            self.surface.append(&overlay);
            self.surface.append(&body);
            self.surface.set_parent(&*obj);
            obj.set_width_request(FEED_CELL_WIDTH);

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
            self.motion.stop();
            self.surface.unparent();
        }
    }

    impl WidgetImpl for CollectionCard {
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

    impl CollectionCard {
        pub(super) fn request_cover(&self, cover_w: i32) {
            let Some(cache) = self.cache.borrow().clone() else {
                return;
            };
            let base = self.base_url.borrow().clone();
            if base.is_empty() {
                return;
            }
            cache.request_picture(&self.cover, &self.request_url, &base, cover_w);
        }
    }
}

glib::wrapper! {
    pub struct CollectionCard(ObjectSubclass<imp::CollectionCard>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl CollectionCard {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn bind(&self, object: &CollectionObject, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let item = object.item();
        imp.title.set_label(&item.title);
        imp.kind_badge.set_label(item.kind.label());
        imp.kind_badge.set_visible(true);
        match item.kind {
            CollectionKind::Season => imp.kind_badge.add_css_class(theme::DYN_BADGE_LIVE),
            CollectionKind::Series => imp.kind_badge.remove_css_class(theme::DYN_BADGE_LIVE),
        }
        imp.count_badge
            .set_label(&collection_count_text(item.total));
        let (now, offset) = local_now();
        let caption = collection_updated_text(item.updated_at, now, offset).unwrap_or_default();
        self.bind_caption_and_cover(&caption, &item.cover, cache);
    }

    pub(crate) fn bind_fav(&self, folder: &FavFolder, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        imp.title.set_label(&folder.title);
        imp.kind_badge.remove_css_class(theme::DYN_BADGE_LIVE);
        imp.kind_badge.set_label("私密");
        imp.kind_badge.set_visible(!folder.is_public());
        let count = u64::try_from(folder.media_count).unwrap_or(0);
        imp.count_badge
            .set_label(&format!("{} 个内容", format_views(count)));
        let (now, offset) = local_now();
        let caption = folder_sub2(folder, now, offset);
        self.bind_caption_and_cover(&caption, &folder.cover, cache);
    }

    fn bind_caption_and_cover(&self, caption: &str, base: &str, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        imp.caption.set_label(caption);
        imp.caption.set_visible(!caption.is_empty());
        imp.cover.set_texture(None);
        *imp.base_url.borrow_mut() = base.to_owned();
        *imp.request_url.borrow_mut() = None;
        *imp.cache.borrow_mut() = Some(Rc::clone(cache));
        imp.cover.forget_reported_width();
        imp.cover.queue_draw();
        if imp.cover.width() > 0 && !base.is_empty() {
            imp.request_cover(imp.cover.width());
        }
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        imp.motion.stop();
        imp.cover.reset_motion();
        imp.cover.set_texture(None);
        imp.base_url.borrow_mut().clear();
        *imp.request_url.borrow_mut() = None;
        *imp.cache.borrow_mut() = None;
        imp.kind_badge.remove_css_class(theme::DYN_BADGE_LIVE);
        imp.kind_badge.set_label("");
        imp.kind_badge.set_visible(false);
        imp.count_badge.set_label("");
        imp.title.set_label("");
        imp.caption.set_label("");
        imp.caption.set_visible(false);
    }
}

impl Default for CollectionCard {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::Client;
    use libadwaita as adw;

    const CST: i64 = 8 * 3600;

    #[test]
    fn count_and_updated_text_format() {
        assert_eq!(collection_count_text(26), "26 个视频");
        assert_eq!(
            collection_count_text(12_345),
            format!("{} 个视频", format_views(12_345))
        );
        let now = 1_795_000_000;
        assert_eq!(collection_updated_text(0, now, CST), None);
        assert_eq!(
            collection_updated_text(now - 30, now, CST).as_deref(),
            Some("更新于 刚刚")
        );
    }

    // One test per process: GTK may only be initialised once.
    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux collection_card_widget_checks -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn collection_card_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();
        crate::pages::home::install_css();

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let card = CollectionCard::new();

        let season = CollectionObject::new(SpaceCollection {
            id: 1,
            mid: 42,
            kind: CollectionKind::Season,
            title: "样片日记".to_owned(),
            description: String::new(),
            cover: String::new(),
            total: 26,
            updated_at: 1_700_000_000,
        });
        card.bind(&season, &cache);
        let imp = card.imp();
        assert_eq!(imp.kind_badge.text(), "合集");
        assert!(imp.kind_badge.has_css_class(theme::DYN_BADGE_LIVE));
        assert_eq!(imp.count_badge.text(), "26 个视频");
        assert_eq!(imp.title.text(), "样片日记");
        assert!(imp.caption.is_visible());

        let series = CollectionObject::new(SpaceCollection {
            id: 2,
            mid: 42,
            kind: CollectionKind::Series,
            title: "科普系列".to_owned(),
            description: String::new(),
            cover: String::new(),
            total: 13,
            updated_at: 0,
        });
        card.bind(&series, &cache);
        assert_eq!(imp.kind_badge.text(), "系列");
        assert!(!imp.kind_badge.has_css_class(theme::DYN_BADGE_LIVE));
        assert_eq!(imp.count_badge.text(), "13 个视频");
        assert!(!imp.caption.is_visible());

        let mut folder = FavFolder {
            id: 1,
            title: "收藏的演出".into(),
            intro: String::new(),
            cover: String::new(),
            attr: 1,
            media_count: 40,
            mtime: 0,
        };
        card.bind_fav(&folder, &cache);
        assert!(imp.surface.has_css_class(theme::MEDIA_CARD));
        assert_eq!(imp.title.text(), "收藏的演出");
        assert_eq!(imp.title.lines(), 2);
        assert!(imp.kind_badge.is_visible());
        assert_eq!(imp.kind_badge.text(), "私密");
        assert_eq!(imp.count_badge.text(), "40 个内容");
        assert!(imp.caption.is_visible());
        assert_eq!(imp.caption.text(), "默认收藏夹");
        folder.attr = 2;
        card.bind_fav(&folder, &cache);
        assert!(!imp.kind_badge.is_visible());
        assert!(!imp.caption.is_visible());
        folder.mtime = 1_700_000_000;
        card.bind_fav(&folder, &cache);
        assert!(imp.caption.is_visible());
        assert!(imp.caption.text().starts_with("更新于 "));
        card.unbind();
        card.bind(&season, &cache);
        assert!(imp.kind_badge.is_visible());
        assert_eq!(imp.kind_badge.text(), "合集");

        imp.motion.set_progress(0.5, 0.25);
        card.unbind();
        assert_eq!(imp.motion.hover(), 0.0);
        assert_eq!(imp.motion.press(), 0.0);
        assert!(!imp.motion.is_animating());
        assert!(!imp.kind_badge.has_css_class(theme::DYN_BADGE_LIVE));
        assert!(imp.title.text().is_empty());
        assert!(imp.count_badge.text().is_empty());
    }
}
