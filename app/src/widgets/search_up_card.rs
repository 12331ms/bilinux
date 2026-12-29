//! Best-match UP card at the top of the search page's 综合 tab: a static
//! card (rest shadow, no hover / press motion) with a header — avatar, name
//! (+ 直播中 while live), "N 粉丝 · N 个视频", signature — and up to 3 of
//! the UP's latest uploads (compact horizontal 120×68 strips in wide mode so
//! card height matches the header; vertical 16:9 blocks in narrow mode). The
//! row is hidden when the UP has no uploads.
//!
//! The header and every video block are flat buttons: focusable, activated
//! by click / Enter / Space. The header emits `space-activated (mid, name)`,
//! a block `video-activated (bvid)`. One-off widget built for one user (not
//! recycled); covers come through `CoverCache::request_picture` with a
//! per-block late-result guard.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use bili_api::{UpVideo, UserSearchItem};
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::feed_model::{
    FEED_CARD_MARGIN, GRID_MARGIN, format_card_pubdate, format_duration, format_views,
};
use crate::widgets::bili_badge::OfficialBadge;
use crate::widgets::card_motion::snapshot_card;
use crate::widgets::cover_picture::CoverPicture;
use crate::widgets::feed_card::{COVER_RADIUS, TITLE_PROBE};
use crate::widgets::stats_row::local_now;

/// Upload slots in the row (the endpoint sends at most 3).
pub const UP_VIDEO_SLOTS: usize = 3;
/// Compact horizontal cover size in wide mode (> 900 px).
const WIDE_COVER_WIDTH: i32 = 120;
const WIDE_COVER_HEIGHT: i32 = 68;
const WIDE_COVER_RADIUS: f32 = 8.0;
/// Header width floor in wide mode when upload strips sit beside it.
const WIDE_HEADER_WIDTH: i32 = 260;

/// "N 粉丝 · N 个视频".
pub fn up_stats(fans: u64, videos: u64) -> String {
    format!(
        "{} 粉丝 · {} 个视频",
        format_views(fans),
        format_views(videos)
    )
}

fn video_meta(views: u64, pubdate: i64, now: i64, offset: i64) -> String {
    let views = format_views(views);
    match format_card_pubdate(pubdate, now, offset) {
        Some(date) if !date.is_empty() => format!("{views} · {date}"),
        _ => views,
    }
}

/// One upload block's cover and layout containers.
struct Block {
    container: gtk4::Box,
    overlay: gtk4::Overlay,
    meta_box: gtk4::Box,
    cover: CoverPicture,
    base: String,
    /// Current request URL (late-result guard, see `request_picture`).
    slot: Rc<RefCell<Option<String>>>,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct SearchUpCard {
        /// The visible card; the card's only child.
        pub(super) surface: OnceCell<gtk4::Box>,
        pub(super) header: OnceCell<gtk4::Button>,
        pub(super) header_labels: OnceCell<[gtk4::Label; 3]>,
        pub(super) avatar: OnceCell<adw::Avatar>,
        pub(super) expanded_box: OnceCell<gtk4::Box>,
        pub(super) video_row: OnceCell<gtk4::Box>,
        /// Upload buttons, in row order.
        pub(super) video_buttons: RefCell<Vec<gtk4::Button>>,
        pub(super) blocks: RefCell<Vec<Block>>,
        pub(super) item: OnceCell<UserSearchItem>,
        pub(super) cache: OnceCell<Rc<CoverCache>>,
        /// `notify::dark` handler (shadow set switch); disconnected in
        /// `dispose`.
        pub(super) dark_handler: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) tab_open_set: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SearchUpCard {
        type ParentType = gtk4::Widget;
        type Type = super::SearchUpCard;
        const NAME: &'static str = "BilinuxSearchUpCard";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }
    }

    impl ObjectImpl for SearchUpCard {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("space-activated")
                        .param_types([i64::static_type(), String::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("video-activated")
                        .param_types([String::static_type()])
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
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
            if let Some(surface) = self.surface.get() {
                surface.unparent();
            }
        }
    }

    impl WidgetImpl for SearchUpCard {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            if let Some(surface) = self.surface.get() {
                snapshot_card(&*self.obj(), surface, snapshot, 0.0, 0.0);
            }
        }
    }
}

glib::wrapper! {
    pub struct SearchUpCard(ObjectSubclass<imp::SearchUpCard>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl SearchUpCard {
    /// Card for `item` (avatar and covers load through `cache`).
    pub fn new(item: UserSearchItem, cache: &Rc<CoverCache>) -> Self {
        let this: Self = glib::Object::new();
        this.build(item, cache);
        this
    }

    pub fn connect_space_activated<F: Fn(&Self, i64, &str) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("space-activated", false, move |values| {
            let card = values[0].get::<SearchUpCard>().expect("card arg");
            let mid = values[1].get::<i64>().expect("mid arg");
            let name = values[2].get::<&str>().expect("name arg");
            f(&card, mid, name);
            None
        })
    }

    pub fn connect_video_activated<F: Fn(&Self, &str) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("video-activated", false, move |values| {
            let card = values[0].get::<SearchUpCard>().expect("card arg");
            let bvid = values[1].get::<&str>().expect("bvid arg");
            f(&card, bvid);
            None
        })
    }

    /// The header button (avatar / name → space).
    pub fn header(&self) -> &gtk4::Button {
        self.imp().header.get().expect("built in new")
    }

    pub fn set_narrow(&self, narrow: bool) {
        let imp = self.imp();
        let has_videos = imp.video_row.get().is_some();
        if let Some(expanded) = imp.expanded_box.get() {
            expanded.set_orientation(if narrow {
                gtk4::Orientation::Vertical
            } else {
                gtk4::Orientation::Horizontal
            });
            expanded.set_spacing(12);
        }
        if let Some(header) = imp.header.get() {
            header.set_size_request(
                if narrow || !has_videos {
                    -1
                } else {
                    WIDE_HEADER_WIDTH
                },
                -1,
            );
            header.set_hexpand(narrow || !has_videos);
        }
        if let Some([name, stats, sign]) = imp.header_labels.get() {
            let cap = !narrow && has_videos;
            name.set_max_width_chars(if cap { 18 } else { -1 });
            stats.set_max_width_chars(if cap { 22 } else { -1 });
            sign.set_max_width_chars(if cap { 22 } else { -1 });
        }
        if let Some(row) = imp.video_row.get() {
            row.set_hexpand(true);
            row.set_spacing(if narrow { 12 } else { 8 });
        }
        for block in imp.blocks.borrow().iter() {
            if narrow {
                block.container.set_orientation(gtk4::Orientation::Vertical);
                block.container.set_spacing(4);
                block.overlay.set_halign(gtk4::Align::Fill);
                block.overlay.set_valign(gtk4::Align::Fill);
                block.meta_box.set_valign(gtk4::Align::Start);
                block.cover.clear_fixed_size();
                block.cover.set_radius(COVER_RADIUS);
            } else {
                block
                    .container
                    .set_orientation(gtk4::Orientation::Horizontal);
                block.container.set_spacing(8);
                block.overlay.set_halign(gtk4::Align::Start);
                block.overlay.set_valign(gtk4::Align::Center);
                block.meta_box.set_valign(gtk4::Align::Center);
                block
                    .cover
                    .set_fixed_size(WIDE_COVER_WIDTH, WIDE_COVER_HEIGHT);
                block.cover.set_radius(WIDE_COVER_RADIUS);
            }
        }
    }

    /// Upload buttons, in row order.
    pub fn video_buttons(&self) -> Vec<gtk4::Button> {
        self.imp().video_buttons.borrow().clone()
    }

    /// Attach right-click tab-open menu and middle-click background open onto
    /// each recent upload button (idempotent).
    pub fn set_tab_open(&self, hooks: crate::tab_open::TabOpenHooks) {
        let imp = self.imp();
        if imp.tab_open_set.replace(true) {
            return;
        }
        let Some(item) = imp.item.get() else {
            return;
        };
        let buttons = imp.video_buttons.borrow();
        for (button, video) in buttons.iter().zip(item.recent.iter().take(UP_VIDEO_SLOTS)) {
            if let Some(spec) = crate::tab_open::spec_from_up_video(video, &item.uname) {
                crate::tab_open::attach_tab_open_widget(button, hooks.clone(), spec);
            }
        }
    }

    fn build(&self, item: UserSearchItem, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let _ = imp.cache.set(Rc::clone(cache));

        let avatar = adw::Avatar::new(48, Some(&item.uname), true);
        let verified = OfficialBadge::avatar(16);
        verified.set_search_type(item.official_type);
        let name = gtk4::Label::builder()
            .label(&item.uname)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .css_classes(["bilinux-feed-title"])
            .build();
        let name_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        name_row.append(&name);
        if item.is_live {
            // Accent pill: same look as the top-3 rank badge.
            let live = gtk4::Label::builder()
                .label("直播中")
                .valign(gtk4::Align::Center)
                .css_classes(["bilinux-duration", "bilinux-rank", "bilinux-rank-top"])
                .build();
            name_row.append(&live);
        }
        let stats = gtk4::Label::builder()
            .label(up_stats(item.fans, item.videos))
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .css_classes(["bilinux-feed-caption", "dim-label"])
            .build();
        let sign = gtk4::Label::builder()
            .label(&item.usign)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .xalign(0.0)
            .visible(!item.usign.is_empty())
            .css_classes(["bilinux-feed-caption", "dim-label"])
            .build();
        let lines = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(2)
            .valign(gtk4::Align::Center)
            .hexpand(true)
            .build();
        lines.append(&name_row);
        lines.append(&stats);
        lines.append(&sign);
        let header_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        header_box.append(&verified.overlay(&avatar));
        header_box.append(&lines);
        let header = gtk4::Button::builder()
            .child(&header_box)
            .css_classes(["flat"])
            .build();
        {
            let weak = self.downgrade();
            header.connect_clicked(move |_| {
                let Some(card) = weak.upgrade() else {
                    return;
                };
                let Some(item) = card.imp().item.get() else {
                    return;
                };
                let (mid, name) = (item.mid, item.uname.clone());
                card.emit_by_name::<()>("space-activated", &[&mid.to_value(), &name]);
            });
        }

        let expanded_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(12)
            .build();
        expanded_box.append(&header);
        let surface = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        surface.set_css_classes(&["bilinux-feed-card", crate::theme::UP_CARD]);
        surface.set_margin_top(FEED_CARD_MARGIN * 2);
        surface.set_margin_bottom(FEED_CARD_MARGIN);
        surface.set_margin_start(GRID_MARGIN + FEED_CARD_MARGIN);
        surface.set_margin_end(GRID_MARGIN + FEED_CARD_MARGIN);
        let mut video_row = None;
        if !item.recent.is_empty() {
            let row = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(16)
                .homogeneous(true)
                .build();
            let (now, offset) = local_now();
            for (index, video) in item.recent.iter().take(UP_VIDEO_SLOTS).enumerate() {
                let button = self.video_block(index, video, now, offset);
                row.append(&button);
                imp.video_buttons.borrow_mut().push(button);
            }
            // Empty slots keep each block a third of the row.
            for _ in item.recent.len()..UP_VIDEO_SLOTS {
                row.append(&gtk4::Box::new(gtk4::Orientation::Vertical, 0));
            }
            expanded_box.append(&row);
            video_row = Some(row);
        }
        surface.append(&expanded_box);
        surface.set_parent(self);

        if !item.avatar.is_empty() {
            let url = crate::cover_cache::avatar_url(&item.avatar);
            let weak = avatar.downgrade();
            cache.request_once(&url, move |texture| {
                let Some(texture) = texture else {
                    return;
                };
                if let Some(avatar) = weak.upgrade() {
                    crate::cover_cache::set_avatar_image(&avatar, texture);
                }
            });
        }
        let _ = imp.surface.set(surface);
        let _ = imp.header.set(header);
        let _ = imp.header_labels.set([name, stats, sign]);
        let _ = imp.avatar.set(avatar);
        let _ = imp.expanded_box.set(expanded_box);
        if let Some(row) = video_row {
            let _ = imp.video_row.set(row);
        }
        self.set_narrow(false);
        let _ = imp.item.set(item);
    }

    fn video_block(&self, index: usize, video: &UpVideo, now: i64, offset: i64) -> gtk4::Button {
        let cover = CoverPicture::new();
        cover.add_css_class("bilinux-cover");
        cover.set_radius(WIDE_COVER_RADIUS);
        let overlay = gtk4::Overlay::new();
        overlay.set_child(Some(&cover));
        if video.duration > 0 {
            overlay.add_overlay(
                &gtk4::Label::builder()
                    .label(format_duration(video.duration))
                    .css_classes(["bilinux-duration"])
                    .halign(gtk4::Align::End)
                    .valign(gtk4::Align::End)
                    .margin_bottom(4)
                    .margin_end(4)
                    .build(),
            );
        }
        let title = gtk4::Label::builder()
            .label(&video.title)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .lines(2)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .max_width_chars(24)
            .xalign(0.0)
            .yalign(0.0)
            .hexpand(true)
            .css_classes(["bilinux-feed-title"])
            .build();
        let probe = gtk4::Label::builder()
            .label(TITLE_PROBE)
            .css_classes(["bilinux-feed-title"])
            .build();
        let title_slot = gtk4::Stack::builder()
            .hhomogeneous(false)
            .vhomogeneous(true)
            .hexpand(true)
            .build();
        title_slot.add_child(&probe);
        title_slot.add_child(&title);
        title_slot.set_visible_child(&title);
        let meta = gtk4::Label::builder()
            .label(video_meta(video.view, video.pubdate, now, offset))
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .max_width_chars(24)
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["bilinux-feed-caption", "dim-label"])
            .build();
        let meta_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(4)
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .build();
        meta_box.append(&title_slot);
        meta_box.append(&meta);
        let container = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        container.append(&overlay);
        container.append(&meta_box);
        let button = gtk4::Button::builder()
            .child(&container)
            .css_classes(["flat", crate::theme::UP_VIDEO])
            .build();
        {
            let weak = self.downgrade();
            let bvid = video.bvid.clone();
            button.connect_clicked(move |_| {
                if let Some(card) = weak.upgrade() {
                    card.emit_by_name::<()>("video-activated", &[&bvid]);
                }
            });
        }
        {
            let weak = self.downgrade();
            cover.set_width_callback(move |w| {
                if let Some(card) = weak.upgrade() {
                    card.request_cover(index, w);
                }
            });
        }
        self.imp().blocks.borrow_mut().push(Block {
            container,
            overlay,
            meta_box,
            cover,
            base: video.cover.clone(),
            slot: Rc::new(RefCell::new(None)),
        });
        button
    }

    fn request_cover(&self, index: usize, width: i32) {
        let imp = self.imp();
        let Some(cache) = imp.cache.get().cloned() else {
            return;
        };
        let (cover, base, slot) = {
            let blocks = imp.blocks.borrow();
            let Some(block) = blocks.get(index) else {
                return;
            };
            (
                block.cover.clone(),
                block.base.clone(),
                Rc::clone(&block.slot),
            )
        };
        cache.request_picture(&cover, &slot, &base, width);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_line_counts_fans_and_videos() {
        assert_eq!(
            up_stats(339, 12),
            format!("{} 粉丝 · {} 个视频", format_views(339), format_views(12))
        );
    }

    #[test]
    fn video_meta_joins_views_and_optional_date() {
        let now = 1_700_000_000;
        let pubdate = now - 3 * 86_400;
        assert_eq!(video_meta(12_300, 0, now, 0), format_views(12_300));
        assert_eq!(
            video_meta(12_300, pubdate, now, 0),
            format!(
                "{} · {}",
                format_views(12_300),
                format_card_pubdate(pubdate, now, 0).expect("date")
            )
        );
    }

    fn video(bvid: &str) -> UpVideo {
        UpVideo {
            bvid: bvid.to_owned(),
            title: "t".to_owned(),
            ..UpVideo::default()
        }
    }

    // GDK_BACKEND=x11 xvfb-run -a cargo test -p bilinux search_up_card -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn search_up_card_widget_checks() {
        adw::init().expect("display");
        crate::theme::install();
        crate::pages::home::install_css();
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let item = UserSearchItem {
            mid: 7,
            uname: "up".to_owned(),
            official_type: 1,
            usign: "一个非常长的个性签名用来验证宽屏下头部不会被签名撑得过宽而挤压视频槽"
                .to_owned(),
            recent: vec![video("BV1"), video("BV2"), video("BV3")],
            ..UserSearchItem::default()
        };
        let card = SearchUpCard::new(item, &cache);
        let spaces = Rc::new(RefCell::new(Vec::new()));
        let videos = Rc::new(RefCell::new(Vec::new()));
        {
            let spaces = Rc::clone(&spaces);
            card.connect_space_activated(move |_, mid, name| {
                spaces.borrow_mut().push((mid, name.to_owned()))
            });
        }
        {
            let videos = Rc::clone(&videos);
            card.connect_video_activated(move |_, bvid| videos.borrow_mut().push(bvid.to_owned()));
        }
        let avatar = card.imp().avatar.get().unwrap();
        let badge = avatar
            .next_sibling()
            .and_downcast::<OfficialBadge>()
            .unwrap();
        assert_eq!(badge.tooltip_text().as_deref(), Some("机构认证"));
        assert!(badge.is_visible());
        assert!(card.header().is_focusable());
        card.header().emit_clicked();
        let buttons = card.video_buttons();
        assert_eq!(buttons.len(), 3);
        buttons[1].emit_clicked();
        assert_eq!(*spaces.borrow(), vec![(7, "up".to_owned())]);
        assert_eq!(*videos.borrow(), vec!["BV2".to_owned()]);

        card.set_narrow(true);
        let expanded = card.imp().expanded_box.get().expect("expanded");
        assert_eq!(expanded.orientation(), gtk4::Orientation::Vertical);
        assert_eq!(expanded.spacing(), 12);
        {
            let blocks = card.imp().blocks.borrow();
            assert_eq!(
                blocks[0].container.orientation(),
                gtk4::Orientation::Vertical
            );
            assert_eq!(
                blocks[0].cover.request_mode(),
                gtk4::SizeRequestMode::HeightForWidth
            );
        }
        card.set_narrow(false);
        assert_eq!(expanded.orientation(), gtk4::Orientation::Horizontal);
        assert_eq!(expanded.spacing(), 12);
        {
            let blocks = card.imp().blocks.borrow();
            assert_eq!(
                blocks[0].container.orientation(),
                gtk4::Orientation::Horizontal
            );
            assert_eq!(
                blocks[0].cover.measure(gtk4::Orientation::Horizontal, -1).0,
                WIDE_COVER_WIDTH
            );
            assert_eq!(
                blocks[0].cover.measure(gtk4::Orientation::Vertical, -1).0,
                WIDE_COVER_HEIGHT
            );
        }

        // Wide allocation stays compact (~100-125 px including margins) instead of scaling with width.
        let holder = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        holder.append(&card);
        let win = gtk4::Window::builder()
            .default_width(1920)
            .default_height(600)
            .child(&holder)
            .build();
        win.present();
        let ctx = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(150);
        while std::time::Instant::now() < deadline {
            while ctx.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let surface_h = card.imp().surface.get().expect("surface").height();
        assert!(
            (60..=130).contains(&surface_h),
            "wide SearchUpCard surface should stay compact, got {surface_h}px"
        );
        assert!(
            card.header().width() < 420,
            "wide header should not let long signature squeeze videos, got {}px",
            card.header().width()
        );
        win.close();

        let empty = SearchUpCard::new(UserSearchItem::default(), &cache);
        assert!(empty.video_buttons().is_empty(), "no uploads: no row");
        assert!(empty.header().hexpands());
    }
}
