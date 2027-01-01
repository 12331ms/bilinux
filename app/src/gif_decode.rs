//! Streaming multi-frame GIF decoder with GIF89a disposal compositing,
//! memory-budget downsampling, and safe static fallback.
//!
//! Runs on the tokio blocking pool (`gdk::MemoryTexture` is immutable and
//! `Send + Sync`, matching the threading spec exception).

use std::io::Cursor;
use std::num::NonZeroU64;
use std::sync::Arc;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;

/// Per-image decoded RGBA budget for list/detail thumbnails (32 MiB).
pub const THUMB_GIF_MAX_BYTES: usize = 32 * 1024 * 1024;
/// Per-image decoded RGBA budget for animated emotes/stickers (8 MiB).
pub const EMOTE_ANIM_MAX_BYTES: usize = 8 * 1024 * 1024;
/// Per-image decoded RGBA budget for the full-page image viewer (64 MiB).
pub const VIEWER_GIF_MAX_BYTES: usize = 64 * 1024 * 1024;
/// Maximum number of frames decoded from a single GIF.
pub const MAX_GIF_FRAMES: usize = 300;
/// Maximum logical canvas dimension (width or height) accepted for animation.
pub const MAX_GIF_DIM: u32 = 4096;
/// Maximum raw compressed GIF payload size accepted for multi-frame decoding (24 MiB).
pub const MAX_GIF_INPUT_BYTES: usize = 24 * 1024 * 1024;
/// Maximum raw compressed static image payload size accepted (20 MiB).
const MAX_STATIC_INPUT_BYTES: usize = 20 * 1024 * 1024;
/// Maximum dimension accepted for static images (allows tall screenshots while
/// blocking absurd header bombs before GDK allocates).
const MAX_STATIC_DIM: u32 = 16_384;
/// Maximum decoded pixel count accepted for static images (64M px ≈ 256 MiB RGBA).
const MAX_STATIC_PIXELS: u64 = 64_000_000;

/// Browser-standard fallback for `delay <= 10 ms` (100 ms / 10 fps).
const DEFAULT_ZERO_DELAY_MS: u32 = 100;
const MIN_FRAME_DELAY_MS: u32 = 20;
const MAX_FRAME_DELAY_MS: u32 = 10_000;

/// One composited frame of an animated GIF.
#[derive(Clone)]
pub struct AnimatedFrame {
    pub texture: gdk::Texture,
    pub delay_ms: u32,
}

/// Immutable, shareable multi-frame animation produced by [`decode_gif_or_static`].
#[derive(Clone)]
pub struct AnimatedImage {
    frames: Arc<[AnimatedFrame]>,
    width: u32,
    height: u32,
    total_bytes: usize,
}

impl AnimatedImage {
    #[cfg(test)]
    pub(crate) fn from_frames(
        frames: Vec<AnimatedFrame>,
        width: u32,
        height: u32,
        total_bytes: usize,
    ) -> Self {
        Self {
            frames: Arc::from(frames),
            width,
            height,
            total_bytes,
        }
    }

    pub fn frame(&self, index: usize) -> &AnimatedFrame {
        &self.frames[index % self.frames.len()]
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn is_animated(&self) -> bool {
        self.frames.len() > 1
    }

    /// Logical GIF screen width (original aspect ratio even when downsampled).
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Logical GIF screen height (original aspect ratio even when downsampled).
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Total decoded RGBA bytes across all stored frames.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }
}

/// Decoded image result for a `.gif` URL: either a static texture (single-frame
/// GIF, non-GIF format, or degraded fallback) or a multi-frame animation.
#[derive(Clone)]
pub enum DecodedImage {
    Static(gdk::Texture),
    Animated(AnimatedImage),
}

impl DecodedImage {
    pub fn width(&self) -> u32 {
        match self {
            Self::Static(tex) => u32::try_from(tex.width()).unwrap_or(0),
            Self::Animated(anim) => anim.width(),
        }
    }

    pub fn height(&self) -> u32 {
        match self {
            Self::Static(tex) => u32::try_from(tex.height()).unwrap_or(0),
            Self::Animated(anim) => anim.height(),
        }
    }

    pub fn estimated_bytes(&self) -> usize {
        match self {
            Self::Static(tex) => {
                let w = usize::try_from(tex.width()).unwrap_or(0).max(1);
                let h = usize::try_from(tex.height()).unwrap_or(0).max(1);
                w.saturating_mul(h).saturating_mul(4)
            }
            Self::Animated(anim) => anim.total_bytes().max(1),
        }
    }

    pub fn frame_count(&self) -> usize {
        match self {
            Self::Static(_) => 1,
            Self::Animated(anim) => anim.frame_count(),
        }
    }

    #[cfg(test)]
    pub fn is_animated(&self) -> bool {
        matches!(self, Self::Animated(anim) if anim.is_animated())
    }
}

/// Normalize a raw frame duration in milliseconds.
///
/// Follows the browser convention: `<= 10 ms` maps to 100 ms so broken
/// zero-delay animations never spin the CPU; all other values clamp to
/// `[20 ms, 10_000 ms]`.
pub fn normalize_delay_ms_raw(raw_ms: u32) -> u32 {
    if raw_ms <= 10 {
        DEFAULT_ZERO_DELAY_MS
    } else {
        raw_ms.clamp(MIN_FRAME_DELAY_MS, MAX_FRAME_DELAY_MS)
    }
}

/// Normalize a GIF frame delay (in centiseconds, 1/100 s) to milliseconds.
pub fn normalize_delay_ms(delay_cs: u16) -> u32 {
    normalize_delay_ms_raw(u32::from(delay_cs).saturating_mul(10))
}

/// Decode `bytes` as a multi-frame GIF or animated WebP within `max_bytes`,
/// smoothly degrading to [`DecodedImage::Static`] for single-frame images,
/// other formats, or truncated streams. Oversized payloads and dimensions are
/// rejected outright instead of falling back to an unrestricted decoder.
pub fn decode_gif_or_static(bytes: Vec<u8>, max_bytes: usize) -> Result<DecodedImage, String> {
    if bytes.is_empty() {
        return Err("empty image body".to_owned());
    }
    let is_gif = bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a");
    let is_webp = bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP";
    if is_gif || is_webp {
        if bytes.len() > MAX_GIF_INPUT_BYTES {
            return Err("image payload exceeds size limit".to_owned());
        }
        if let Some((w, h)) = preflight_dimensions(&bytes)
            && (w == 0 || h == 0 || w > MAX_GIF_DIM || h > MAX_GIF_DIM)
        {
            return Err("image dimensions exceed limit".to_owned());
        }
        let decoded = if is_gif {
            try_decode_gif(&bytes, max_bytes)
        } else {
            try_decode_webp(&bytes, max_bytes)
        };
        return match decoded {
            Some(decoded) => Ok(decoded),
            None => Err("cannot decode GIF/WebP image within limits".to_owned()),
        };
    }
    decode_static(bytes, max_bytes)
}

/// Decode a storyboard, checking the actual header against the advertised grid
/// before allocation. The last sheet may contain fewer rows than the others.
pub(crate) fn decode_storyboard_texture(
    bytes: Vec<u8>,
    grid: (u32, u32),
    divisor: u32,
    max_bytes: usize,
) -> Option<gdk::Texture> {
    use gtk4::gdk_pixbuf::{self, prelude::*};
    if bytes.len() > MAX_STATIC_INPUT_BYTES {
        return None;
    }
    let (w, h) = preflight_dimensions(&bytes)?;
    if w == 0 || w != grid.0 || h == 0 || h > grid.1 || w > 8192 || h > 8192 {
        return None;
    }
    if divisor == 1 {
        return match decode_static(bytes, max_bytes).ok()? {
            DecodedImage::Static(texture) => Some(texture),
            DecodedImage::Animated(_) => None,
        };
    }
    // Request half resolution from the JPEG loader before decoding. A full
    // 4800x2700 RGBA texture would exceed both the per-sheet and LRU budgets.
    if divisor != 2
        || !bytes.starts_with(&[0xff, 0xd8])
        || !w.is_multiple_of(2)
        || !h.is_multiple_of(2)
    {
        return None;
    }
    let (dw, dh) = ((w / 2) as i32, (h / 2) as i32);
    if dw as usize * dh as usize * 4 > max_bytes {
        return None;
    }
    let loader = gdk_pixbuf::PixbufLoader::with_mime_type("image/jpeg").ok()?;
    loader.connect_size_prepared(move |loader, _, _| loader.set_size(dw, dh));
    let written = loader.write(&bytes);
    let closed = loader.close();
    written.ok()?;
    closed.ok()?;
    let pixels = loader.pixbuf()?;
    if (pixels.width(), pixels.height()) != (dw, dh) || pixels.n_channels() != 3 {
        return None;
    }
    Some(
        gdk::MemoryTexture::new(
            dw,
            dh,
            gdk::MemoryFormat::R8g8b8,
            &pixels.read_pixel_bytes(),
            pixels.rowstride() as usize,
        )
        .upcast(),
    )
}

fn decode_static(bytes: Vec<u8>, max_bytes: usize) -> Result<DecodedImage, String> {
    if bytes.len() > MAX_STATIC_INPUT_BYTES {
        return Err("image payload exceeds size limit".to_owned());
    }
    let (w, h) = preflight_dimensions(&bytes)
        .ok_or_else(|| "unsupported or unreadable image header".to_owned())?;
    let pixels = u64::from(w).saturating_mul(u64::from(h));
    if w == 0 || h == 0 || w > MAX_STATIC_DIM || h > MAX_STATIC_DIM || pixels > MAX_STATIC_PIXELS {
        return Err("image dimensions exceed limit".to_owned());
    }
    let cap = max_bytes.max(1);
    let est_bytes = pixels.saturating_mul(4);
    if est_bytes > u64::try_from(cap).unwrap_or(u64::MAX) && max_bytes > 0 {
        return Err("decoded image exceeds memory budget".to_owned());
    }
    gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes))
        .map(DecodedImage::Static)
        .map_err(|e| format!("decode: {e}"))
}

/// Pure-Rust dimension probe for PNG, JPEG, GIF, and WebP headers so
/// oversized image bombs are rejected before allocating decoder buffers.
fn preflight_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() >= 24 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" && &bytes[12..16] == b"IHDR" {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((w, h));
    }
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        return Some((w, h));
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        if let Ok(dec) = image_webp::WebPDecoder::new(Cursor::new(bytes)) {
            return Some(dec.dimensions());
        }
        return None;
    }
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        let mut i = 2usize;
        while i + 3 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            while i < bytes.len() && bytes[i] == 0xFF {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let marker = bytes[i];
            i += 1;
            if marker == 0xD9 || marker == 0xDA {
                break;
            }
            if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
                continue;
            }
            if i + 2 > bytes.len() {
                break;
            }
            let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
            if seg_len < 2 || i + seg_len > bytes.len() {
                break;
            }
            if matches!(
                marker,
                0xC0 | 0xC1
                    | 0xC2
                    | 0xC3
                    | 0xC5
                    | 0xC6
                    | 0xC7
                    | 0xC9
                    | 0xCA
                    | 0xCB
                    | 0xCD
                    | 0xCE
                    | 0xCF
            ) && seg_len >= 7
            {
                let h = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
                let w = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
                return Some((w, h));
            }
            i += seg_len;
        }
    }
    None
}

fn prescan_gif(bytes: &[u8]) -> Option<(u32, u32, usize)> {
    let mut opts = gif::DecodeOptions::new();
    opts.skip_frame_decoding(true);
    opts.allow_unknown_blocks(true);
    let mut decoder = opts.read_info(Cursor::new(bytes)).ok()?;
    let sw = u32::from(decoder.width());
    let sh = u32::from(decoder.height());
    if sw == 0 || sh == 0 || sw > MAX_GIF_DIM || sh > MAX_GIF_DIM {
        return None;
    }
    let mut count = 0usize;
    while count < MAX_GIF_FRAMES {
        match decoder.next_frame_info() {
            Ok(Some(_)) => count += 1,
            Ok(None) | Err(_) => break,
        }
    }
    Some((sw, sh, count))
}

/// Choose output `(out_w, out_h)` preserving aspect ratio such that
/// `out_w * out_h * 4 * frame_count <= max_bytes`. Returns `None` if even
/// `1×1` cannot fit `frame_count` frames within `max_bytes`.
fn target_dimensions(sw: u32, sh: u32, frame_count: usize, max_bytes: usize) -> Option<(u32, u32)> {
    let frame_count = frame_count.max(1);
    let full_bytes = (sw as usize)
        .checked_mul(sh as usize)
        .and_then(|p| p.checked_mul(4))
        .and_then(|b| b.checked_mul(frame_count));
    if full_bytes.is_some_and(|b| b <= max_bytes) {
        return Some((sw, sh));
    }

    let bytes_per_frame = max_bytes / frame_count;
    let max_pixels = bytes_per_frame / 4;
    if max_pixels == 0 {
        return None;
    }

    let scale = (max_pixels as f64 / (f64::from(sw) * f64::from(sh))).sqrt();
    let mut out_w = ((f64::from(sw) * scale).floor() as u32).clamp(1, sw);
    let mut out_h = ((f64::from(sh) * scale).floor() as u32).clamp(1, sh);

    while (out_w as usize)
        .saturating_mul(out_h as usize)
        .saturating_mul(4)
        .saturating_mul(frame_count)
        > max_bytes
    {
        if out_w >= out_h && out_w > 1 {
            out_w -= 1;
        } else if out_h > 1 {
            out_h -= 1;
        } else {
            return None;
        }
    }
    Some((out_w, out_h))
}

fn try_decode_gif(bytes: &[u8], max_bytes: usize) -> Option<DecodedImage> {
    let (sw, sh, prescan_count) = prescan_gif(bytes)?;
    if prescan_count == 0 {
        return None;
    }

    // Single-frame GIF: enforce `max_bytes` so static images stay within budget.
    let target_frames = prescan_count.min(MAX_GIF_FRAMES);
    let (decode_count, (out_w, out_h)) = if target_frames <= 1 {
        let dims = target_dimensions(sw, sh, 1, max_bytes.max(4))?;
        (1, dims)
    } else if let Some(dims) = target_dimensions(sw, sh, target_frames, max_bytes) {
        (target_frames, dims)
    } else {
        // Budget too small for multi-frame animation: degrade to static frame 0.
        let dims = target_dimensions(sw, sh, 1, max_bytes.max(4))?;
        (1, dims)
    };

    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    opts.allow_unknown_blocks(true);
    let single_frame_cap = u64::from(MAX_GIF_DIM) * u64::from(MAX_GIF_DIM) * 4;
    opts.set_memory_limit(gif::MemoryLimit::Bytes(
        NonZeroU64::new(single_frame_cap).expect("non-zero limit"),
    ));
    let mut decoder = opts.read_info(Cursor::new(bytes)).ok()?;

    let sw_u = sw as usize;
    let sh_u = sh as usize;
    let canvas_len = sw_u.checked_mul(sh_u)?.checked_mul(4)?;
    let mut canvas = vec![0u8; canvas_len];
    let mut prev_canvas = Vec::new();
    let mut frames = Vec::with_capacity(decode_count);
    let mut total_bytes = 0usize;

    for _ in 0..decode_count {
        let frame = match decoder.read_next_frame() {
            Ok(Some(f)) => f,
            Ok(None) | Err(_) => break,
        };

        let left = usize::from(frame.left);
        let top = usize::from(frame.top);
        let fw = usize::from(frame.width);
        let fh = usize::from(frame.height);
        let row_bytes = fw.saturating_mul(4);
        let avail_rows = frame.buffer.len().checked_div(row_bytes).unwrap_or(0);
        let copy_w = fw.min(sw_u.saturating_sub(left));
        let copy_h = fh.min(avail_rows).min(sh_u.saturating_sub(top));

        if frame.dispose == gif::DisposalMethod::Previous {
            prev_canvas.clear();
            prev_canvas.extend_from_slice(&canvas);
        }

        // Composite non-transparent pixels over the logical screen canvas.
        if copy_w > 0 && copy_h > 0 {
            for fy in 0..copy_h {
                let src_row = fy * row_bytes;
                let dst_row = (top + fy) * sw_u * 4 + left * 4;
                for fx in 0..copy_w {
                    let s = src_row + fx * 4;
                    if frame.buffer[s + 3] != 0 {
                        let d = dst_row + fx * 4;
                        canvas[d..d + 4].copy_from_slice(&frame.buffer[s..s + 4]);
                    }
                }
            }
        }

        let rgba = if out_w == sw && out_h == sh {
            canvas.clone()
        } else {
            downsample_rgba(&canvas, sw, sh, out_w, out_h)
        };
        total_bytes = total_bytes.saturating_add(rgba.len());
        let texture = rgba_to_texture(rgba, out_w, out_h);
        frames.push(AnimatedFrame {
            texture,
            delay_ms: normalize_delay_ms(frame.delay),
        });

        match frame.dispose {
            gif::DisposalMethod::Background => {
                if copy_w > 0 && copy_h > 0 {
                    for fy in 0..copy_h {
                        let dst_row = (top + fy) * sw_u * 4 + left * 4;
                        canvas[dst_row..dst_row + copy_w * 4].fill(0);
                    }
                }
            }
            gif::DisposalMethod::Previous => {
                canvas.copy_from_slice(&prev_canvas);
            }
            gif::DisposalMethod::Any | gif::DisposalMethod::Keep => {}
        }
    }

    match frames.len() {
        0 => None,
        1 => Some(DecodedImage::Static(frames.remove(0).texture)),
        _ => Some(DecodedImage::Animated(AnimatedImage {
            frames: Arc::from(frames),
            width: sw,
            height: sh,
            total_bytes,
        })),
    }
}

fn rgb_to_rgba(rgb: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((rgb.len() / 3) * 4);
    for px in rgb.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    rgba
}

fn try_decode_webp(bytes: &[u8], max_bytes: usize) -> Option<DecodedImage> {
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes)).ok()?;
    let (sw, sh) = decoder.dimensions();
    if sw == 0 || sh == 0 || sw > MAX_GIF_DIM || sh > MAX_GIF_DIM {
        return None;
    }
    let single_frame_cap = (MAX_GIF_DIM as usize) * (MAX_GIF_DIM as usize) * 4;
    decoder.set_memory_limit(single_frame_cap);
    let buf_len = decoder.output_buffer_size()?;
    if buf_len > single_frame_cap {
        return None;
    }
    let has_alpha = decoder.has_alpha();

    if !decoder.is_animated() || decoder.num_frames() <= 1 {
        let (out_w, out_h) = target_dimensions(sw, sh, 1, max_bytes.max(4))?;
        let mut buf = vec![0u8; buf_len];
        decoder.read_image(&mut buf).ok()?;
        let rgba = if has_alpha { buf } else { rgb_to_rgba(&buf) };
        let rgba = if out_w == sw && out_h == sh {
            rgba
        } else {
            downsample_rgba(&rgba, sw, sh, out_w, out_h)
        };
        let tex = rgba_to_texture(rgba, out_w, out_h);
        return Some(DecodedImage::Static(tex));
    }

    let target_frames = (decoder.num_frames() as usize).min(MAX_GIF_FRAMES);
    let (decode_count, (out_w, out_h)) =
        if let Some(dims) = target_dimensions(sw, sh, target_frames, max_bytes) {
            (target_frames, dims)
        } else {
            let dims = target_dimensions(sw, sh, 1, max_bytes.max(4))?;
            (1, dims)
        };

    // Always composite onto a transparent canvas (matching browser WebP rendering).
    let _ = decoder.set_background_color([0, 0, 0, 0]);

    let mut frame_buf = vec![0u8; buf_len];
    let mut frames = Vec::with_capacity(decode_count);
    let mut total_bytes = 0usize;

    for _ in 0..decode_count {
        let duration_ms = match decoder.read_frame(&mut frame_buf) {
            Ok(ms) => ms,
            Err(_) => break,
        };
        let rgba = if has_alpha {
            frame_buf.clone()
        } else {
            rgb_to_rgba(&frame_buf)
        };
        let rgba = if out_w == sw && out_h == sh {
            rgba
        } else {
            downsample_rgba(&rgba, sw, sh, out_w, out_h)
        };
        total_bytes = total_bytes.saturating_add(rgba.len());
        let texture = rgba_to_texture(rgba, out_w, out_h);
        frames.push(AnimatedFrame {
            texture,
            delay_ms: normalize_delay_ms_raw(duration_ms),
        });
    }

    match frames.len() {
        0 => None,
        1 => Some(DecodedImage::Static(frames.remove(0).texture)),
        _ => Some(DecodedImage::Animated(AnimatedImage {
            frames: Arc::from(frames),
            width: sw,
            height: sh,
            total_bytes,
        })),
    }
}

/// Premultiplied native-endian BGRA8888 (Cairo ARGB32 on little endian) single
/// frame used by video-overlay danmaku renderers (`dm-compose` and GTK fallback).
#[derive(Clone)]
pub struct DmEmoteImage {
    pub bgra: Arc<[u8]>,
    pub width: u32,
    pub height: u32,
}

impl DmEmoteImage {
    pub fn byte_len(&self) -> usize {
        self.bgra.len()
    }
}

/// Maximum raw payload accepted for a video-overlay danmaku emote (4 MiB).
const MAX_DM_EMOTE_INPUT_BYTES: usize = 4 * 1024 * 1024;

/// Decode frame 0 of a PNG, JPEG, GIF, or WebP emote into tightly packed
/// premultiplied BGRA8888 bytes capped at `max_side` on its longer edge.
pub fn decode_first_frame_bgra(bytes: Vec<u8>, max_side: u32) -> Result<DmEmoteImage, String> {
    if bytes.is_empty() || bytes.len() > MAX_DM_EMOTE_INPUT_BYTES {
        return Err("invalid emote payload size".to_owned());
    }
    let max_side = max_side.max(1);
    let is_gif = bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a");
    let is_webp = bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP";

    let rgba_opt = if is_webp {
        decode_webp_first_frame_rgba(&bytes, MAX_GIF_DIM, u64::from(MAX_GIF_DIM).pow(2))
    } else if is_gif {
        decode_gif_first_frame_rgba(&bytes)
    } else {
        None
    };

    if let Some((mut rgba, mut w, mut h)) = rgba_opt {
        if w > max_side || h > max_side {
            let (dw, dh) = fit_within_max_side(w, h, max_side);
            rgba = downsample_rgba(&rgba, w, h, dw, dh);
            w = dw;
            h = dh;
        }
        return Ok(DmEmoteImage {
            bgra: Arc::from(rgba_to_premul_bgra(&rgba)),
            width: w,
            height: h,
        });
    }

    // PNG / JPEG only: preflight dimensions before calling GDK (never fall back
    // to unrestricted decoding for rejected GIF / WebP inputs).
    if is_gif || is_webp {
        return Err("cannot decode GIF/WebP emote within limits".to_owned());
    }
    let Some((pw, ph)) = preflight_dimensions(&bytes) else {
        return Err("unsupported or unreadable emote header".to_owned());
    };
    if pw == 0 || ph == 0 || pw > MAX_GIF_DIM || ph > MAX_GIF_DIM {
        return Err("emote dimensions out of range".to_owned());
    }
    let tex = gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes))
        .map_err(|e| format!("decode emote: {e}"))?;
    let w = u32::try_from(tex.width()).map_err(|_| "invalid emote width")?;
    let h = u32::try_from(tex.height()).map_err(|_| "invalid emote height")?;
    if w == 0 || h == 0 || w > MAX_GIF_DIM || h > MAX_GIF_DIM {
        return Err("emote dimensions out of range".to_owned());
    }
    let stride = (w as usize) * 4;
    let mut bgra = vec![0u8; stride * (h as usize)];
    tex.download(&mut bgra, stride);
    let (out_bgra, out_w, out_h) = if w > max_side || h > max_side {
        let (dw, dh) = fit_within_max_side(w, h, max_side);
        (downsample_bgra_premul(&bgra, w, h, dw, dh), dw, dh)
    } else {
        (bgra, w, h)
    };
    Ok(DmEmoteImage {
        bgra: Arc::from(out_bgra),
        width: out_w,
        height: out_h,
    })
}

fn fit_within_max_side(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    let longer = w.max(h).max(1);
    if longer <= max_side {
        return (w.max(1), h.max(1));
    }
    let scale = f64::from(max_side) / f64::from(longer);
    let dw = (f64::from(w) * scale)
        .round()
        .clamp(1.0, f64::from(max_side)) as u32;
    let dh = (f64::from(h) * scale)
        .round()
        .clamp(1.0, f64::from(max_side)) as u32;
    (dw, dh)
}

/// Decode static thumbnails on the blocking pool. WebP support in GDK
/// depends on the system loaders. Use the same bounded first-frame decoder
/// as emotes so CDN thumbnails work without an external loader.
pub(crate) fn decode_static_texture(bytes: Vec<u8>) -> Result<gdk::Texture, String> {
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        // The viewer also uses this path for tall original images.
        let (rgba, width, height) =
            decode_webp_first_frame_rgba(&bytes, MAX_STATIC_DIM, MAX_STATIC_PIXELS)
                .ok_or_else(|| "cannot decode WebP thumbnail within limits".to_owned())?;
        return Ok(rgba_to_texture(rgba, width, height));
    }
    gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).map_err(|e| format!("decode: {e}"))
}

fn decode_webp_first_frame_rgba(
    bytes: &[u8],
    max_dim: u32,
    max_pixels: u64,
) -> Option<(Vec<u8>, u32, u32)> {
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes)).ok()?;
    let (sw, sh) = decoder.dimensions();
    if sw == 0
        || sh == 0
        || sw > max_dim
        || sh > max_dim
        || u64::from(sw) * u64::from(sh) > max_pixels
    {
        return None;
    }
    let single_frame_cap = usize::try_from(max_pixels.checked_mul(4)?).ok()?;
    decoder.set_memory_limit(single_frame_cap);
    let buf_len = decoder.output_buffer_size()?;
    if buf_len > single_frame_cap {
        return None;
    }
    let has_alpha = decoder.has_alpha();
    let mut buf = vec![0u8; buf_len];
    if decoder.is_animated() && decoder.num_frames() > 1 {
        let _ = decoder.set_background_color([0, 0, 0, 0]);
        decoder.read_frame(&mut buf).ok()?;
    } else {
        decoder.read_image(&mut buf).ok()?;
    }
    let rgba = if has_alpha { buf } else { rgb_to_rgba(&buf) };
    Some((rgba, sw, sh))
}

fn decode_gif_first_frame_rgba(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    opts.allow_unknown_blocks(true);
    let single_frame_cap = u64::from(MAX_GIF_DIM) * u64::from(MAX_GIF_DIM) * 4;
    opts.set_memory_limit(gif::MemoryLimit::Bytes(
        NonZeroU64::new(single_frame_cap).expect("non-zero limit"),
    ));
    let mut decoder = opts.read_info(Cursor::new(bytes)).ok()?;
    let sw = u32::from(decoder.width());
    let sh = u32::from(decoder.height());
    if sw == 0 || sh == 0 || sw > MAX_GIF_DIM || sh > MAX_GIF_DIM {
        return None;
    }
    let frame = decoder.read_next_frame().ok()??;
    let sw_u = sw as usize;
    let sh_u = sh as usize;
    let mut canvas = vec![0u8; sw_u.checked_mul(sh_u)?.checked_mul(4)?];
    let left = usize::from(frame.left);
    let top = usize::from(frame.top);
    let fw = usize::from(frame.width);
    let fh = usize::from(frame.height);
    let row_bytes = fw.saturating_mul(4);
    let avail_rows = frame.buffer.len().checked_div(row_bytes).unwrap_or(0);
    let copy_w = fw.min(sw_u.saturating_sub(left));
    let copy_h = fh.min(avail_rows).min(sh_u.saturating_sub(top));
    for fy in 0..copy_h {
        let src_row = fy * row_bytes;
        let dst_row = (top + fy) * sw_u * 4 + left * 4;
        for fx in 0..copy_w {
            let s = src_row + fx * 4;
            if frame.buffer[s + 3] != 0 {
                let d = dst_row + fx * 4;
                canvas[d..d + 4].copy_from_slice(&frame.buffer[s..s + 4]);
            }
        }
    }
    Some((canvas, sw, sh))
}

fn rgba_to_premul_bgra(rgba: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; rgba.len()];
    for (src, dst) in rgba
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = u16::from(src[3]);
        let r = ((u16::from(src[0]) * a + 127) / 255) as u8;
        let g = ((u16::from(src[1]) * a + 127) / 255) as u8;
        let b = ((u16::from(src[2]) * a + 127) / 255) as u8;
        dst[0] = b;
        dst[1] = g;
        dst[2] = r;
        dst[3] = src[3];
    }
    out
}

fn downsample_bgra_premul(src: &[u8], sw: u32, sh: u32, out_w: u32, out_h: u32) -> Vec<u8> {
    let sw_u = sw as usize;
    let sh_u = sh as usize;
    let ow_u = out_w as usize;
    let oh_u = out_h as usize;
    let mut dst = vec![0u8; ow_u * oh_u * 4];
    for dy in 0..oh_u {
        let y0 = (dy * sh_u) / oh_u;
        let y1 = (((dy + 1) * sh_u) / oh_u).max(y0 + 1).min(sh_u);
        for dx in 0..ow_u {
            let x0 = (dx * sw_u) / ow_u;
            let x1 = (((dx + 1) * sw_u) / ow_u).max(x0 + 1).min(sw_u);
            let mut acc = [0u64; 4];
            let mut count = 0u64;
            for sy in y0..y1 {
                let row_off = sy * sw_u * 4;
                for sx in x0..x1 {
                    let off = row_off + sx * 4;
                    for c in 0..4 {
                        acc[c] += u64::from(src[off + c]);
                    }
                    count += 1;
                }
            }
            let out_off = (dy * ow_u + dx) * 4;
            for c in 0..4 {
                dst[out_off + c] = ((acc[c] + count / 2) / count).min(255) as u8;
            }
        }
    }
    dst
}

fn rgba_to_texture(rgba: Vec<u8>, width: u32, height: u32) -> gdk::Texture {
    gdk::MemoryTexture::new(
        width as i32,
        height as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(rgba),
        (width as usize) * 4,
    )
    .upcast()
}

/// Area-averaging (box) downsampler with alpha weighting to avoid dark halos
/// around transparent edges.
fn downsample_rgba(src: &[u8], sw: u32, sh: u32, out_w: u32, out_h: u32) -> Vec<u8> {
    let sw_u = sw as usize;
    let sh_u = sh as usize;
    let ow_u = out_w as usize;
    let oh_u = out_h as usize;
    let mut dst = vec![0u8; ow_u * oh_u * 4];

    for dy in 0..oh_u {
        let y0 = (dy * sh_u) / oh_u;
        let y1 = (((dy + 1) * sh_u) / oh_u).max(y0 + 1).min(sh_u);
        for dx in 0..ow_u {
            let x0 = (dx * sw_u) / ow_u;
            let x1 = (((dx + 1) * sw_u) / ow_u).max(x0 + 1).min(sw_u);
            let mut r_acc = 0u64;
            let mut g_acc = 0u64;
            let mut b_acc = 0u64;
            let mut a_acc = 0u64;
            let mut count = 0u64;
            for sy in y0..y1 {
                let row_off = sy * sw_u * 4;
                for sx in x0..x1 {
                    let off = row_off + sx * 4;
                    let a = u64::from(src[off + 3]);
                    r_acc += u64::from(src[off]) * a;
                    g_acc += u64::from(src[off + 1]) * a;
                    b_acc += u64::from(src[off + 2]) * a;
                    a_acc += a;
                    count += 1;
                }
            }
            let out_off = (dy * ow_u + dx) * 4;
            let out_a = ((a_acc + count / 2) / count).min(255) as u8;
            if let Some(r) = (r_acc + a_acc / 2).checked_div(a_acc) {
                let g = (g_acc + a_acc / 2) / a_acc;
                let b = (b_acc + a_acc / 2) / a_acc;
                dst[out_off] = r.min(255) as u8;
                dst[out_off + 1] = g.min(255) as u8;
                dst[out_off + 2] = b.min(255) as u8;
            }
            dst[out_off + 3] = out_a;
        }
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;
    use gif::{DisposalMethod, Encoder, Frame, Repeat};

    /// Build a minimal valid GIF89a with a 4-color global palette:
    /// index 0 = red, 1 = green, 2 = blue, 3 = black (used as transparent when set).
    struct TestFrame {
        left: u16,
        top: u16,
        width: u16,
        height: u16,
        delay: u16,
        dispose: DisposalMethod,
        transparent: Option<u8>,
        pixels: Vec<u8>,
    }

    fn encode_gif(width: u16, height: u16, frames: &[TestFrame]) -> Vec<u8> {
        let palette = [
            255, 0, 0, // 0: red
            0, 255, 0, // 1: green
            0, 0, 255, // 2: blue
            0, 0, 0, // 3: transparent / black
        ];
        let mut out = Vec::new();
        {
            let mut enc = Encoder::new(&mut out, width, height, &palette).expect("encoder");
            enc.set_repeat(Repeat::Infinite).expect("repeat");
            for spec in frames {
                let mut f = Frame::from_indexed_pixels(
                    spec.width,
                    spec.height,
                    spec.pixels.clone(),
                    spec.transparent,
                );
                f.left = spec.left;
                f.top = spec.top;
                f.delay = spec.delay;
                f.dispose = spec.dispose;
                enc.write_frame(&f).expect("write frame");
            }
        }
        out
    }

    fn pixel_at(tex: &gdk::Texture, x: i32, y: i32) -> [u8; 4] {
        let mut dl = gdk::TextureDownloader::new(tex);
        dl.set_format(gdk::MemoryFormat::R8g8b8a8);
        let (bytes, stride) = dl.download_bytes();
        let off = y as usize * stride + x as usize * 4;
        [bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]
    }

    #[test]
    fn normalize_delay_clamps_zero_and_bounds() {
        assert_eq!(normalize_delay_ms(0), 100);
        assert_eq!(normalize_delay_ms(1), 100);
        assert_eq!(normalize_delay_ms(2), 20);
        assert_eq!(normalize_delay_ms(5), 50);
        assert_eq!(normalize_delay_ms(100), 1000);
        assert_eq!(normalize_delay_ms(5000), MAX_FRAME_DELAY_MS);
    }

    #[test]
    fn decode_first_frame_bgra_supports_gif_webp_png_and_downsamples() {
        // GIF frame 0 (red pixel at (0,0)).
        let gif_bytes = encode_gif(
            4,
            4,
            &[TestFrame {
                left: 0,
                top: 0,
                width: 4,
                height: 4,
                delay: 10,
                dispose: DisposalMethod::Keep,
                transparent: None,
                pixels: vec![0u8; 16],
            }],
        );
        let gif_img = decode_first_frame_bgra(gif_bytes, 2).expect("gif");
        assert_eq!((gif_img.width, gif_img.height), (2, 2));
        // Red in premul BGRA: [0, 0, 255, 255].
        assert_eq!(&gif_img.bgra[0..4], &[0, 0, 255, 255]);

        // Static WebP (lossless RGBA via image-webp encoder).
        let mut webp_buf = Vec::new();
        let enc = image_webp::WebPEncoder::new(&mut webp_buf);
        let src_rgba: Vec<u8> = [0, 255, 0, 128]
            .into_iter()
            .cycle()
            .take(4 * 4 * 4)
            .collect();
        enc.encode(&src_rgba, 4, 4, image_webp::ColorType::Rgba8)
            .expect("encode webp");
        let thumbnail = decode_static_texture(webp_buf.clone()).expect("WebP thumbnail");
        assert_eq!((thumbnail.width(), thumbnail.height()), (4, 4));
        let webp_img = decode_first_frame_bgra(webp_buf, 16).expect("webp");
        assert_eq!((webp_img.width, webp_img.height), (4, 4));
        // Premultiplied green at alpha 128 -> g = (255*128 + 127)/255 = 128.
        assert_eq!(&webp_img.bgra[0..4], &[0, 128, 0, 128]);

        // PNG via GDK texture download.
        let tex = gdk::MemoryTexture::new(
            4,
            4,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned([0, 0, 255, 255].repeat(16)),
            16,
        );
        let png_bytes = tex.save_to_png_bytes();
        let png_img = decode_first_frame_bgra(png_bytes.to_vec(), 2).expect("png");
        assert_eq!((png_img.width, png_img.height), (2, 2));
        // Blue in premul BGRA: [255, 0, 0, 255].
        assert_eq!(&png_img.bgra[0..4], &[255, 0, 0, 255]);

        // Empty / garbage fail safely.
        assert!(decode_first_frame_bgra(Vec::new(), 64).is_err());
        assert!(decode_first_frame_bgra(b"not an image".to_vec(), 64).is_err());
    }

    #[test]
    fn composites_keep_background_previous_and_transparency() {
        // 2×2 canvas testing all three disposal methods and transparent overlay:
        // Frame 0 (Keep): fill entire 2×2 red.
        // Frame 1 (Background): 1×1 green at (0,0); after frame 1, (0,0) clears to transparent.
        // Frame 2 (Previous): 2×2 blue at (1,0) and transparent elsewhere; after frame 2, restores
        //   post-frame-1 canvas ((0,0)=transparent, (1,0)=red, (0,1)=red, (1,1)=red).
        // Frame 3 (Keep): transparent 1×1 at (0,0) so we can observe the restored canvas.
        let bytes = encode_gif(
            2,
            2,
            &[
                TestFrame {
                    left: 0,
                    top: 0,
                    width: 2,
                    height: 2,
                    delay: 4,
                    dispose: DisposalMethod::Keep,
                    transparent: None,
                    pixels: vec![0, 0, 0, 0],
                },
                TestFrame {
                    left: 0,
                    top: 0,
                    width: 1,
                    height: 1,
                    delay: 0, // tests delay == 0 clamping to 100 ms
                    dispose: DisposalMethod::Background,
                    transparent: None,
                    pixels: vec![1],
                },
                TestFrame {
                    left: 0,
                    top: 0,
                    width: 2,
                    height: 1,
                    delay: 8,
                    dispose: DisposalMethod::Previous,
                    transparent: Some(3),
                    pixels: vec![3, 2], // (0,0) transparent (keeps cleared 0), (1,0) blue
                },
                TestFrame {
                    left: 0,
                    top: 0,
                    width: 1,
                    height: 1,
                    delay: 6,
                    dispose: DisposalMethod::Keep,
                    transparent: Some(3),
                    pixels: vec![3],
                },
            ],
        );

        let decoded = decode_gif_or_static(bytes, THUMB_GIF_MAX_BYTES).expect("decode");
        let DecodedImage::Animated(anim) = decoded else {
            panic!("expected Animated");
        };
        assert_eq!(anim.frame_count(), 4);
        assert_eq!((anim.width(), anim.height()), (2, 2));
        assert_eq!(anim.frame(0).delay_ms, 40);
        assert_eq!(anim.frame(1).delay_ms, 100);
        assert_eq!(anim.frame(2).delay_ms, 80);
        assert_eq!(anim.frame(3).delay_ms, 60);

        // Frame 0: all red.
        assert_eq!(pixel_at(&anim.frame(0).texture, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel_at(&anim.frame(0).texture, 1, 0), [255, 0, 0, 255]);

        // Frame 1: (0,0) green, rest kept red from frame 0.
        assert_eq!(pixel_at(&anim.frame(1).texture, 0, 0), [0, 255, 0, 255]);
        assert_eq!(pixel_at(&anim.frame(1).texture, 1, 0), [255, 0, 0, 255]);

        // Frame 2: (0,0) was cleared to transparent by frame 1's Background disposal
        // and frame 2 drew transparent there; (1,0) is blue; (1,1) stays red.
        assert_eq!(pixel_at(&anim.frame(2).texture, 0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel_at(&anim.frame(2).texture, 1, 0), [0, 0, 255, 255]);
        assert_eq!(pixel_at(&anim.frame(2).texture, 1, 1), [255, 0, 0, 255]);

        // Frame 3: Previous restored pre-frame-2 state, so (1,0) is red again and (0,0) stays transparent.
        assert_eq!(pixel_at(&anim.frame(3).texture, 0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel_at(&anim.frame(3).texture, 1, 0), [255, 0, 0, 255]);
        assert_eq!(pixel_at(&anim.frame(3).texture, 0, 1), [255, 0, 0, 255]);
    }

    #[test]
    fn downsamples_over_budget_gif_within_memory_limit() {
        // 40×20 × 4 frames = 12,800 RGBA bytes at full resolution.
        // Budget of 3,200 bytes must downsample proportionally (20×10 × 4 × 4 = 3,200).
        let frames: Vec<TestFrame> = (0..4)
            .map(|i| TestFrame {
                left: 0,
                top: 0,
                width: 40,
                height: 20,
                delay: 5,
                dispose: DisposalMethod::Keep,
                transparent: None,
                pixels: vec![(i % 3) as u8; 40 * 20],
            })
            .collect();
        let bytes = encode_gif(40, 20, &frames);
        let budget = 3200;
        let DecodedImage::Animated(anim) = decode_gif_or_static(bytes, budget).expect("decode")
        else {
            panic!("expected Animated");
        };
        assert_eq!(anim.frame_count(), 4);
        assert_eq!(
            (anim.width(), anim.height()),
            (40, 20),
            "logical dimensions preserve original aspect ratio"
        );
        assert!(
            anim.total_bytes() <= budget,
            "total {} exceeds budget {}",
            anim.total_bytes(),
            budget
        );
        assert_eq!(anim.frame(0).texture.width(), 20);
        assert_eq!(anim.frame(0).texture.height(), 10);
        // Frame 0 is solid red, frame 1 is solid green after downsampling.
        assert_eq!(pixel_at(&anim.frame(0).texture, 10, 5), [255, 0, 0, 255]);
        assert_eq!(pixel_at(&anim.frame(1).texture, 10, 5), [0, 255, 0, 255]);
    }

    #[test]
    fn caps_frame_count_at_max_gif_frames() {
        let frames: Vec<TestFrame> = (0..(MAX_GIF_FRAMES + 15))
            .map(|i| TestFrame {
                left: 0,
                top: 0,
                width: 2,
                height: 2,
                delay: 5,
                dispose: DisposalMethod::Keep,
                transparent: None,
                pixels: vec![(i % 3) as u8; 4],
            })
            .collect();
        let bytes = encode_gif(2, 2, &frames);
        let DecodedImage::Animated(anim) =
            decode_gif_or_static(bytes, THUMB_GIF_MAX_BYTES).expect("decode")
        else {
            panic!("expected Animated");
        };
        assert_eq!(anim.frame_count(), MAX_GIF_FRAMES);
    }

    #[test]
    fn single_frame_gif_degrades_to_static() {
        let bytes = encode_gif(
            4,
            4,
            &[TestFrame {
                left: 0,
                top: 0,
                width: 4,
                height: 4,
                delay: 10,
                dispose: DisposalMethod::Keep,
                transparent: None,
                pixels: vec![2; 16],
            }],
        );
        let decoded = decode_gif_or_static(bytes, THUMB_GIF_MAX_BYTES).expect("decode");
        assert!(!decoded.is_animated());
        assert_eq!(decoded.frame_count(), 1);
        let DecodedImage::Static(tex) = decoded else {
            panic!("expected Static");
        };
        assert_eq!(pixel_at(&tex, 0, 0), [0, 0, 255, 255]);
    }

    #[test]
    fn corrupted_second_frame_falls_back_to_first_frame_static() {
        let mut bytes = encode_gif(
            4,
            4,
            &[
                TestFrame {
                    left: 0,
                    top: 0,
                    width: 4,
                    height: 4,
                    delay: 5,
                    dispose: DisposalMethod::Keep,
                    transparent: None,
                    pixels: vec![0; 16],
                },
                TestFrame {
                    left: 0,
                    top: 0,
                    width: 4,
                    height: 4,
                    delay: 5,
                    dispose: DisposalMethod::Keep,
                    transparent: None,
                    pixels: vec![1; 16],
                },
            ],
        );
        // Truncate inside the second frame so frame 0 succeeds and frame 1 errors.
        let keep = bytes.len() - 6;
        bytes.truncate(keep);
        let decoded = decode_gif_or_static(bytes, THUMB_GIF_MAX_BYTES).expect("fallback static");
        assert!(!decoded.is_animated());
        assert_eq!(decoded.frame_count(), 1);
    }

    #[test]
    fn storyboard_jpeg_checks_source_and_scaled_texture_budgets() {
        use gtk4::gdk_pixbuf::{Colorspace, Pixbuf};
        let image = Pixbuf::new(Colorspace::Rgb, false, 8, 480, 270).unwrap();
        image.fill(0x3366_99ff);
        let jpeg = image.save_to_bufferv("jpeg", &[]).unwrap();
        let budget = 240 * 135 * 4;
        let decode =
            |grid, scale, limit| decode_storyboard_texture(jpeg.clone(), grid, scale, limit);
        assert!(decode((480, 270), 1, budget).is_none());
        assert!(decode((480, 270), 2, budget - 1).is_none());
        assert!(decode((240, 270), 2, budget).is_none());
        assert!(decode((480, 134), 2, budget).is_none());
        let texture = decode((480, 540), 2, budget).unwrap();
        assert_eq!((texture.width(), texture.height()), (240, 135));
    }

    #[test]
    fn garbage_bytes_return_error_without_panicking() {
        assert!(decode_gif_or_static(b"GIF89a\x00\x00not-a-valid-gif".to_vec(), 1024).is_err());
        assert!(decode_gif_or_static(Vec::new(), 1024).is_err());
    }

    #[test]
    fn oversized_headers_and_gif_payload_are_rejected_before_gdk_fallback() {
        // Forged 30000x30000 PNG IHDR (must fail preflight before GDK allocation).
        let mut png = Vec::from(&b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"[..]);
        png.extend_from_slice(&30_000u32.to_be_bytes());
        png.extend_from_slice(&30_000u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0]);
        assert!(decode_gif_or_static(png.clone(), VIEWER_GIF_MAX_BYTES).is_err());
        assert!(decode_first_frame_bgra(png, 64).is_err());

        // Forged 5000x5000 GIF header (> MAX_GIF_DIM).
        let mut gif = Vec::from(&b"GIF89a"[..]);
        gif.extend_from_slice(&5000u16.to_le_bytes());
        gif.extend_from_slice(&5000u16.to_le_bytes());
        gif.extend_from_slice(&[0, 0, 0]);
        assert!(decode_gif_or_static(gif, VIEWER_GIF_MAX_BYTES).is_err());

        // Oversized GIF payload (> MAX_GIF_INPUT_BYTES).
        let mut big_gif = vec![0u8; MAX_GIF_INPUT_BYTES + 1];
        big_gif[..6].copy_from_slice(b"GIF89a");
        assert!(decode_gif_or_static(big_gif, VIEWER_GIF_MAX_BYTES).is_err());
    }

    #[test]
    fn tiny_budget_degrades_multi_frame_gif_to_static() {
        let frames: Vec<TestFrame> = (0..4)
            .map(|i| TestFrame {
                left: 0,
                top: 0,
                width: 8,
                height: 8,
                delay: 5,
                dispose: DisposalMethod::Keep,
                transparent: None,
                pixels: vec![(i % 3) as u8; 64],
            })
            .collect();
        let bytes = encode_gif(8, 8, &frames);
        // Budget smaller than 4 frames * 1x1 * 4 bytes (= 16 bytes) forces static fallback.
        let decoded = decode_gif_or_static(bytes, 8).expect("degrade to static");
        assert!(!decoded.is_animated());
        assert_eq!(decoded.frame_count(), 1);
    }

    #[test]
    fn out_of_bounds_subframe_with_background_disposal_does_not_panic() {
        // Logical screen is 4×4:
        // Frame 0: fills 4×4 red.
        // Frame 1: left = 100 (> screen width), top = 0, dispose = Background.
        //   Must clip safely to copy_w == 0 without out-of-bounds slicing on canvas.
        // Frame 2: partially out of bounds (left = 3, top = 3, 2×2 green, Background).
        // Frame 3: transparent 1×1 to observe that (3,3) was cleared and (0,0) stayed red.
        let bytes = encode_gif(
            4,
            4,
            &[
                TestFrame {
                    left: 0,
                    top: 0,
                    width: 4,
                    height: 4,
                    delay: 5,
                    dispose: DisposalMethod::Keep,
                    transparent: None,
                    pixels: vec![0; 16],
                },
                TestFrame {
                    left: 100,
                    top: 0,
                    width: 2,
                    height: 2,
                    delay: 5,
                    dispose: DisposalMethod::Background,
                    transparent: None,
                    pixels: vec![1; 4],
                },
                TestFrame {
                    left: 3,
                    top: 3,
                    width: 2,
                    height: 2,
                    delay: 5,
                    dispose: DisposalMethod::Background,
                    transparent: None,
                    pixels: vec![1; 4],
                },
                TestFrame {
                    left: 0,
                    top: 0,
                    width: 1,
                    height: 1,
                    delay: 5,
                    dispose: DisposalMethod::Keep,
                    transparent: Some(3),
                    pixels: vec![3],
                },
            ],
        );
        let DecodedImage::Animated(anim) =
            decode_gif_or_static(bytes, THUMB_GIF_MAX_BYTES).expect("decode")
        else {
            panic!("expected Animated");
        };
        assert_eq!(anim.frame_count(), 4);
        assert_eq!(pixel_at(&anim.frame(1).texture, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel_at(&anim.frame(2).texture, 3, 3), [0, 255, 0, 255]);
        assert_eq!(pixel_at(&anim.frame(3).texture, 3, 3), [0, 0, 0, 0]);
        assert_eq!(pixel_at(&anim.frame(3).texture, 0, 0), [255, 0, 0, 255]);
    }

    /// Encode a single RGBA frame into a VP8L chunk payload (without RIFF/WEBP header).
    fn encode_vp8l_chunk(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
        let mut webp = Vec::new();
        let enc = image_webp::WebPEncoder::new(&mut webp);
        enc.encode(rgba, width, height, image_webp::ColorType::Rgba8)
            .expect("encode vp8l");
        assert_eq!(&webp[0..4], b"RIFF");
        assert_eq!(&webp[8..12], b"WEBP");
        assert_eq!(&webp[12..16], b"VP8L");
        let size = u32::from_le_bytes(webp[16..20].try_into().unwrap()) as usize;
        webp[20..20 + size].to_vec()
    }

    fn write_u24_le(out: &mut Vec<u8>, v: u32) {
        out.extend_from_slice(&v.to_le_bytes()[0..3]);
    }

    fn append_chunk(out: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]) {
        out.extend_from_slice(fourcc);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
    }

    struct WebpTestFrame {
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        duration_ms: u32,
        no_blend: bool,
        dispose_bg: bool,
        rgba: Vec<u8>,
    }

    fn build_animated_webp(canvas_w: u32, canvas_h: u32, frames: &[WebpTestFrame]) -> Vec<u8> {
        let mut body = Vec::new();
        // VP8X: flags = alpha (0x10) | animation (0x02) = 0x12.
        let mut vp8x = Vec::with_capacity(10);
        vp8x.extend_from_slice(&[0x12, 0, 0, 0]);
        write_u24_le(&mut vp8x, canvas_w - 1);
        write_u24_le(&mut vp8x, canvas_h - 1);
        append_chunk(&mut body, b"VP8X", &vp8x);

        // ANIM: opaque non-zero hint color + infinite loop (0); decoder must still
        // override background to transparent [0, 0, 0, 0].
        let mut anim = Vec::with_capacity(6);
        anim.extend_from_slice(&[10, 20, 30, 255]);
        anim.extend_from_slice(&0u16.to_le_bytes());
        append_chunk(&mut body, b"ANIM", &anim);

        for f in frames {
            let vp8l = encode_vp8l_chunk(f.w, f.h, &f.rgba);
            let mut anmf = Vec::with_capacity(16 + 8 + vp8l.len());
            write_u24_le(&mut anmf, f.x / 2);
            write_u24_le(&mut anmf, f.y / 2);
            write_u24_le(&mut anmf, f.w - 1);
            write_u24_le(&mut anmf, f.h - 1);
            write_u24_le(&mut anmf, f.duration_ms);
            let flags = (u8::from(f.no_blend) << 1) | u8::from(f.dispose_bg);
            anmf.push(flags);
            append_chunk(&mut anmf, b"VP8L", &vp8l);
            append_chunk(&mut body, b"ANMF", &anmf);
        }

        let mut out = Vec::with_capacity(12 + body.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((4 + body.len()) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(&body);
        out
    }

    fn solid_rgba(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        px.into_iter().cycle().take((w * h * 4) as usize).collect()
    }

    #[test]
    fn webp_animated_decodes_alpha_disposal_and_delays() {
        // 4×4 canvas:
        // Frame 0 (dispose_bg, duration 0 -> 100 ms): opaque red across full 4×4.
        // Frame 1 (no dispose, duration 50 ms): 2×2 green at (2, 0), no_blend;
        //   previous frame's dispose_bg must clear (0, 0) to transparent [0,0,0,0].
        // Frame 2 (no dispose, duration 20_000 -> 10_000 ms): 2×2 transparent at (0, 2);
        //   green at (2, 0) persists while (0, 0) remains transparent.
        let bytes = build_animated_webp(
            4,
            4,
            &[
                WebpTestFrame {
                    x: 0,
                    y: 0,
                    w: 4,
                    h: 4,
                    duration_ms: 0,
                    no_blend: true,
                    dispose_bg: true,
                    rgba: solid_rgba(4, 4, [255, 0, 0, 255]),
                },
                WebpTestFrame {
                    x: 2,
                    y: 0,
                    w: 2,
                    h: 2,
                    duration_ms: 50,
                    no_blend: true,
                    dispose_bg: false,
                    rgba: solid_rgba(2, 2, [0, 255, 0, 255]),
                },
                WebpTestFrame {
                    x: 0,
                    y: 2,
                    w: 2,
                    h: 2,
                    duration_ms: 20_000,
                    no_blend: false,
                    dispose_bg: false,
                    rgba: solid_rgba(2, 2, [0, 0, 255, 0]),
                },
            ],
        );

        let decoded = decode_gif_or_static(bytes, EMOTE_ANIM_MAX_BYTES).expect("decode webp");
        let DecodedImage::Animated(anim) = decoded else {
            panic!("expected Animated WebP");
        };
        assert_eq!(anim.frame_count(), 3);
        assert_eq!((anim.width(), anim.height()), (4, 4));
        assert_eq!(anim.frame(0).delay_ms, 100);
        assert_eq!(anim.frame(1).delay_ms, 50);
        assert_eq!(anim.frame(2).delay_ms, MAX_FRAME_DELAY_MS);

        assert_eq!(pixel_at(&anim.frame(0).texture, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel_at(&anim.frame(1).texture, 0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel_at(&anim.frame(1).texture, 2, 0), [0, 255, 0, 255]);
        assert_eq!(pixel_at(&anim.frame(2).texture, 0, 0), [0, 0, 0, 0]);
        assert_eq!(pixel_at(&anim.frame(2).texture, 2, 0), [0, 255, 0, 255]);
    }

    #[test]
    fn webp_downsamples_over_budget_and_single_frame_degrades_static() {
        let bytes = build_animated_webp(
            40,
            20,
            &[
                WebpTestFrame {
                    x: 0,
                    y: 0,
                    w: 40,
                    h: 20,
                    duration_ms: 40,
                    no_blend: true,
                    dispose_bg: false,
                    rgba: solid_rgba(40, 20, [255, 0, 0, 255]),
                },
                WebpTestFrame {
                    x: 0,
                    y: 0,
                    w: 40,
                    h: 20,
                    duration_ms: 40,
                    no_blend: true,
                    dispose_bg: false,
                    rgba: solid_rgba(40, 20, [0, 255, 0, 255]),
                },
            ],
        );
        let budget = 1600; // 40×20×4×2 = 6400 > 1600 -> 20×10×4×2 = 1600
        let DecodedImage::Animated(anim) = decode_gif_or_static(bytes, budget).expect("decode")
        else {
            panic!("expected Animated WebP");
        };
        assert_eq!(anim.frame_count(), 2);
        assert_eq!((anim.width(), anim.height()), (40, 20));
        assert!(anim.total_bytes() <= budget);
        assert_eq!(anim.frame(0).texture.width(), 20);
        assert_eq!(anim.frame(0).texture.height(), 10);

        // Single-frame static WebP degrades to Static.
        let mut single = Vec::new();
        image_webp::WebPEncoder::new(&mut single)
            .encode(
                &solid_rgba(4, 4, [0, 0, 255, 255]),
                4,
                4,
                image_webp::ColorType::Rgba8,
            )
            .expect("encode static webp");
        let decoded = decode_gif_or_static(single, EMOTE_ANIM_MAX_BYTES).expect("decode static");
        assert!(!decoded.is_animated());
        let DecodedImage::Static(tex) = decoded else {
            panic!("expected Static");
        };
        assert_eq!(pixel_at(&tex, 0, 0), [0, 0, 255, 255]);
    }

    #[test]
    fn webp_truncated_or_corrupt_falls_back_safely() {
        let mut bytes = build_animated_webp(
            4,
            4,
            &[
                WebpTestFrame {
                    x: 0,
                    y: 0,
                    w: 4,
                    h: 4,
                    duration_ms: 40,
                    no_blend: true,
                    dispose_bg: false,
                    rgba: solid_rgba(4, 4, [255, 0, 0, 255]),
                },
                WebpTestFrame {
                    x: 0,
                    y: 0,
                    w: 4,
                    h: 4,
                    duration_ms: 40,
                    no_blend: true,
                    dispose_bg: false,
                    rgba: solid_rgba(4, 4, [0, 255, 0, 255]),
                },
            ],
        );
        // Truncate inside the second frame so frame 0 succeeds and degrades to Static.
        let keep = bytes.len() - 4;
        bytes.truncate(keep);
        let decoded = decode_gif_or_static(bytes, EMOTE_ANIM_MAX_BYTES).expect("fallback static");
        assert!(!decoded.is_animated());

        // Garbage WebP header must return Err without panicking.
        assert!(
            decode_gif_or_static(b"RIFF\x10\x00\x00\x00WEBPBAD!corrupt".to_vec(), 1024).is_err()
        );
    }
}
