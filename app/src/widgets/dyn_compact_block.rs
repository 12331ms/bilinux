//! Compact strip of a dynamics-feed card (courses, music, medialists,
//! common shares): a small fixed-size rounded cover on the left, title (two
//! lines), subtitle (one line) and an outlined badge on the right.
//!
//! The strip is tinted like the forward block (`.bilinux-dyn-compact`) and
//! drops the tint inside one. It does not zoom on hover and claims no
//! clicks (the grid item activates). The cover is requested once per bind
//! at its fixed device-pixel size (on bind when mapped, else on map),
//! deduplicated by URL; a late texture is dropped unless the URL still
//! matches.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::cover_cache::CoverCache;
use crate::widgets::cover_picture::CoverPicture;

/// Cover size (logical px, 16:10).
const COVER_W: i32 = 102;
const COVER_H: i32 = 64;
const COVER_RADIUS: f32 = 8.0;

/// Device-pixel request size bucket for the small 16:10 cover, keeping the
/// `width:height` ratio with even integer dimensions.
fn request_size(scale: f64, width: i32, height: i32) -> (u32, u32) {
    let px = (f64::from(width) * scale.max(1.0)).ceil() as u32;
    let min_w = match px {
        0..=119 => 160,
        120..=159 => 240,
        160..=239 => 320,
        _ => 480,
    };
    let ratio = f64::from(height.max(1)) / f64::from(width.max(1));
    let raw_h = (f64::from(min_w) * ratio).ceil().max(1.0) as u32;
    let h = raw_h + (raw_h % 2);
    (min_w, h)
}

mod imp {
    use super::*;

    pub struct DynCompactBlock {
        pub(super) cover: CoverPicture,
        pub(super) title: gtk4::Label,
        pub(super) subtitle: gtk4::Label,
        pub(super) badge: gtk4::Label,
        pub(super) meta_box: gtk4::Box,
        pub(super) narrow: Cell<bool>,
        /// Cover URL without a size suffix for the bound item.
        pub(super) base_url: RefCell<Option<String>>,
        /// Full URL requested for this bind cycle (late-result guard).
        pub(super) request_url: RefCell<Option<String>>,
        pub(super) cache: RefCell<Option<Rc<CoverCache>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DynCompactBlock {
        type ParentType = gtk4::Box;
        type Type = super::DynCompactBlock;
        const NAME: &'static str = "BilinuxDynCompactBlock";

        fn new() -> Self {
            Self {
                cover: CoverPicture::new(),
                title: gtk4::Label::builder()
                    .wrap(true)
                    .wrap_mode(gtk4::pango::WrapMode::WordChar)
                    .lines(2)
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .css_classes(["bilinux-feed-title"])
                    .build(),
                subtitle: gtk4::Label::builder()
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .css_classes(["bilinux-feed-caption", "dim-label"])
                    .build(),
                badge: gtk4::Label::builder()
                    .halign(gtk4::Align::Start)
                    .css_classes(["caption", "dim-label", crate::theme::DYN_TAG])
                    .build(),
                meta_box: gtk4::Box::new(gtk4::Orientation::Vertical, 4),
                narrow: Cell::new(false),
                base_url: RefCell::new(None),
                request_url: RefCell::new(None),
                cache: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for DynCompactBlock {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            self.cover.set_radius(COVER_RADIUS);
            self.cover.set_size_request(COVER_W, COVER_H);
            self.cover.set_halign(gtk4::Align::Start);
            self.cover.set_valign(gtk4::Align::Center);
            self.cover.add_css_class(crate::theme::DYN_COMPACT_COVER);

            let text_col = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .valign(gtk4::Align::Center)
                .hexpand(true)
                .build();
            text_col.append(&self.title);
            self.meta_box.append(&self.subtitle);
            self.meta_box.append(&self.badge);
            text_col.append(&self.meta_box);

            obj.set_orientation(gtk4::Orientation::Horizontal);
            obj.set_spacing(10);
            obj.add_css_class(crate::theme::DYN_COMPACT);
            obj.append(&self.cover);
            obj.append(&text_col);

            obj.connect_map(|block| block.imp().request_cover());
        }
    }

    impl WidgetImpl for DynCompactBlock {}
    impl BoxImpl for DynCompactBlock {}

    impl DynCompactBlock {
        pub(super) fn request_cover(&self) {
            let Some(base) = self.base_url.borrow().clone() else {
                return;
            };
            let Some(cache) = self.cache.borrow().clone() else {
                return;
            };
            let scale = crate::cover_cache::widget_scale(&*self.obj());
            let (w, h) = request_size(
                scale,
                if self.narrow.get() { 80 } else { COVER_W },
                if self.narrow.get() { 50 } else { COVER_H },
            );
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
    pub struct DynCompactBlock(ObjectSubclass<imp::DynCompactBlock>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl DynCompactBlock {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn bind(&self, compact: &bili_api::DynCompact, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        imp.title.set_label(&compact.title);
        imp.subtitle.set_label(&compact.subtitle);
        imp.subtitle.set_visible(!compact.subtitle.is_empty());
        imp.badge.set_label(&compact.badge);
        imp.badge.set_visible(!compact.badge.is_empty());
        imp.cover.set_texture(None);
        *imp.base_url.borrow_mut() = (!compact.cover.is_empty()).then(|| compact.cover.clone());
        *imp.request_url.borrow_mut() = None;
        *imp.cache.borrow_mut() = Some(Rc::clone(cache));
        if self.is_mapped() {
            imp.request_cover();
        }
    }

    pub fn set_narrow(&self, narrow: bool) {
        let imp = self.imp();
        if imp.narrow.replace(narrow) == narrow {
            return;
        }
        let (width, height) = if narrow { (80, 50) } else { (COVER_W, COVER_H) };
        imp.cover.set_size_request(width, height);
        imp.meta_box.set_orientation(if narrow {
            gtk4::Orientation::Horizontal
        } else {
            gtk4::Orientation::Vertical
        });
        imp.meta_box.set_spacing(if narrow { 6 } else { 4 });
        if narrow {
            imp.badge.set_halign(gtk4::Align::Start);
            imp.badge.set_valign(gtk4::Align::Center);
            imp.subtitle.set_valign(gtk4::Align::Center);
            imp.subtitle.set_single_line_mode(true);
            imp.subtitle.set_hexpand(true);
            imp.meta_box
                .reorder_child_after(&imp.subtitle, Some(&imp.badge));
        } else {
            imp.subtitle.set_hexpand(false);
            imp.meta_box
                .reorder_child_after(&imp.badge, Some(&imp.subtitle));
        }
        *imp.request_url.borrow_mut() = None;
        if self.is_mapped() {
            imp.request_cover();
        }
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        *imp.base_url.borrow_mut() = None;
        *imp.request_url.borrow_mut() = None;
        *imp.cache.borrow_mut() = None;
        imp.cover.set_texture(None);
        imp.title.set_label("");
        imp.subtitle.set_label("");
        imp.badge.set_label("");
    }

    #[cfg(test)]
    pub(crate) fn cover_size(&self) -> (i32, i32) {
        (
            self.imp().cover.width_request(),
            self.imp().cover.height_request(),
        )
    }

    #[cfg(test)]
    pub(crate) fn badge_before_subtitle(&self) -> bool {
        let imp = self.imp();
        imp.meta_box
            .first_child()
            .is_some_and(|first| first == imp.badge)
    }
}

impl Default for DynCompactBlock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_size_snaps_to_sharp_even_buckets() {
        assert_eq!(request_size(1.0, 102, 64), (160, 102));
        assert_eq!(request_size(1.25, 102, 64), (240, 152));
        assert_eq!(request_size(1.5, 102, 64), (240, 152));
        assert_eq!(request_size(2.0, 102, 64), (320, 202));
        assert_eq!(request_size(0.5, 102, 64), (160, 102), "never below 1×");
        assert_eq!(request_size(1.0, 80, 50), (160, 100));
    }
}
