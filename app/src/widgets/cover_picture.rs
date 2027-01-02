//! Rounded 16:9 cover image for feed cards.
//!
//! GtkPicture cannot clip its texture to a rounded rect in GTK 4.14 (no
//! rounded-corner API until 4.16), so this widget snapshots the texture
//! inside a `gsk::RoundedRect` clip itself. The 16:9 box is part of the
//! size request: height-for-width derives the height from the assigned
//! width, and the cover-fit crop in `snapshot` handles any other
//! allocation. The loading tint shares the texture clip during fade-in.
//!
//! Feed-card motion: [`CoverPicture::set_zoom`] scales the texture about the
//! centre inside the rounded clip. Only the texture fades on first draw.

use std::cell::{Cell, RefCell};

use super::image_fade::ImageFade;
use gtk4::gdk;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{graphene, gsk};

/// Cover aspect ratio (width / height) used by the height-for-width request.
const COVER_RATIO: f64 = 16.0 / 9.0;

/// Default cover corner radius in logical pixels (feed cards use 10, see
/// [`CoverPicture::set_radius`]).
const RADIUS: f32 = 8.0;

/// Texture scale gained at full zoom (`1 + ZOOM_GAIN · zoom`).
const ZOOM_GAIN: f64 = 0.03;

/// Width observer of a non-`FeedCard` owner.
type WidthCallback = Box<dyn Fn(i32)>;

mod imp {
    use super::*;

    pub struct CoverPicture {
        pub(super) fade: ImageFade,
        pub(super) texture: RefCell<Option<gdk::Texture>>,
        /// Card notified when the allocated width changes (see
        /// [`CoverPicture::set_requester`]).
        pub(super) requester:
            RefCell<Option<glib::SendWeakRef<crate::widgets::feed_card::FeedCard>>>,
        /// Width last reported to the requester; snapshot only calls
        /// back when the integer width changes.
        pub(super) reported_width: Cell<i32>,
        /// Generic width observer (see [`CoverPicture::set_width_callback`]).
        pub(super) on_width: RefCell<Option<WidthCallback>>,
        pub(super) radius: Cell<f32>,
        /// Hover zoom in `[0, 1]`; 0 draws the texture unscaled.
        pub(super) zoom: Cell<f64>,
        /// Fixed `(width, height)` (see [`CoverPicture::set_fixed_size`]);
        /// `None` keeps the 16:9 height-for-width request unless
        /// `fixed_height` is set.
        pub(super) fixed: Cell<Option<(i32, i32)>>,
        /// Fixed height with flexible width (space banner), mutually
        /// exclusive with `fixed`.
        pub(super) fixed_height: Cell<Option<i32>>,
        /// Width / height ratio when `fixed` and `fixed_height` are `None`
        /// (defaults to 16:9; PGC posters set 3:4).
        pub(super) aspect_ratio: Cell<f64>,
        pub(super) height_bounds: Cell<Option<(i32, i32)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CoverPicture {
        type ParentType = gtk4::Widget;
        type Type = super::CoverPicture;
        const NAME: &'static str = "BilinuxCoverPicture";

        fn new() -> Self {
            Self {
                fade: ImageFade::default(),
                texture: RefCell::new(None),
                requester: RefCell::new(None),
                reported_width: Cell::new(0),
                on_width: RefCell::new(None),
                radius: Cell::new(RADIUS),
                zoom: Cell::new(0.0),
                fixed: Cell::new(None),
                fixed_height: Cell::new(None),
                aspect_ratio: Cell::new(COVER_RATIO),
                height_bounds: Cell::new(None),
            }
        }
    }

    impl ObjectImpl for CoverPicture {}

    impl WidgetImpl for CoverPicture {
        // Must be declared, or height-for-width never engages: with the
        // default ConstantSize mode parents query heights with for_size=-1.
        fn request_mode(&self) -> gtk4::SizeRequestMode {
            if self.fixed.get().is_some() || self.fixed_height.get().is_some() {
                gtk4::SizeRequestMode::ConstantSize
            } else {
                gtk4::SizeRequestMode::HeightForWidth
            }
        }

        // Width comes from the parent. Height-for-width derives the 16:9
        // height from the queried width; an unconstrained query gets a
        // minimal height fallback.
        fn measure(&self, orientation: gtk4::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            if let Some((w, h)) = self.fixed.get() {
                let n = if orientation == gtk4::Orientation::Vertical {
                    h
                } else {
                    w
                };
                return (n, n, -1, -1);
            }
            if let Some(h) = self.fixed_height.get() {
                return if orientation == gtk4::Orientation::Vertical {
                    (h, h, -1, -1)
                } else {
                    (1, 16, -1, -1)
                };
            }
            if orientation == gtk4::Orientation::Vertical {
                if let Some((min, max)) = self.height_bounds.get() {
                    let nat = if for_size > 0 {
                        ((for_size as f64 / self.aspect_ratio.get()).ceil() as i32).clamp(min, max)
                    } else {
                        max
                    };
                    (min, nat, -1, -1)
                } else if for_size > 0 {
                    let h = (for_size as f64 / self.aspect_ratio.get()).ceil() as i32;
                    (h, h, -1, -1)
                } else {
                    (16, 16, -1, -1)
                }
            } else {
                (1, 16, -1, -1)
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            // Report the allocated width to the owning card before the
            // no-texture early return: on first layout there is no
            // texture yet, and this is the only place the real width is
            // observable (see set_requester).
            let w = self.obj().width();
            if w > 0 && w != self.reported_width.get() {
                self.reported_width.set(w);
                if let Some(card) = self
                    .requester
                    .borrow()
                    .as_ref()
                    .and_then(|weak| weak.upgrade())
                {
                    card.imp().request_cover_at(w);
                }
                if let Some(cb) = self.on_width.borrow().as_ref() {
                    cb(w);
                }
            }
            let w = self.obj().width() as f32;
            let h = self.obj().height() as f32;
            if w <= 0.0 || h <= 0.0 {
                return;
            }
            let bounds = graphene::Rect::new(0.0, 0.0, w, h);
            snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(bounds, self.radius.get()));
            let texture = self.texture.borrow().clone();
            if (texture.is_none() || !self.fade.is_opaque())
                && self.obj().has_css_class("bilinux-cover")
            {
                let tint = self.obj().color();
                snapshot.append_color(&tint, &bounds);
            }
            let Some(texture) = texture else {
                snapshot.pop();
                return;
            };
            let (tw, th) = (texture.width() as f32, texture.height() as f32);
            if tw <= 0.0 || th <= 0.0 {
                snapshot.pop();
                return;
            }
            // Cover-fit: fill the box, center, crop the overflow.
            let scale = (w / tw).max(h / th);
            let dw = tw * scale;
            let dh = th * scale;
            let x = (w - dw) / 2.0;
            let y = (h - dh) / 2.0;
            let zoom = (1.0 + ZOOM_GAIN * self.zoom.get()) as f32;
            let zoomed = zoom != 1.0;
            if zoomed {
                snapshot.save();
                snapshot.translate(&graphene::Point::new(w / 2.0, h / 2.0));
                snapshot.scale(zoom, zoom);
                snapshot.translate(&graphene::Point::new(-w / 2.0, -h / 2.0));
            }
            // Keep the source texture until the renderer applies the surface
            // scale. A TextureScaleNode can resample at logical size first,
            // even with Linear, losing detail on fractional-scale displays.
            self.fade.append_texture(
                self.obj().upcast_ref(),
                snapshot,
                &texture,
                &graphene::Rect::new(x, y, dw, dh),
            );
            if zoomed {
                snapshot.restore();
            }
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct CoverPicture(ObjectSubclass<imp::CoverPicture>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl CoverPicture {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Have this cover report its allocated width to `card` from
    /// `snapshot`, so the card can request the cover image at the real
    /// size. Snapshot is the only reliable witness of that size:
    /// GtkWidget has no "width" property to notify on, the subclass
    /// `size_allocate` vfunc never dispatches, and bind/map on the card
    /// often run before its first allocation.
    pub(super) fn set_requester(&self, card: &super::feed_card::FeedCard) {
        let weak = glib::WeakRef::new();
        weak.set(Some(card));
        *self.imp().requester.borrow_mut() = Some(weak.into());
    }

    /// Same width report as [`Self::set_requester`] for any owner: `f`
    /// runs from `snapshot` whenever the drawn integer width changes. `f`
    /// must hold only weak references to the owner.
    pub fn set_width_callback(&self, f: impl Fn(i32) + 'static) {
        *self.imp().on_width.borrow_mut() = Some(Box::new(f));
    }

    /// Make the next snapshot report its width again even if unchanged
    /// (an owner rebound while hidden may have missed the last report).
    pub fn forget_reported_width(&self) {
        self.imp().reported_width.set(0);
    }

    /// Request exactly `width` × `height` instead of 16:9 height-for-width
    /// (small square thumbnails). Without it a parent measuring height at a
    /// wide `for_size` gets a 16:9 height for that width, which can exceed
    /// the natural height and trips GTK's "natural size must be >= min
    /// size" warning in rows that hold the picture at a fixed size.
    pub fn set_fixed_size(&self, width: i32, height: i32) {
        let size = Some((width.max(1), height.max(1)));
        self.imp().height_bounds.set(None);
        self.imp().fixed_height.set(None);
        if self.imp().fixed.replace(size) != size {
            self.queue_resize();
        }
    }

    /// Fix only the height (expanding horizontally to fill the parent),
    /// for wide banners (`SpaceHeader`). Mutually exclusive with
    /// [`Self::set_fixed_size`].
    pub fn set_fixed_height(&self, height: i32) {
        let h = Some(height.max(1));
        self.imp().height_bounds.set(None);
        self.imp().fixed.set(None);
        if self.imp().fixed_height.replace(h) != h {
            self.queue_resize();
        }
    }

    /// Restore aspect-ratio height-for-width sizing (undoes
    /// [`Self::set_fixed_size`] and [`Self::set_fixed_height`]).
    pub fn clear_fixed_size(&self) {
        let changed = self.imp().height_bounds.replace(None).is_some()
            | self.imp().fixed.replace(None).is_some()
            | self.imp().fixed_height.replace(None).is_some();
        if changed {
            self.queue_resize();
        }
    }

    pub fn set_height_bounds(&self, min: i32, max: i32) {
        let min = min.max(1);
        let bounds = Some((min, max.max(min)));
        let changed = self.imp().fixed.replace(None).is_some()
            | self.imp().fixed_height.replace(None).is_some()
            | (self.imp().height_bounds.replace(bounds) != bounds);
        if changed {
            self.queue_resize();
        }
    }

    /// Aspect ratio (`width / height`) for height-for-width sizing (default 16:9).
    pub fn set_aspect_ratio(&self, ratio: f64) {
        if !ratio.is_finite() || ratio <= 0.0 {
            return;
        }
        if (self.imp().aspect_ratio.get() - ratio).abs() > f64::EPSILON {
            self.imp().aspect_ratio.set(ratio);
            self.queue_resize();
        }
    }

    /// Corner radius of the texture clip (logical pixels).
    pub fn set_radius(&self, radius: f32) {
        self.imp().radius.set(radius);
        self.queue_draw();
    }

    /// Hover zoom in `[0, 1]`: the texture is drawn at `1 + 0.03 · zoom`
    /// about the centre, inside the rounded clip. Redraw only.
    pub fn set_zoom(&self, zoom: f64) {
        if self.imp().zoom.replace(zoom) != zoom {
            self.queue_draw();
        }
    }

    pub fn zoom(&self) -> f64 {
        self.imp().zoom.get()
    }

    pub(crate) fn has_texture(&self) -> bool {
        self.imp().texture.borrow().is_some()
    }

    pub(crate) fn finish_fade(&self) {
        self.imp().fade.finish();
    }

    #[cfg(test)]
    pub(crate) fn test_opacity(&self) -> f64 {
        self.imp().fade.opacity()
    }

    pub fn reset_motion(&self) {
        if self.imp().texture.borrow().is_some() {
            self.imp().fade.finish();
        }
        self.set_zoom(0.0);
    }

    pub(crate) fn set_texture_immediate(&self, texture: &gdk::Texture) {
        self.imp().fade.finish();
        self.set_texture(Some(texture));
    }

    pub fn set_texture(&self, texture: Option<&gdk::Texture>) {
        if self.imp().texture.borrow().as_ref() == texture {
            return;
        }
        if texture.is_none() {
            self.imp().fade.reset();
        }
        *self.imp().texture.borrow_mut() = texture.cloned();
        self.queue_draw();
    }
}

impl Default for CoverPicture {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libadwaita as adw;

    #[test]
    #[ignore = "requires a display under Xvfb"]
    fn first_draw_fades_once_and_settles() {
        use std::time::{Duration, Instant};

        fn pump(ms: u64) {
            let ctx = glib::MainContext::default();
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(4));
            }
        }

        adw::init().expect("display");
        crate::theme::install();
        let settings = gtk4::Settings::default().unwrap();
        settings.set_gtk_enable_animations(true);
        let window = gtk4::Window::new();
        let cover = CoverPicture::new();
        cover.set_fixed_size(128, 72);
        window.set_child(Some(&cover));
        let texture = || {
            gdk::MemoryTexture::new(
                1,
                1,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_static(&[255; 4]),
                4,
            )
            .upcast()
        };
        // A cache hit before map must still be visible as a transition.
        cover.set_texture(Some(&texture()));
        window.present();
        let fade = &cover.imp().fade;
        let clock = window.frame_clock().unwrap();
        let mut saw_partial = false;
        for _ in 0..100 {
            pump(5);
            if fade.opacity() > 0.0 && fade.opacity() < 1.0 {
                saw_partial = true;
                break;
            }
        }
        assert!(saw_partial);
        pump(350);
        assert_eq!(fade.opacity(), 1.0);
        let frame = clock.frame_counter();
        pump(120);
        assert_eq!(frame, clock.frame_counter(), "idle cover kept painting");
        cover.set_texture(Some(&texture()));
        pump(70);
        assert_eq!(fade.opacity(), 1.0, "resolution upgrade");
        cover.set_texture(None);
        cover.set_texture(Some(&texture()));
        pump(80);
        assert!(fade.opacity() < 1.0, "recycled cover");
        cover.set_texture(None);
        assert_eq!(fade.opacity(), 1.0);
        cover.set_texture_immediate(&texture());
        pump(80);
        assert_eq!(fade.opacity(), 1.0, "OSD");
        settings.set_gtk_enable_animations(false);
        cover.set_texture(None);
        cover.set_texture(Some(&texture()));
        pump(80);
        assert_eq!(fade.opacity(), 1.0, "reduced motion");
        window.destroy();
    }

    #[test]
    #[ignore = "requires a GSK renderer under Xvfb"]
    fn fractional_scale_preserves_physical_detail() {
        adw::init().expect("display");
        let window = gtk4::Window::new();
        gtk4::prelude::WidgetExt::realize(&window);
        let renderer = window.renderer().expect("renderer");
        // One-pixel stripes at the physical size expose any intermediate
        // resampling into the smaller logical allocation.
        let mut pixels = Vec::new();
        for _ in 0..162 {
            for _ in 0..144 {
                pixels.extend_from_slice(&[0, 0, 0, 255, 255, 255, 255, 255]);
            }
        }
        let texture = gdk::MemoryTexture::new(
            288,
            162,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(pixels),
            288 * 4,
        )
        .upcast();
        let cover = CoverPicture::new();
        cover.set_fixed_size(192, 108);
        cover.allocate(192, 108, -1, None);
        cover.set_texture(Some(&texture));
        let snapshot = gtk4::Snapshot::new();
        snapshot.scale(1.5, 1.5);
        cover.imp().snapshot(&snapshot);
        let result = renderer.render_texture(snapshot.to_node().expect("cover"), None);
        assert_eq!((result.width(), result.height()), (288, 162));
        let mut out = vec![0; 288 * 162 * 4];
        result.download(&mut out, 288 * 4);
        for x in 16..272 {
            let value = out[(81 * 288 + x) * 4];
            assert!(
                if x % 2 == 0 { value < 16 } else { value > 239 },
                "stripe {x}: {value}"
            );
        }
        window.destroy();
    }
}
