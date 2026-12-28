//! Video block of a dynamics-feed card: 16:9 rounded cover with an info bar
//! and a bold one-line title.
//!
//! The cover is requested like the recommend card's: at the cover's real
//! width (reported by `CoverPicture` from snapshot when the width changes,
//! and re-read on bind / map for recycled blocks), deduplicated by URL, and
//! a late texture is dropped unless the URL still matches.
//!
//! The owning card drives [`DynVideoBlock::set_zoom`] from its hover value
//! (the same `1 + 0.03 · zoom` cover zoom as the recommend card).
//!
//! The same block shows live rooms, pgc episodes and ugc-season updates
//! ([`DynVideoBlock::bind_media`]): a top-left badge over the cover and a
//! caller-built bar (any empty part hidden). [`DynVideoBlock::bind`]
//! hides the badge, so videos look as before.

use std::cell::RefCell;
use std::rc::Rc;

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::cover_cache::CoverCache;
use crate::feed_model::{cover_size, format_duration, format_views};
use crate::widgets::cover_picture::CoverPicture;

/// Cover info bar (over-media color exception, see the home CSS).
pub const BAR_CLASS: &str = "bilinux-dyn-video-bar";
/// Narrower cover widths are transient allocations, not a real layout.
const MIN_COVER_WIDTH: i32 = 120;
/// Request-width cap (logical px), same as the recommend card.
const MAX_COVER_WIDTH: i32 = 1280;
/// Cover corner radius (logical px), same as the picture grid's.
const COVER_RADIUS: f32 = 10.0;

/// Bottom-bar text of [`DynVideoBlock::bind_media`]; empty parts are hidden.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BarText {
    /// Duration pill text (`4:12`).
    pub duration: String,
    pub left: String,
    pub right: String,
}

/// Badge look: accent fill (live now) or the over-media dark pill.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeTone {
    Accent,
    Muted,
}

mod imp {
    use super::*;

    pub struct DynVideoBlock {
        pub(super) cover: CoverPicture,
        pub(super) duration: gtk4::Label,
        pub(super) plays: gtk4::Label,
        pub(super) danmaku: gtk4::Label,
        pub(super) bar: gtk4::Box,
        /// Top-left badge over the cover (media kinds only).
        pub(super) badge: gtk4::Label,
        pub(super) title: gtk4::Label,
        /// Cover URL without a size suffix for the bound video.
        pub(super) base_url: RefCell<Option<String>>,
        /// Full URL requested for this bind cycle (late-result guard).
        pub(super) request_url: RefCell<Option<String>>,
        pub(super) cache: RefCell<Option<Rc<CoverCache>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DynVideoBlock {
        type ParentType = gtk4::Box;
        type Type = super::DynVideoBlock;
        const NAME: &'static str = "BilinuxDynVideoBlock";

        fn new() -> Self {
            let info =
                |classes: &[&str]| gtk4::Label::builder().css_classes(classes.to_vec()).build();
            Self {
                cover: CoverPicture::new(),
                duration: info(&["bilinux-duration"]),
                plays: info(&[]),
                danmaku: info(&[]),
                bar: gtk4::Box::new(gtk4::Orientation::Horizontal, 6),
                badge: gtk4::Label::builder()
                    .halign(gtk4::Align::Start)
                    .valign(gtk4::Align::Start)
                    .visible(false)
                    .css_classes(["bilinux-duration", crate::theme::DYN_BADGE])
                    .build(),
                title: gtk4::Label::builder()
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .css_classes([crate::theme::DYN_TITLE])
                    .build(),
                base_url: RefCell::new(None),
                request_url: RefCell::new(None),
                cache: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for DynVideoBlock {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            self.bar.set_valign(gtk4::Align::End);
            self.bar.add_css_class(BAR_CLASS);
            self.plays.set_valign(gtk4::Align::Center);
            self.danmaku.set_valign(gtk4::Align::Center);
            self.duration.set_valign(gtk4::Align::Center);
            let spacer = gtk4::Box::builder().hexpand(true).build();
            self.bar.append(&self.plays);
            self.bar.append(&self.danmaku);
            self.bar.append(&spacer);
            self.bar.append(&self.duration);
            // Clip the bar to the cover's rounded corners.
            let overlay = gtk4::Overlay::builder()
                .overflow(gtk4::Overflow::Hidden)
                .css_classes(["bilinux-dyn-video-cover"])
                .build();
            overlay.set_child(Some(&self.cover));
            overlay.add_overlay(&self.bar);
            overlay.add_overlay(&self.badge);

            self.cover.set_radius(COVER_RADIUS);
            obj.set_orientation(gtk4::Orientation::Vertical);
            obj.set_spacing(8);
            obj.append(&overlay);
            obj.append(&self.title);

            let weak = obj.downgrade();
            self.cover.set_width_callback(move |w| {
                if let Some(block) = weak.upgrade() {
                    block.imp().request_at(w);
                }
            });
            obj.connect_map(|block| block.imp().request_current());
        }
    }

    impl WidgetImpl for DynVideoBlock {}
    impl BoxImpl for DynVideoBlock {}

    impl DynVideoBlock {
        /// Request at the cover's current width (bind / map of a block that
        /// may already be allocated; the snapshot report does not repeat
        /// for an unchanged width).
        pub(super) fn request_current(&self) {
            self.request_at(self.cover.width());
        }

        fn request_at(&self, cover_w: i32) {
            if cover_w < MIN_COVER_WIDTH {
                return;
            }
            let Some(base) = self.base_url.borrow().clone() else {
                return;
            };
            let Some(cache) = self.cache.borrow().clone() else {
                return;
            };
            let scale = self
                .obj()
                .native()
                .and_then(|n| n.surface())
                .map_or(1.0, |s| s.scale());
            let (w, h) = cover_size(cover_w.min(MAX_COVER_WIDTH), scale);
            let url = bili_api::cover_url(&base, w, h);
            if self.request_url.borrow().as_deref() == Some(url.as_str()) {
                return;
            }
            *self.request_url.borrow_mut() = Some(url.clone());
            let alive_weak = self.obj().downgrade();
            let alive_guard = url.clone();
            let weak = self.obj().downgrade();
            let guard = url.clone();
            cache.request_while(
                &url,
                move || {
                    alive_weak.upgrade().is_some_and(|block| {
                        block.imp().request_url.borrow().as_deref() == Some(alive_guard.as_str())
                    })
                },
                move |texture| {
                    if let Some(block) = weak.upgrade()
                        && block.imp().request_url.borrow().as_deref() == Some(guard.as_str())
                        && let Some(texture) = texture
                    {
                        block.imp().cover.set_texture(Some(texture));
                    }
                },
            );
        }
    }
}

glib::wrapper! {
    pub struct DynVideoBlock(ObjectSubclass<imp::DynVideoBlock>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl DynVideoBlock {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn bind(&self, video: &bili_api::DynVideo, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let item = &video.item;
        imp.title.set_label(&item.title);
        imp.duration.set_label(&format_duration(item.duration));
        imp.duration.set_visible(item.duration > 0);
        imp.plays
            .set_label(&format!("{}播放", format_views(item.view)));
        imp.plays.set_visible(true);
        imp.danmaku
            .set_label(&format!("{}弹幕", format_views(video.danmaku)));
        imp.danmaku.set_visible(true);
        imp.bar.set_visible(true);
        self.set_badge(None);
        self.set_cover(&item.cover, cache);
    }

    /// Live room / pgc / ugc-season block: `badge` over the cover's top-left
    /// corner, `bar` as the bottom bar.
    pub fn bind_media(
        &self,
        cover: &str,
        title: &str,
        badge: Option<(&str, BadgeTone)>,
        bar: &BarText,
        cache: &Rc<CoverCache>,
    ) {
        let imp = self.imp();
        imp.title.set_label(title);
        for (label, text) in [
            (&imp.duration, &bar.duration),
            (&imp.plays, &bar.left),
            (&imp.danmaku, &bar.right),
        ] {
            label.set_label(text);
            label.set_visible(!text.is_empty());
        }
        imp.bar
            .set_visible(!bar.duration.is_empty() || !bar.left.is_empty() || !bar.right.is_empty());
        self.set_badge(badge);
        self.set_cover(cover, cache);
    }

    fn set_badge(&self, badge: Option<(&str, BadgeTone)>) {
        let label = &self.imp().badge;
        match badge.filter(|(text, _)| !text.is_empty()) {
            Some((text, tone)) => {
                label.set_label(text);
                if tone == BadgeTone::Accent {
                    label.add_css_class(crate::theme::DYN_BADGE_LIVE);
                } else {
                    label.remove_css_class(crate::theme::DYN_BADGE_LIVE);
                }
                label.set_visible(true);
            }
            None => {
                label.set_label("");
                label.remove_css_class(crate::theme::DYN_BADGE_LIVE);
                label.set_visible(false);
            }
        }
    }

    fn set_cover(&self, cover: &str, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        imp.cover.set_texture(None);
        imp.cover.forget_reported_width();
        *imp.base_url.borrow_mut() = (!cover.is_empty()).then(|| cover.to_owned());
        *imp.request_url.borrow_mut() = None;
        *imp.cache.borrow_mut() = Some(Rc::clone(cache));
        if self.is_mapped() {
            imp.request_current();
        }
    }

    /// Hover zoom of the cover in `[0, 1]` (redraw only).
    pub fn set_zoom(&self, zoom: f64) {
        self.imp().cover.set_zoom(zoom);
    }

    #[cfg(test)]
    pub fn zoom(&self) -> f64 {
        self.imp().cover.zoom()
    }

    /// Visible badge text and whether it has the live (accent) look.
    #[cfg(test)]
    pub fn badge(&self) -> Option<(String, bool)> {
        let badge = &self.imp().badge;
        badge.is_visible().then(|| {
            (
                badge.label().to_string(),
                badge.has_css_class(crate::theme::DYN_BADGE_LIVE),
            )
        })
    }

    /// Visible bar texts (duration, left, right; hidden parts empty).
    #[cfg(test)]
    pub fn bar(&self) -> [String; 3] {
        let imp = self.imp();
        [&imp.duration, &imp.plays, &imp.danmaku].map(|l| {
            if l.is_visible() {
                l.label().to_string()
            } else {
                String::new()
            }
        })
    }

    #[cfg(test)]
    pub fn duration_is_last(&self) -> bool {
        let imp = self.imp();
        imp.bar
            .last_child()
            .is_some_and(|last| last == imp.duration)
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        *imp.base_url.borrow_mut() = None;
        *imp.request_url.borrow_mut() = None;
        *imp.cache.borrow_mut() = None;
        imp.cover.set_texture(None);
        imp.title.set_label("");
        imp.bar.set_visible(false);
        self.set_badge(None);
    }
}

impl Default for DynVideoBlock {
    fn default() -> Self {
        Self::new()
    }
}
