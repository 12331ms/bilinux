//! Picture thumbnails of a dynamic (detail page). One picture keeps its
//! own aspect ratio (clamped); two or more form a 3-column grid of square
//! crops. Textures go through the shared [`CoverCache`] and are requested
//! on first map, sized from the content column's maximum width.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::DynPic;
use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{graphene, gsk};

use crate::cover_cache::CoverCache;
use crate::gif_decode::DecodedImage;
use crate::panels::on_first_map;
use crate::widgets::gif_player::GifPlayer;
use crate::widgets::image_fade::ImageFade;

/// Maximum logical width of the detail page's content column (its
/// `adw::Clamp`); thumbnails are requested for this width.
pub const COLUMN_MAX_WIDTH: i32 = 720;
const COLUMNS: i32 = 3;
const SPACING: i32 = 4;
/// Single-picture aspect ratio (w / h) bounds.
const RATIO_MIN: f64 = 0.4;
const RATIO_MAX: f64 = 2.5;
/// Matches libadwaita's `card` radius (the tile's placeholder background).
const RADIUS: f32 = 10.0;

/// Opens the viewer at a picture index.
pub type OpenFn = Rc<dyn Fn(usize)>;

/// Builds a tile's texture URL for a surface scale.
pub type UrlFn = Box<dyn Fn(f64) -> String>;

/// Build the thumbnail block for `pics` (empty → `None`). Texture results
/// are dropped when `generation` no longer equals its value at build time
/// (the page was torn down or reloaded).
pub fn build(
    pics: &[DynPic],
    cache: &Rc<CoverCache>,
    generation: &Rc<Cell<u32>>,
    on_open: OpenFn,
) -> Option<gtk4::Widget> {
    let built_gen = generation.get();
    let mut load = |tile: &PicTile, url_for_scale: UrlFn| {
        load_on_first_map(tile, cache, generation, built_gen, url_for_scale);
    };
    match pics {
        [] => None,
        [pic] => {
            let tile = PicTile::new(single_ratio(pic.width, pic.height));
            tile.set_radius(RADIUS);
            tile.add_css_class(crate::theme::DYN_PIC);
            tile.add_css_class(crate::theme::DYN_PIC_SINGLE);
            hook_click(&tile, 0, &on_open);
            let width = pic.width;
            let url = pic.url.clone();
            load(
                &tile,
                Box::new(move |scale| {
                    if bili_api::is_gif_url(&url) {
                        bili_api::image_url_width(&url, 0)
                    } else {
                        bili_api::image_url_width(&url, single_request_width(scale, width))
                    }
                }),
            );
            Some(tile.upcast())
        }
        _ => Some(grid(pics, &on_open, &mut load).upcast()),
    }
}

/// The 3-column grid of square crops for `pics`; `load` decides when each
/// tile's texture is requested (on first map for [`build`], by viewport
/// for the article body). `on_open` gets the index within `pics`.
pub fn grid(
    pics: &[DynPic],
    on_open: &OpenFn,
    load: &mut dyn FnMut(&PicTile, UrlFn),
) -> gtk4::Grid {
    grid_with_options(pics, COLUMNS, 4.0, on_open, load)
}

/// Square-crop grid for `pics` with configurable column count and tile corner
/// radius (used by the article reader's 2/3-column gallery rule).
pub fn grid_with_options(
    pics: &[DynPic],
    columns: i32,
    radius: f32,
    on_open: &OpenFn,
    load: &mut dyn FnMut(&PicTile, UrlFn),
) -> gtk4::Grid {
    let columns = columns.max(1);
    let grid = gtk4::Grid::builder()
        .column_spacing(SPACING)
        .row_spacing(SPACING)
        .column_homogeneous(true)
        .overflow(gtk4::Overflow::Hidden)
        .css_classes([crate::theme::DYN_PICS_GRID])
        .build();
    for (index, pic) in pics.iter().enumerate() {
        let tile = PicTile::new(1.0);
        tile.set_radius(radius);
        tile.add_css_class(crate::theme::DYN_PIC);
        tile.set_hexpand(true);
        hook_click(&tile, index, on_open);
        let url = pic.url.clone();
        load(
            &tile,
            Box::new(move |scale| {
                if bili_api::is_gif_url(&url) {
                    bili_api::image_url_width(&url, 0)
                } else {
                    let px = cell_request_px_for(scale, columns);
                    bili_api::cover_url(&url, px, px)
                }
            }),
        );
        let col = index as i32 % columns;
        let row = index as i32 / columns;
        grid.attach(&tile, col, row, 1, 1);
    }
    // Fewer pictures than `columns` still lay out as `columns` columns.
    for col in pics.len() as i32..columns {
        let filler = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        filler.set_hexpand(true);
        grid.attach(&filler, col, 0, 1, 1);
    }
    grid
}

/// Pointer cursor + click → `on_open(index)`.
pub fn hook_click(tile: &impl IsA<gtk4::Widget>, index: usize, on_open: &OpenFn) {
    tile.set_cursor_from_name(Some("pointer"));
    let click = gtk4::GestureClick::new();
    {
        let on_open = Rc::clone(on_open);
        click.connect_released(move |gesture, _, _, _| {
            gesture.set_state(gtk4::EventSequenceState::Claimed);
            on_open(index);
        });
    }
    tile.add_controller(click);
}

fn load_on_first_map(
    tile: &PicTile,
    cache: &Rc<CoverCache>,
    generation: &Rc<Cell<u32>>,
    built_gen: u32,
    url_for_scale: UrlFn,
) {
    let weak = tile.downgrade();
    let cache = Rc::downgrade(cache);
    let generation = Rc::downgrade(generation);
    on_first_map(tile, move || {
        let (Some(tile), Some(cache)) = (weak.upgrade(), cache.upgrade()) else {
            return;
        };
        let url = url_for_scale(surface_scale(&tile));
        request_texture(&tile, &cache, &generation, built_gen, &url);
    });
}

/// Surface scale of the window `widget` is in (falls back to any open window
/// surface before realization).
pub fn surface_scale(widget: &impl IsA<gtk4::Widget>) -> f64 {
    crate::cover_cache::widget_scale(widget)
}

/// Request `url` through the cache and show it on `tile`, unless
/// `generation` moved on from `built_gen` meanwhile.
pub fn request_texture(
    tile: &PicTile,
    cache: &Rc<CoverCache>,
    generation: &std::rc::Weak<Cell<u32>>,
    built_gen: u32,
    url: &str,
) {
    request_texture_then(tile, cache, generation, built_gen, url, || {});
}

/// Like [`request_texture`], and invokes `on_loaded` once a texture lands on
/// `tile` (used to hide a static placeholder icon).
pub fn request_texture_then(
    tile: &PicTile,
    cache: &Rc<CoverCache>,
    generation: &std::rc::Weak<Cell<u32>>,
    built_gen: u32,
    url: &str,
    on_loaded: impl FnOnce() + 'static,
) {
    let weak = tile.downgrade();
    let generation_cb = generation.clone();
    let on_loaded = RefCell::new(Some(on_loaded));
    if bili_api::is_gif_url(url) {
        let alive_tile = tile.downgrade();
        let alive_gen = generation.clone();
        let is_alive = move || {
            alive_tile.upgrade().is_some()
                && alive_gen.upgrade().map(|g| g.get()) == Some(built_gen)
        };
        cache.request_animated_while(url, is_alive, move |image| {
            let current = generation_cb.upgrade().map(|g| g.get());
            if current != Some(built_gen) {
                return;
            }
            if let (Some(tile), Some(image)) = (weak.upgrade(), image) {
                tile.set_image(image);
                if let Some(cb) = on_loaded.borrow_mut().take() {
                    cb();
                }
            }
        });
        return;
    }
    cache.request_once(url, move |texture| {
        let current = generation_cb.upgrade().map(|g| g.get());
        if current != Some(built_gen) {
            return;
        }
        if let (Some(tile), Some(texture)) = (weak.upgrade(), texture) {
            tile.set_texture(texture);
            if let Some(cb) = on_loaded.borrow_mut().take() {
                cb();
            }
        }
    });
}

fn single_ratio(w: u32, h: u32) -> f64 {
    if w == 0 || h == 0 {
        return 1.0;
    }
    (f64::from(w) / f64::from(h)).clamp(RATIO_MIN, RATIO_MAX)
}

/// Device-pixel width bucket for a single picture. Returns `0` (original)
/// when the original image is already at or below the target bucket so hdslb
/// skips lossy Q72 re-encoding.
pub fn single_request_width(scale: f64, original_w: u32) -> u32 {
    let px = (f64::from(COLUMN_MAX_WIDTH) * scale.max(1.0)).ceil() as u32;
    let w = if px <= 720 {
        960
    } else if px <= 1080 {
        1440
    } else {
        1920
    };
    if original_w > 0 && w >= original_w {
        0
    } else {
        w
    }
}

/// Device-pixel side bucket of a square grid crop for `columns` columns.
fn cell_request_px_for(scale: f64, columns: i32) -> u32 {
    let columns = columns.max(1);
    let cell = f64::from(COLUMN_MAX_WIDTH - SPACING * (columns - 1)) / f64::from(columns);
    let px = (cell * scale.max(1.0)).ceil() as u32;
    grid_request_px(px)
}

pub(super) fn grid_request_px(px: u32) -> u32 {
    match px {
        0..=239 => 320,
        240..=359 => 480,
        360..=540 => 720,
        _ => 960,
    }
}

#[cfg(test)]
fn cell_request_px(scale: f64) -> u32 {
    cell_request_px_for(scale, COLUMNS)
}

mod imp {
    use super::*;

    pub struct PicTile {
        /// w / h of the box; 0 = take it from the texture (unknown size).
        pub(super) ratio: Cell<f64>,
        /// Natural logical width; 0 = no preference (fill).
        pub(super) natural_width: Cell<i32>,
        /// Height cap; 0 = none.
        pub(super) max_height: Cell<i32>,
        pub(super) radius: Cell<f32>,
        /// Contain-fit (letterbox) instead of cover-fit (crop).
        pub(super) contain: Cell<bool>,
        pub(super) fade: ImageFade,
        pub(super) texture: RefCell<Option<gdk::Texture>>,
        pub(super) player: GifPlayer,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PicTile {
        type ParentType = gtk4::Widget;
        type Type = super::PicTile;
        const NAME: &'static str = "BilinuxDynPicTile";

        fn new() -> Self {
            Self {
                ratio: Cell::new(1.0),
                natural_width: Cell::new(0),
                max_height: Cell::new(0),
                radius: Cell::new(RADIUS),
                contain: Cell::new(false),
                fade: ImageFade::default(),
                texture: RefCell::new(None),
                player: GifPlayer::new(true),
            }
        }
    }

    impl PicTile {
        fn effective_ratio(&self) -> Option<f64> {
            let ratio = self.ratio.get();
            if ratio > 0.0 {
                return Some(ratio);
            }
            if let Some((w, h)) = self.player.logical_size() {
                return (w > 0 && h > 0).then(|| f64::from(w) / f64::from(h));
            }
            let texture = self.texture.borrow();
            let texture = texture.as_ref()?;
            (texture.width() > 0 && texture.height() > 0)
                .then(|| f64::from(texture.width()) / f64::from(texture.height()))
        }

        fn cap(&self, h: i32) -> i32 {
            match self.max_height.get() {
                0 => h,
                max => h.min(max),
            }
        }
    }

    impl ObjectImpl for PicTile {
        fn dispose(&self) {
            self.player.dispose();
        }
    }

    impl WidgetImpl for PicTile {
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

        fn request_mode(&self) -> gtk4::SizeRequestMode {
            gtk4::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk4::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk4::Orientation::Vertical {
                let h = match self.effective_ratio() {
                    Some(ratio) if for_size > 0 => (f64::from(for_size) / ratio).ceil() as i32,
                    _ => 16,
                };
                let h = self.cap(h.max(1));
                (h, h, -1, -1)
            } else {
                (1, self.natural_width.get().max(16), -1, -1)
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let texture = self
                .player
                .current_frame()
                .or_else(|| self.texture.borrow().clone());
            let Some(texture) = texture else {
                return; // the CSS background is the placeholder
            };
            let w = self.obj().width() as f32;
            let h = self.obj().height() as f32;
            let (tw, th) = (texture.width() as f32, texture.height() as f32);
            if w <= 0.0 || h <= 0.0 || tw <= 0.0 || th <= 0.0 {
                return;
            }
            // Cover-fit fills the box and crops; contain-fit letterboxes.
            let scale = if self.contain.get() {
                (w / tw).min(h / th)
            } else {
                (w / tw).max(h / th)
            };
            let dw = tw * scale;
            let dh = th * scale;
            let bounds = graphene::Rect::new(0.0, 0.0, w, h);
            let radius = self.radius.get();
            let rounded = radius > 0.0 && w >= 2.0 * radius && h >= 2.0 * radius;
            if rounded {
                snapshot.push_rounded_clip(&gsk::RoundedRect::from_rect(bounds, radius));
            }
            self.fade.append_texture(
                self.obj().upcast_ref(),
                snapshot,
                &texture,
                &graphene::Rect::new((w - dw) / 2.0, (h - dh) / 2.0, dw, dh),
            );
            if rounded {
                snapshot.pop();
            }
        }
    }
}

glib::wrapper! {
    /// One thumbnail: fixed aspect box (height-for-width), cover-fit crop.
    pub struct PicTile(ObjectSubclass<imp::PicTile>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl PicTile {
    fn new(ratio: f64) -> Self {
        let tile: Self = glib::Object::new();
        tile.imp().ratio.set(ratio);
        tile.set_overflow(gtk4::Overflow::Hidden);
        tile
    }

    fn set_radius(&self, radius: f32) {
        self.imp().radius.set(radius);
    }

    /// A picture without the `card` frame (article body): `ratio` w / h
    /// (0 = from the texture), `natural_width` in logical px (0 = fill),
    /// `max_height` (0 = none), `radius` of the clip (0 = square),
    /// contain-fit. The caller adds the placeholder class.
    pub fn plain(ratio: f64, natural_width: i32, max_height: i32, radius: f32) -> Self {
        let tile: Self = glib::Object::new();
        let imp = tile.imp();
        imp.ratio.set(ratio.max(0.0));
        imp.natural_width.set(natural_width.max(0));
        imp.max_height.set(max_height.max(0));
        imp.radius.set(radius.max(0.0));
        imp.contain.set(true);
        tile.set_overflow(gtk4::Overflow::Hidden);
        tile
    }

    pub fn set_cover_fit(&self, cover: bool) {
        self.imp().contain.set(!cover);
    }

    pub fn set_texture(&self, texture: &gdk::Texture) {
        let unknown_ratio = self.imp().ratio.get() <= 0.0;
        self.imp().player.clear();
        *self.imp().texture.borrow_mut() = Some(texture.clone());
        if unknown_ratio {
            self.queue_resize();
        } else {
            self.queue_draw();
        }
    }

    pub fn set_image(&self, image: DecodedImage) {
        match image {
            DecodedImage::Static(texture) => self.set_texture(&texture),
            DecodedImage::Animated(anim) => {
                let unknown_ratio = self.imp().ratio.get() <= 0.0;
                *self.imp().texture.borrow_mut() = None;
                self.imp().player.set_animation(self, Some(anim));
                if unknown_ratio {
                    self.queue_resize();
                } else {
                    self.queue_draw();
                }
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn gif_state(&self) -> (bool, u64) {
        let p = &self.imp().player;
        (p.is_playing(), p.frame_ticks())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_ratio_clamps_and_defaults() {
        assert_eq!(single_ratio(0, 100), 1.0);
        assert_eq!(single_ratio(100, 0), 1.0);
        assert_eq!(single_ratio(1000, 100), RATIO_MAX);
        assert_eq!(single_ratio(100, 1000), RATIO_MIN);
        assert!((single_ratio(1600, 900) - 16.0 / 9.0).abs() < 1e-9);
    }

    #[test]
    fn single_width_buckets_and_preserves_small_original() {
        assert_eq!(single_request_width(1.0, 0), 960);
        assert_eq!(single_request_width(1.25, 0), 1440);
        assert_eq!(single_request_width(1.5, 0), 1440);
        assert_eq!(single_request_width(2.0, 0), 1920);
        assert_eq!(single_request_width(2.0, 1000), 0);
        assert_eq!(single_request_width(2.0, 2400), 1920);
        assert_eq!(
            single_request_width(0.5, 0),
            960,
            "scale below 1 is treated as 1"
        );
    }

    #[test]
    fn cell_px_buckets_by_scale_and_columns() {
        assert_eq!(cell_request_px(1.0), 320);
        assert_eq!(cell_request_px(1.5), 480);
        assert_eq!(cell_request_px(2.0), 720);
        assert_eq!(cell_request_px(3.0), 960);
        assert_eq!(cell_request_px_for(1.0, 2), 480);
        assert_eq!(cell_request_px_for(1.5, 2), 720);
        assert_eq!(cell_request_px_for(2.0, 2), 960);
        assert_eq!(cell_request_px_for(3.0, 2), 960);
    }
}
