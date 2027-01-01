//! Picture grid of a dynamics-feed card (PiliPlus rules, see
//! [`feed_grid_geometry`]). Cells come from a pool that only grows, so a
//! recycled card swaps pictures without rebuilding widgets; cells past the
//! current count are hidden with `set_child_visible(false)`.
//!
//! Textures are requested from `size_allocate`, at each cell's device-pixel
//! size, only when that size (hence the URL) changes; the URL is stored on
//! the cell and a late result is dropped unless it still matches. The grid
//! clips its outer corners (radius 10) in `snapshot`; inner cells are
//! square-cornered. A click on a cell emits `pic-activated(index)` and
//! claims the press so the grid item does not activate too.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::DynPic;
use gtk4::gdk;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{graphene, gsk};

use crate::cover_cache::CoverCache;
use crate::feed_model::{GridGeometry, feed_grid_geometry};
use crate::gif_decode::DecodedImage;
use crate::widgets::gif_player::GifPlayer;
use crate::widgets::image_fade::ImageFade;

/// Outer corner radius of the grid.
const RADIUS: f32 = 10.0;
const CELL_RADIUS: f32 = 4.0;
/// 「长图」badge inset from the cell's bottom-right corner.
const BADGE_INSET: i32 = 8;
/// Placeholder background of a cell without a texture (see `theme.rs`).
pub const PIC_CLASS: &str = "bilinux-dyn-pic";

/// Request URL for one cell of `count` pictures, `cell_w` × `cell_h`
/// logical px at `scale`. `.gif` pictures always request the bare original
/// image so animation frames are preserved. A static single picture keeps its
/// aspect ratio (`@{w}w`, supersampled into warm buckets and falling back to
/// the bare original when already small enough to avoid Q72 re-encoding);
/// static grid cells use warm square CDN crops.
fn cell_url(pic: &DynPic, count: usize, cell_w: i32, scale: f64) -> String {
    if bili_api::is_gif_url(&pic.url) {
        return bili_api::image_url_width(&pic.url, 0);
    }
    let px = (f64::from(cell_w.max(1)) * scale.max(1.0)).ceil() as u32;
    if count == 1 {
        let target = (px * 3).div_ceil(2);
        let w = if target <= 720 {
            720
        } else if target <= 960 {
            960
        } else if target <= 1280 {
            1280
        } else {
            1440
        };
        if pic.width > 0 && w >= pic.width {
            bili_api::image_url_width(&pic.url, 0)
        } else {
            bili_api::image_url_width(&pic.url, w)
        }
    } else {
        let side = crate::widgets::dyn_pics::grid_request_px(px);
        bili_api::cover_url(&pic.url, side, side)
    }
}

mod cell_imp {
    use super::*;

    pub struct PicCell {
        pub(super) fade: ImageFade,
        pub(super) texture: RefCell<Option<gdk::Texture>>,
        pub(super) player: GifPlayer,
        /// URL requested for the current picture; guards late results.
        pub(super) url: RefCell<Option<String>>,
        /// Long image: crop from the top instead of the center.
        pub(super) top_align: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PicCell {
        type ParentType = gtk4::Widget;
        type Type = super::PicCell;
        const NAME: &'static str = "BilinuxDynFeedPicCell";

        fn new() -> Self {
            Self {
                fade: ImageFade::default(),
                texture: RefCell::new(None),
                player: GifPlayer::new(true),
                url: RefCell::new(None),
                top_align: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for PicCell {
        fn dispose(&self) {
            self.player.dispose();
        }
    }

    impl WidgetImpl for PicCell {
        fn map(&self) {
            self.parent_map();
            self.player.on_map(&*self.obj());
        }

        fn unmap(&self) {
            self.player.on_unmap();
            self.parent_unmap();
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            self.player.on_allocated(&*self.obj());
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let texture = self
                .player
                .current_frame()
                .or_else(|| self.texture.borrow().clone());
            let Some(texture) = texture else {
                return; // the CSS placeholder background shows
            };
            let w = self.obj().width() as f32;
            let h = self.obj().height() as f32;
            let (tw, th) = (texture.width() as f32, texture.height() as f32);
            if w <= 0.0 || h <= 0.0 || tw <= 0.0 || th <= 0.0 {
                return;
            }
            // Cover-fit; long images keep their top edge.
            let scale = (w / tw).max(h / th);
            let dw = tw * scale;
            let dh = th * scale;
            let y = if self.top_align.get() {
                0.0
            } else {
                (h - dh) / 2.0
            };
            snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(
                graphene::Rect::new(0.0, 0.0, w, h),
                CELL_RADIUS,
            ));
            self.fade.append_texture(
                self.obj().upcast_ref(),
                snapshot,
                &texture,
                &graphene::Rect::new((w - dw) / 2.0, y, dw, dh),
            );
            snapshot.pop();
        }
    }
}

glib::wrapper! {
    /// One picture cell (positioned by the parent grid).
    pub struct PicCell(ObjectSubclass<cell_imp::PicCell>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl PicCell {
    fn new() -> Self {
        let cell: Self = glib::Object::new();
        cell.add_css_class(PIC_CLASS);
        cell.set_cursor_from_name(Some("pointer"));
        cell
    }

    fn set_texture(&self, texture: Option<&gdk::Texture>) {
        let had_anim = self.imp().player.current_frame().is_some();
        self.imp().player.clear();
        if !had_anim && self.imp().texture.borrow().as_ref() == texture {
            return;
        }
        *self.imp().texture.borrow_mut() = texture.cloned();
        self.queue_draw();
    }

    fn set_decoded(&self, image: DecodedImage) {
        match image {
            DecodedImage::Static(texture) => self.set_texture(Some(&texture)),
            DecodedImage::Animated(anim) => {
                *self.imp().texture.borrow_mut() = None;
                self.imp().player.set_animation(self, Some(anim));
                self.queue_draw();
            }
        }
    }

    fn stop_animation(&self) {
        self.imp().player.stop();
    }

    fn reset(&self) {
        *self.imp().url.borrow_mut() = None;
        self.imp().fade.reset();
        self.set_texture(None);
    }
}

mod imp {
    use super::*;

    pub struct DynFeedPics {
        pub(super) cells: RefCell<Vec<super::PicCell>>,
        pub(super) badge: gtk4::Label,
        pub(super) pics: RefCell<Vec<DynPic>>,
        pub(super) cache: RefCell<Option<Rc<CoverCache>>>,
        /// Geometry of the last allocation (snapshot clip, badge).
        pub(super) geometry: RefCell<GridGeometry>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DynFeedPics {
        type ParentType = gtk4::Widget;
        type Type = super::DynFeedPics;
        const NAME: &'static str = "BilinuxDynFeedPics";

        fn new() -> Self {
            Self {
                cells: RefCell::new(Vec::new()),
                // Over-media pill shared with the cover duration badge.
                badge: gtk4::Label::builder()
                    .label("长图")
                    .css_classes(["bilinux-duration", "caption"])
                    .can_target(false)
                    .build(),
                pics: RefCell::new(Vec::new()),
                cache: RefCell::new(None),
                geometry: RefCell::new(GridGeometry::default()),
            }
        }
    }

    impl ObjectImpl for DynFeedPics {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("pic-activated")
                        .param_types([u32::static_type()])
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            self.badge.set_parent(&*self.obj());
            self.badge.set_child_visible(false);
        }

        fn dispose(&self) {
            for cell in self.cells.borrow_mut().drain(..) {
                cell.unparent();
            }
            self.badge.unparent();
        }
    }

    impl WidgetImpl for DynFeedPics {
        fn request_mode(&self) -> gtk4::SizeRequestMode {
            gtk4::SizeRequestMode::HeightForWidth
        }

        // Width comes from the card; the height follows the geometry at
        // the offered width.
        fn measure(&self, orientation: gtk4::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk4::Orientation::Horizontal {
                return (0, 0, -1, -1);
            }
            let width = if for_size > 0 {
                for_size
            } else {
                crate::feed_model::FEED_PICS_FALLBACK_WIDTH
            };
            let h = self.geometry_at(width).height;
            (h, h, -1, -1)
        }

        fn size_allocate(&self, width: i32, _height: i32, _baseline: i32) {
            let geometry = self.geometry_at(width);
            let scale = crate::cover_cache::widget_scale(&*self.obj());
            let cells = self.cells.borrow().clone();
            let pics = self.pics.borrow().clone();
            for (index, cell) in cells.iter().enumerate() {
                let Some(rect) = geometry.cells.get(index) else {
                    if cell.is_child_visible() {
                        cell.stop_animation();
                        cell.set_child_visible(false);
                    }
                    continue;
                };
                if !cell.is_child_visible() {
                    cell.set_child_visible(true);
                }
                cell.size_allocate(&gtk4::Allocation::new(rect.x, rect.y, rect.w, rect.h), -1);
                if let Some(pic) = pics.get(index) {
                    self.request(cell, &cell_url(pic, pics.len(), rect.w, scale));
                }
            }
            let badge_visible = geometry.long_image;
            if self.badge.is_child_visible() != badge_visible {
                self.badge.set_child_visible(badge_visible);
            }
            if badge_visible && let Some(first) = geometry.cells.first() {
                let (_, bw, _, _) = self.badge.measure(gtk4::Orientation::Horizontal, -1);
                let (_, bh, _, _) = self.badge.measure(gtk4::Orientation::Vertical, bw);
                let x = (first.x + first.w - BADGE_INSET - bw).max(first.x);
                let y = (first.y + first.h - BADGE_INSET - bh).max(first.y);
                self.badge
                    .size_allocate(&gtk4::Allocation::new(x, y, bw, bh), -1);
            }
            *self.geometry.borrow_mut() = geometry;
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let (gw, gh) = {
                let g = self.geometry.borrow();
                (g.width as f32, g.height as f32)
            };
            if gw <= 0.0 || gh <= 0.0 {
                return;
            }
            let bounds = graphene::Rect::new(0.0, 0.0, gw, gh);
            snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(bounds, RADIUS));
            for cell in self.cells.borrow().iter() {
                obj.snapshot_child(cell, snapshot);
            }
            snapshot.pop();
            obj.snapshot_child(&self.badge, snapshot);
        }
    }

    impl DynFeedPics {
        pub(super) fn geometry_at(&self, width: i32) -> GridGeometry {
            let pics = self.pics.borrow();
            let first = pics.first().map_or((0, 0), |p| (p.width, p.height));
            feed_grid_geometry(pics.len(), first, width)
        }

        /// Fetch `url` into `cell` unless this cell already asked for it.
        fn request(&self, cell: &super::PicCell, url: &str) {
            if cell.imp().url.borrow().as_deref() == Some(url) {
                return;
            }
            let Some(cache) = self.cache.borrow().clone() else {
                return;
            };
            *cell.imp().url.borrow_mut() = Some(url.to_owned());
            let alive_weak = cell.downgrade();
            let alive_guard = url.to_owned();
            let is_alive = move || {
                alive_weak.upgrade().is_some_and(|cell| {
                    cell.imp().url.borrow().as_deref() == Some(alive_guard.as_str())
                })
            };
            let weak = cell.downgrade();
            let guard = url.to_owned();
            if bili_api::is_gif_url(url) {
                tracing::debug!(suffix = "gif", "dyn feed pic fetch");
                cache.request_animated_while(url, is_alive, move |image| {
                    if let Some(cell) = weak.upgrade()
                        && cell.imp().url.borrow().as_deref() == Some(guard.as_str())
                        && let Some(image) = image
                    {
                        cell.set_decoded(image);
                    }
                });
                return;
            }
            // Log the size suffix only, never the URL.
            if tracing::enabled!(tracing::Level::DEBUG)
                && let Some((_, suffix)) = url.rsplit_once('@')
            {
                tracing::debug!(suffix, "dyn feed pic fetch");
            }
            cache.request_while(url, is_alive, move |texture| {
                if let Some(cell) = weak.upgrade()
                    && cell.imp().url.borrow().as_deref() == Some(guard.as_str())
                    && let Some(texture) = texture
                {
                    cell.set_texture(Some(texture));
                }
            });
        }
    }
}

glib::wrapper! {
    pub struct DynFeedPics(ObjectSubclass<imp::DynFeedPics>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl DynFeedPics {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Show `pics` (textures arrive after the next allocation). Grows the
    /// cell pool as needed; never shrinks it.
    pub fn set_pics(&self, pics: &[DynPic], cache: &Rc<CoverCache>) {
        let imp = self.imp();
        *imp.cache.borrow_mut() = Some(Rc::clone(cache));
        *imp.pics.borrow_mut() = pics.to_vec();
        // Same test as `feed_grid_geometry`'s `long_image`: only a known
        // over-tall single picture is cropped from the top; an unknown size
        // (square cell) keeps the centered crop.
        let long = matches!(pics, [p] if p.width > 0
            && f64::from(p.height) / f64::from(p.width) > crate::feed_model::FEED_PICS_LONG_RATIO);
        {
            let mut cells = imp.cells.borrow_mut();
            while cells.len() < pics.len() {
                let cell = PicCell::new();
                // Before the badge, so the badge draws and picks on top.
                cell.insert_before(self, Some(&imp.badge));
                cell.set_child_visible(false);
                self.hook_cell(&cell, cells.len() as u32);
                cells.push(cell);
            }
            for cell in cells.iter() {
                cell.reset();
                cell.imp().top_align.set(false);
            }
            if long && let Some(first) = cells.first() {
                first.imp().top_align.set(true);
            }
        }
        self.queue_resize();
    }

    /// Drop every picture, URL and texture (unbind).
    pub fn clear(&self) {
        let imp = self.imp();
        imp.pics.borrow_mut().clear();
        *imp.cache.borrow_mut() = None;
        for cell in imp.cells.borrow().iter() {
            cell.reset();
        }
        self.queue_resize();
    }

    /// `index` is the picture's position in the list given to `set_pics`.
    pub fn connect_pic_activated<F: Fn(&Self, u32) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("pic-activated", false, move |values| {
            let this = values[0].get::<DynFeedPics>().expect("self arg");
            let index = values[1].get::<u32>().expect("index arg");
            f(&this, index);
            None
        })
    }

    fn hook_cell(&self, cell: &PicCell, index: u32) {
        let click = gtk4::GestureClick::new();
        // Claim on press: the grid's own gesture must not also activate
        // the item for this click (same pattern as the FeedCard owner).
        click.connect_pressed(|gesture, _, _, _| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
        });
        let weak = self.downgrade();
        click.connect_released(move |_, _, _, _| {
            if let Some(this) = weak.upgrade()
                && (index as usize) < this.imp().pics.borrow().len()
            {
                this.emit_by_name::<()>("pic-activated", &[&index]);
            }
        });
        cell.add_controller(click);
    }

    #[cfg(test)]
    pub(crate) fn first_cell_gif_state(&self) -> (bool, u64) {
        let cells = self.imp().cells.borrow();
        let Some(cell) = cells.first() else {
            return (false, 0);
        };
        let p = &cell.imp().player;
        (p.is_playing(), p.frame_ticks())
    }
}

impl Default for DynFeedPics {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pic(width: u32) -> DynPic {
        DynPic {
            url: "a.jpg".to_owned(),
            width,
            height: 100,
        }
    }

    #[test]
    fn single_url_is_width_only_bucketed_and_preserves_small_original() {
        assert_eq!(cell_url(&pic(0), 1, 342, 1.0), "a.jpg@720w.jpg");
        assert_eq!(cell_url(&pic(0), 1, 342, 1.5), "a.jpg@960w.jpg");
        assert_eq!(cell_url(&pic(0), 1, 342, 2.0), "a.jpg@1280w.jpg");
        assert_eq!(
            cell_url(&pic(500), 1, 342, 2.0),
            "a.jpg",
            "small original skips lossy Q72 transcode"
        );
    }

    #[test]
    fn grid_url_is_square_crop_bucketed() {
        assert_eq!(cell_url(&pic(0), 9, 150, 1.5), "a.jpg@320w_320h_1c.jpg");
        assert_eq!(cell_url(&pic(0), 3, 171, 1.0), "a.jpg@320w_320h_1c.jpg");
        assert_eq!(cell_url(&pic(0), 9, 171, 1.5), "a.jpg@480w_480h_1c.jpg");
        assert_eq!(cell_url(&pic(0), 2, 260, 2.0), "a.jpg@720w_720h_1c.jpg");
    }

    #[test]
    fn gif_url_keeps_bare_original_for_single_and_grid() {
        let gif = DynPic {
            url: "https://i0.hdslb.com/bfs/new_dyn/anim.GIF@360w.jpg".to_owned(),
            width: 500,
            height: 500,
        };
        assert_eq!(
            cell_url(&gif, 1, 342, 2.0),
            "https://i0.hdslb.com/bfs/new_dyn/anim.GIF"
        );
        assert_eq!(
            cell_url(&gif, 4, 171, 1.5),
            "https://i0.hdslb.com/bfs/new_dyn/anim.GIF"
        );
    }
}
