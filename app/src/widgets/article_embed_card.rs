//! Embedded video / article link card inside an article body.
//!
//! Outer `BinLayout` widget draws
//! rest / hover shadows via [`card_motion::snapshot_card`] with
//! [`CardMotion::install_hover`] (no press scale, no CSS `box-shadow` /
//! `transition`), and disconnects its `StyleManager::dark` handler in
//! `dispose`.

use std::cell::RefCell;
use std::rc::Rc;

use bili_api::ArticleCard;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use libadwaita as adw;

use crate::feed_model::{FEED_CARD_MARGIN, format_views};
use crate::theme;
use crate::widgets::card_motion::{CardMotion, snapshot_card};
use crate::widgets::dyn_pics::PicTile;

/// Logical dimensions of the 16:10 embedded card cover.
pub const EMBED_COVER_W: i32 = 192;
pub const EMBED_COVER_H: i32 = 120;
pub const EMBED_COVER_RATIO: f64 = 16.0 / 10.0;
const EMBED_COVER_RADIUS: f32 = 10.0;

mod imp {
    use super::*;

    pub struct ArticleEmbedCard {
        pub(super) surface: gtk4::Box,
        pub(super) cover: PicTile,
        pub(super) cover_placeholder: gtk4::Image,
        pub(super) duration: gtk4::Label,
        pub(super) kind_badge: gtk4::Label,
        pub(super) title: gtk4::Label,
        pub(super) meta: gtk4::Label,
        pub(super) dark_handler: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) motion: Rc<CardMotion>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ArticleEmbedCard {
        type ParentType = gtk4::Widget;
        type Type = super::ArticleEmbedCard;
        const NAME: &'static str = "BilinuxArticleEmbedCard";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }

        fn new() -> Self {
            let cover = PicTile::plain(EMBED_COVER_RATIO, EMBED_COVER_W, 0, EMBED_COVER_RADIUS);
            cover.set_cover_fit(true);
            cover.set_size_request(EMBED_COVER_W, EMBED_COVER_H);
            cover.add_css_class(theme::ARTICLE_PIC);

            let cover_placeholder = gtk4::Image::builder()
                .icon_name(crate::icons::IMAGE)
                .pixel_size(24)
                .halign(gtk4::Align::Center)
                .valign(gtk4::Align::Center)
                .can_target(false)
                .css_classes([theme::ARTICLE_PIC_PH])
                .build();

            let duration = gtk4::Label::builder()
                .halign(gtk4::Align::End)
                .valign(gtk4::Align::End)
                .margin_end(6)
                .margin_bottom(6)
                .visible(false)
                .css_classes(["bilinux-duration"])
                .build();
            let kind_badge = gtk4::Label::builder()
                .label("专栏")
                .halign(gtk4::Align::Start)
                .valign(gtk4::Align::Start)
                .visible(false)
                .css_classes([theme::ARTICLE_EMBED_KIND])
                .build();
            let title = gtk4::Label::builder()
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .lines(2)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .css_classes(["bilinux-feed-title"])
                .build();
            let meta = gtk4::Label::builder()
                .single_line_mode(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .vexpand(true)
                .valign(gtk4::Align::End)
                .visible(false)
                .css_classes(["bilinux-feed-caption", "dim-label"])
                .build();

            Self {
                surface: gtk4::Box::new(gtk4::Orientation::Horizontal, 12),
                cover,
                cover_placeholder,
                duration,
                kind_badge,
                title,
                meta,
                dark_handler: RefCell::new(None),
                motion: CardMotion::new(),
            }
        }
    }

    impl ObjectImpl for ArticleEmbedCard {
        fn constructed(&self) {
            self.parent_constructed();
            theme::install();
            crate::pages::home::install_css();
            let obj = self.obj();

            let cover_overlay = gtk4::Overlay::builder()
                .child(&self.cover)
                .valign(gtk4::Align::Center)
                .overflow(gtk4::Overflow::Hidden)
                .build();
            cover_overlay.add_overlay(&self.cover_placeholder);
            cover_overlay.add_overlay(&self.duration);

            let info = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(6)
                .hexpand(true)
                .margin_top(8)
                .margin_bottom(8)
                .margin_end(12)
                .build();
            info.append(&self.kind_badge);
            info.append(&self.title);
            info.append(&self.meta);

            self.surface
                .set_css_classes(&["bilinux-feed-card", theme::ARTICLE_EMBED]);
            self.surface.set_margin_top(FEED_CARD_MARGIN);
            self.surface.set_margin_bottom(FEED_CARD_MARGIN);
            self.surface.set_margin_start(FEED_CARD_MARGIN);
            self.surface.set_margin_end(FEED_CARD_MARGIN);
            self.surface.append(&cover_overlay);
            self.surface.append(&info);
            self.surface.set_parent(&*obj);

            self.motion.install_hover(&*obj, |_| {});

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
            self.motion.stop();
            self.surface.unparent();
        }
    }

    impl WidgetImpl for ArticleEmbedCard {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            snapshot_card(
                &*self.obj(),
                &self.surface,
                snapshot,
                self.motion.hover(),
                0.0,
            );
        }
    }
}

glib::wrapper! {
    pub struct ArticleEmbedCard(ObjectSubclass<imp::ArticleEmbedCard>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl ArticleEmbedCard {
    /// Build an embedded card for a video or article [`ArticleCard`].
    pub fn new(card: &ArticleCard, on_activate: Option<Box<dyn Fn()>>) -> Self {
        let this: Self = glib::Object::new();
        let imp = this.imp();
        match card {
            ArticleCard::Video {
                title, duration, ..
            } => {
                imp.title.set_label(title);
                let dur = duration.trim();
                imp.duration.set_label(dur);
                imp.duration.set_visible(!dur.is_empty());
                imp.kind_badge.set_visible(false);
            }
            ArticleCard::Article { title, .. } => {
                imp.title.set_label(title);
                imp.duration.set_visible(false);
                imp.kind_badge.set_visible(true);
            }
            ArticleCard::Other { text } => {
                imp.title.set_label(text);
                imp.duration.set_visible(false);
                imp.kind_badge.set_visible(false);
            }
        }
        let meta = embed_meta_text(card);
        imp.meta.set_label(&meta);
        imp.meta.set_visible(!meta.is_empty());

        if let Some(on_activate) = on_activate {
            this.set_cursor_from_name(Some("pointer"));
            let click = gtk4::GestureClick::new();
            click.connect_released(move |gesture, _, _, _| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                on_activate();
            });
            this.add_controller(click);
        }
        this
    }

    pub fn cover_tile(&self) -> &PicTile {
        &self.imp().cover
    }

    pub fn hide_cover_placeholder(&self) {
        self.imp().cover_placeholder.set_visible(false);
    }
}

fn format_stat(raw: &str, suffix: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    if s.contains(suffix) {
        return s.to_owned();
    }
    if let Ok(n) = s.parse::<u64>() {
        return format!("{}{suffix}", format_views(n));
    }
    format!("{s}{suffix}")
}

/// Bottom metadata line for an embedded video / article card.
pub fn embed_meta_text(card: &ArticleCard) -> String {
    match card {
        ArticleCard::Video {
            author,
            play,
            danmaku,
            desc,
            ..
        } => {
            let mut parts = Vec::new();
            let author = author.trim();
            if !author.is_empty() {
                parts.push(author.to_owned());
            }
            let play_text = format_stat(play, "播放");
            if !play_text.is_empty() {
                parts.push(play_text);
            }
            let dm_text = format_stat(danmaku, "弹幕");
            if !dm_text.is_empty() {
                parts.push(dm_text);
            }
            if !parts.is_empty() {
                parts.join(" · ")
            } else {
                desc.lines().next().unwrap_or("").trim().to_owned()
            }
        }
        ArticleCard::Article { author, view, .. } => {
            let mut parts = Vec::new();
            let author = author.trim();
            if !author.is_empty() {
                parts.push(author.to_owned());
            }
            let view_text = format_stat(view, "阅读");
            if !view_text.is_empty() {
                parts.push(view_text);
            }
            parts.join(" · ")
        }
        ArticleCard::Other { .. } => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embed_meta_formats_video_and_article_metadata() {
        let video_full = ArticleCard::Video {
            bvid: "BV1GJ411x7h7".into(),
            title: "演示".into(),
            cover: String::new(),
            desc: "回退简介".into(),
            duration: "04:09".into(),
            author: "测试UP".into(),
            play: "12345".into(),
            danmaku: "88".into(),
        };
        assert_eq!(embed_meta_text(&video_full), "测试UP · 1.2万播放 · 88弹幕");

        let video_preformatted = ArticleCard::Video {
            bvid: "BV1GJ411x7h7".into(),
            title: "演示".into(),
            cover: String::new(),
            desc: String::new(),
            duration: String::new(),
            author: String::new(),
            play: "3.4万播放".into(),
            danmaku: String::new(),
        };
        assert_eq!(embed_meta_text(&video_preformatted), "3.4万播放");

        let video_fallback = ArticleCard::Video {
            bvid: "BV1GJ411x7h7".into(),
            title: "演示".into(),
            cover: String::new(),
            desc: "第一行简介\n第二行".into(),
            duration: String::new(),
            author: String::new(),
            play: String::new(),
            danmaku: String::new(),
        };
        assert_eq!(embed_meta_text(&video_fallback), "第一行简介");

        let article = ArticleCard::Article {
            opus_id: "1056".into(),
            title: "专栏".into(),
            cover: None,
            author: "专栏作者".into(),
            view: "3.7万阅读".into(),
        };
        assert_eq!(embed_meta_text(&article), "专栏作者 · 3.7万阅读");

        let article_num = ArticleCard::Article {
            opus_id: "1056".into(),
            title: "专栏".into(),
            cover: None,
            author: String::new(),
            view: "15000".into(),
        };
        assert_eq!(embed_meta_text(&article_num), "1.5万阅读");
    }
}
