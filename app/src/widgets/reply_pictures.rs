//! Thumbnail strip of the comment composer: one [`THUMB`] px square per
//! picked image, in order, each with a remove × in its top-right corner,
//! a spinner while it uploads and a retry button when the upload failed.
//! Display only: the composer owns the entries and the uploads; the strip
//! reports clicks by id. Hidden (no height) while empty. Static unless an
//! upload is running (only that cell's spinner spins).

use std::cell::RefCell;
use std::rc::Rc;

use gtk4::gdk;
use gtk4::prelude::*;

use crate::theme;

/// Thumbnail side, logical px.
pub const THUMB: i32 = 56;
/// Thumbnail texture side in device px (2× [`THUMB`]): decoded at most this.
pub const THUMB_PX: i32 = THUMB * 2;

/// What a cell shows over its thumbnail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellState {
    Uploading,
    Done,
    Failed,
}

struct PicCell {
    id: u64,
    root: gtk4::Overlay,
    veil: gtk4::Box,
    spinner: gtk4::Spinner,
    retry: gtk4::Button,
}

type IdFn = Rc<dyn Fn(u64)>;

pub struct ReplyPictures {
    widget: gtk4::ScrolledWindow,
    row: gtk4::Box,
    cells: RefCell<Vec<PicCell>>,
    on_remove: RefCell<Option<IdFn>>,
    on_retry: RefCell<Option<IdFn>>,
}

impl ReplyPictures {
    pub fn new() -> Rc<Self> {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let widget = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Automatic)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&row)
            .visible(false)
            .css_classes([theme::REPLY_PICS])
            .build();
        Rc::new(Self {
            widget,
            row,
            cells: RefCell::new(Vec::new()),
            on_remove: RefCell::new(None),
            on_retry: RefCell::new(None),
        })
    }

    pub fn widget(&self) -> &gtk4::ScrolledWindow {
        &self.widget
    }

    /// The × of cell `id` was clicked.
    pub fn set_on_remove(&self, f: impl Fn(u64) + 'static) {
        *self.on_remove.borrow_mut() = Some(Rc::new(f));
    }

    /// The retry button of failed cell `id` was clicked.
    pub fn set_on_retry(&self, f: impl Fn(u64) + 'static) {
        *self.on_retry.borrow_mut() = Some(Rc::new(f));
    }

    /// Append a cell for `id` showing `thumb` (square, [`THUMB_PX`] at
    /// most), uploading.
    pub fn add(self: &Rc<Self>, id: u64, thumb: &gdk::Texture) {
        let image = gtk4::Image::builder()
            .paintable(thumb)
            .pixel_size(THUMB)
            .build();
        image.set_size_request(THUMB, THUMB);
        let root = gtk4::Overlay::builder()
            .child(&image)
            .overflow(gtk4::Overflow::Hidden)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Start)
            .css_classes([theme::REPLY_PIC])
            .build();
        root.update_property(&[gtk4::accessible::Property::Label("图片")]);
        let veil = gtk4::Box::builder()
            .css_classes([theme::REPLY_PIC_VEIL])
            .can_target(false)
            .build();
        root.add_overlay(&veil);
        let spinner = gtk4::Spinner::builder()
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .can_target(false)
            .build();
        root.add_overlay(&spinner);
        let retry = gtk4::Button::builder()
            .icon_name(crate::icons::REFRESH)
            .tooltip_text("重新上传")
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .has_frame(false)
            .css_classes([theme::REPLY_PIC_BUTTON])
            .build();
        root.add_overlay(&retry);
        let remove = gtk4::Button::builder()
            .icon_name(crate::icons::CLOSE)
            .tooltip_text("删除图片")
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Start)
            .margin_top(2)
            .margin_end(2)
            .has_frame(false)
            .css_classes([theme::REPLY_PIC_BUTTON, theme::REPLY_PIC_REMOVE])
            .build();
        root.add_overlay(&remove);
        {
            let weak = Rc::downgrade(self);
            remove.connect_clicked(move |_| {
                let handler = weak.upgrade().and_then(|t| t.on_remove.borrow().clone());
                if let Some(f) = handler {
                    f(id);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            retry.connect_clicked(move |_| {
                let handler = weak.upgrade().and_then(|t| t.on_retry.borrow().clone());
                if let Some(f) = handler {
                    f(id);
                }
            });
        }
        self.row.append(&root);
        let cell = PicCell {
            id,
            root,
            veil,
            spinner,
            retry,
        };
        show_state(&cell, CellState::Uploading);
        self.cells.borrow_mut().push(cell);
        self.widget.set_visible(true);
    }

    pub fn set_state(&self, id: u64, state: CellState) {
        if let Some(cell) = self.cells.borrow().iter().find(|c| c.id == id) {
            show_state(cell, state);
        }
    }

    pub fn remove(&self, id: u64) {
        let mut cells = self.cells.borrow_mut();
        if let Some(pos) = cells.iter().position(|c| c.id == id) {
            let cell = cells.remove(pos);
            cell.spinner.set_spinning(false);
            self.row.remove(&cell.root);
        }
        self.widget.set_visible(!cells.is_empty());
    }

    pub fn clear(&self) {
        for cell in self.cells.borrow_mut().drain(..) {
            cell.spinner.set_spinning(false);
            self.row.remove(&cell.root);
        }
        self.widget.set_visible(false);
    }

    /// Ids in display order.
    #[cfg(test)]
    pub fn ids(&self) -> Vec<u64> {
        self.cells.borrow().iter().map(|c| c.id).collect()
    }

    /// Whether any spinner is spinning (tests).
    #[cfg(test)]
    pub fn spinning(&self) -> bool {
        self.cells.borrow().iter().any(|c| c.spinner.is_spinning())
    }
}

/// Spinner only while uploading (a stopped, hidden spinner draws nothing);
/// the veil under the spinner / retry button keeps them readable.
fn show_state(cell: &PicCell, state: CellState) {
    let uploading = state == CellState::Uploading;
    cell.spinner.set_spinning(uploading);
    cell.spinner.set_visible(uploading);
    cell.retry.set_visible(state == CellState::Failed);
    cell.veil.set_visible(state != CellState::Done);
}

/// At most this many images per comment (web / PiliPlus).
pub const MAX_PICTURES: usize = 9;
/// Largest accepted file (exclusive), as the web composer: 20 MiB.
pub const MAX_BYTES: usize = 20 * 1024 * 1024;
/// Smallest accepted width / height (inclusive).
pub const MIN_SIDE: i32 = 10;

/// Why an image was not added; [`Reject::text`] is the toast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// Not JPEG / PNG by its header (or undecodable).
    Format,
    TooLarge,
    TooSmall,
    /// The composer already holds [`MAX_PICTURES`].
    Full,
}

impl Reject {
    pub fn text(self) -> &'static str {
        match self {
            Self::Format => "只支持 JPG / PNG 图片",
            Self::TooLarge => "图片不能超过 20MB",
            Self::TooSmall => "图片太小",
            Self::Full => "最多 9 张图片",
        }
    }
}

/// `image/jpeg` / `image/png` by the file header; extensions are ignored.
pub fn sniff_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else {
        None
    }
}

/// Size the image is decoded at for its thumbnail: the shorter side
/// becomes [`THUMB_PX`] (never upscaled), the longer side at most 4× that.
pub fn decode_size(width: i32, height: i32) -> (i32, i32) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let cap = f64::from(THUMB_PX);
    let scale = (cap / w.min(h)).min(cap * 4.0 / w.max(h)).min(1.0);
    let side = |v: f64| ((v * scale).round() as i32).max(1);
    (side(w), side(h))
}

/// An image checked and thumbnailed off the main thread. The thumbnail is
/// a centre-cropped square, raw RGB(A) rows; the texture is built on the
/// main thread ([`Prepared::texture`]).
pub struct Prepared {
    pub mime: &'static str,
    /// Original size, px.
    pub width: i32,
    pub height: i32,
    thumb: Thumb,
}

/// Square thumbnail rows (Send: plain bytes, no GDK object).
struct Thumb {
    side: i32,
    stride: usize,
    alpha: bool,
    pixels: gtk4::glib::Bytes,
}

impl Prepared {
    pub fn texture(&self) -> gdk::Texture {
        let t = &self.thumb;
        let format = if t.alpha {
            gdk::MemoryFormat::R8g8b8a8
        } else {
            gdk::MemoryFormat::R8g8b8
        };
        gdk::MemoryTexture::new(t.side, t.side, format, &t.pixels, t.stride).upcast()
    }
}

/// Check `bytes` (header, [`MAX_BYTES`], [`MIN_SIDE`]) and decode a
/// thumbnail at [`decode_size`] (EXIF orientation applied). Blocking: run
/// it on the blocking pool.
pub fn prepare(bytes: &[u8]) -> Result<Prepared, Reject> {
    use gtk4::gdk_pixbuf::{self, prelude::*};
    let mime = sniff_mime(bytes).ok_or(Reject::Format)?;
    if bytes.len() >= MAX_BYTES {
        return Err(Reject::TooLarge);
    }
    let loader = gdk_pixbuf::PixbufLoader::with_mime_type(mime).map_err(|_| Reject::Format)?;
    let original = Rc::new(std::cell::Cell::new((0, 0)));
    {
        let original = Rc::clone(&original);
        loader.connect_size_prepared(move |loader, w, h| {
            original.set((w, h));
            let (dw, dh) = decode_size(w, h);
            loader.set_size(dw, dh);
        });
    }
    let written = loader.write(bytes).and_then(|()| loader.close());
    let (width, height) = original.get();
    if width > 0 && height > 0 && (width < MIN_SIDE || height < MIN_SIDE) {
        return Err(Reject::TooSmall);
    }
    let pixbuf = written
        .ok()
        .and_then(|()| loader.pixbuf())
        .ok_or(Reject::Format)?;
    let pixbuf = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);
    let side = pixbuf.width().min(pixbuf.height());
    let square = pixbuf
        .new_subpixbuf(
            (pixbuf.width() - side) / 2,
            (pixbuf.height() - side) / 2,
            side,
            side,
        )
        .copy()
        .ok_or(Reject::Format)?;
    let thumb = Thumb {
        side,
        stride: usize::try_from(square.rowstride()).unwrap_or(0),
        alpha: square.has_alpha(),
        pixels: square.read_pixel_bytes(),
    };
    Ok(Prepared {
        mime,
        width,
        height,
        thumb,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_jpeg_and_png_headers_only() {
        assert_eq!(sniff_mime(&[0xFF, 0xD8, 0xFF, 0xE0, 0]), Some("image/jpeg"));
        assert_eq!(sniff_mime(b"\x89PNG\r\n\x1a\n\0\0"), Some("image/png"));
        assert_eq!(sniff_mime(b"GIF89a"), None);
        assert_eq!(sniff_mime(b"RIFF\0\0\0\0WEBP"), None);
        assert_eq!(sniff_mime(b"\x89PNG"), None, "truncated");
        assert_eq!(sniff_mime(&[]), None);
    }

    #[test]
    fn decode_size_fills_the_square_without_upscaling() {
        assert_eq!(decode_size(1920, 1080), (199, 112));
        assert_eq!(decode_size(1080, 1920), (112, 199));
        assert_eq!(decode_size(50, 40), (50, 40), "never upscaled");
        // Very long: the long side is capped at 4×.
        assert_eq!(decode_size(100, 10_000), (4, 448));
        assert_eq!(decode_size(0, 0), (1, 1));
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        use gtk4::gdk_pixbuf::{Colorspace, Pixbuf};
        let pb = Pixbuf::new(Colorspace::Rgb, true, 8, width as i32, height as i32).expect("pb");
        pb.fill(0x3366_99ff);
        pb.save_to_bufferv("png", &[]).expect("png")
    }

    #[test]
    fn prepare_checks_and_thumbnails() {
        let ok = prepare(&png(300, 200)).expect("ok");
        assert_eq!((ok.mime, ok.width, ok.height), ("image/png", 300, 200));
        assert_eq!(ok.thumb.side, THUMB_PX);
        assert!(ok.thumb.alpha);
        assert_eq!(
            prepare(&png(9, 400)).err(),
            Some(Reject::TooSmall),
            "narrow"
        );
        assert_eq!(prepare(&png(10, 10)).map(|p| p.width).ok(), Some(10));
        assert_eq!(prepare(b"GIF89a....").err(), Some(Reject::Format));
        // A PNG header with garbage after it.
        assert_eq!(
            prepare(b"\x89PNG\r\n\x1a\nnot really").err(),
            Some(Reject::Format)
        );
        let mut big = png(20, 20);
        big.resize(MAX_BYTES, 0);
        assert_eq!(prepare(&big).err(), Some(Reject::TooLarge));
    }

    #[test]
    fn reject_texts_follow_the_prd() {
        assert_eq!(Reject::Format.text(), "只支持 JPG / PNG 图片");
        assert_eq!(Reject::TooLarge.text(), "图片不能超过 20MB");
        assert_eq!(Reject::TooSmall.text(), "图片太小");
        assert_eq!(Reject::Full.text(), "最多 9 张图片");
    }
}
