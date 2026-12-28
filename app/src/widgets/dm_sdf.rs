//! Resolution-independent danmaku glyphs: one single-channel signed
//! distance field per comment, generated once at the largest scale the
//! comment can be shown at (`k_s`, fullscreen picture) and drawn at any
//! smaller scale by a threshold shader (fill / outline / shadow / opacity).
//!
//! Pure data, no GTK: callable from any thread that owns its own pango
//! context ([`SdfGen`] is `!Send`; create it on the generating thread).
//!
//! Pipeline per comment: unhinted pango layout at `p.fs * k_s`, then the
//! `layout_path` coverage into a cairo A8 surface at 1x, then an
//! anti-aliased distance transform (inside and outside): the nearest
//! covered texel by a Felzenszwalb exact EDT, plus the sub-texel edge
//! offset in it from its coverage and edge normal (Gustavson & Strand),
//! `d = outside - inside`, stored as R8 linear over +-`spread` texels.
//! Runs set in a colour font (CBDT / sbix / COLR) are not traced as
//! paths: they are drawn as they are (`show_glyph_string`) into a
//! premultiplied 4-byte layer of the same size and their alpha is folded
//! into the coverage, so the outline / shadow encloses the emoji while the
//! comment colour does not tint it.
//!
//! Research: task `11-04-dm-sdf-glyphs`, `research/sdf-generation-summary.md`.

use std::f32::consts::FRAC_1_SQRT_2;
use std::ffi::{c_int, c_void};

use danmaku::{
    BIG_EMOTE_SCALE, DanmakuRich, DanmakuSegment, INLINE_EMOTE_SCALE, LayoutConfig, Placed,
    emote_aspect,
};
use pango::glib::translate::ToGlibPtr;
use pango::prelude::FontMapExt;
use pangocairo::cairo;

use crate::dm_emote_bank::DmEmoteBank;
use crate::gif_decode::DmEmoteImage;

const EMOTE_CHAR: char = '\u{FFFC}';

pub(crate) struct ResolvedInlineEmote {
    pub(crate) byte: i32,
    pub(crate) img: DmEmoteImage,
    pub(crate) w_px: f64,
    pub(crate) h_px: f64,
}

/// Resolve every inline emote in `segs` from `bank`, returning the Pango text
/// (with U+FFFC placeholders) and positioned emote descriptors, or `None` if
/// any emote is missing from the bank.
pub(crate) fn resolve_inline_emotes(
    segs: &[DanmakuSegment],
    fs: f64,
    k: f64,
    bank: &DmEmoteBank,
) -> Option<(String, Vec<ResolvedInlineEmote>)> {
    let mut text = String::new();
    let mut out = Vec::new();
    let h_px = fs * INLINE_EMOTE_SCALE * k;
    for seg in segs {
        match seg {
            DanmakuSegment::Text(t) => text.push_str(t),
            DanmakuSegment::Emote { emote, .. } => {
                let img = bank.get(&emote.url)?;
                let w_px = h_px * emote_aspect(emote.width, emote.height, 2.5);
                let byte = i32::try_from(text.len()).ok()?;
                text.push(EMOTE_CHAR);
                out.push(ResolvedInlineEmote {
                    byte,
                    img,
                    w_px,
                    h_px,
                });
            }
        }
    }
    Some((text, out))
}

/// Configure `layout` with font metrics and `AttrShape` placeholders for
/// resolved inline emotes; returns `mid` (units relative to baseline).
pub(crate) fn apply_inline_layout(
    layout: &pango::Layout,
    text: &str,
    emotes: &[ResolvedInlineEmote],
    fs: f64,
    k: f64,
    bold: bool,
) -> i32 {
    let mut desc = pango::FontDescription::new();
    desc.set_family("sans");
    desc.set_absolute_size(fs * k * f64::from(pango::SCALE));
    desc.set_weight(if bold {
        pango::Weight::Bold
    } else {
        pango::Weight::Normal
    });
    layout.set_font_description(Some(&desc));
    layout.set_text(text);
    let ctx = layout.context();
    let fm = ctx.metrics(Some(&desc), None);
    let mid = (fm.descent() - fm.ascent()) / 2;
    let s = f64::from(pango::SCALE);
    let attrs = pango::AttrList::new();
    for em in emotes {
        let bw = (em.w_px * s).round() as i32;
        let bh = (em.h_px * s).round() as i32;
        let rect = pango::Rectangle::new(0, mid - bh / 2, bw, bh);
        let mut attr: pango::Attribute = pango::AttrShape::new(&rect, &rect).into();
        let start = em.byte.max(0) as u32;
        attr.set_start_index(start);
        attr.set_end_index(start + EMOTE_CHAR.len_utf8() as u32);
        attrs.insert(attr);
    }
    layout.set_attributes(Some(&attrs));
    mid
}

/// Draw premultiplied BGRA8888 `img` aspect-fit centered inside
/// `(x, y, box_w, box_h)` on `cr`.
pub(crate) fn blit_emote_to_cairo(
    cr: &cairo::Context,
    img: &DmEmoteImage,
    x: f64,
    y: f64,
    box_w: f64,
    box_h: f64,
) -> Option<()> {
    let (iw, ih) = (
        i32::try_from(img.width).ok()?,
        i32::try_from(img.height).ok()?,
    );
    if iw <= 0 || ih <= 0 || box_w <= 0.0 || box_h <= 0.0 {
        return None;
    }
    let mut surf = cairo::ImageSurface::create(cairo::Format::ARgb32, iw, ih).ok()?;
    let stride = usize::try_from(surf.stride()).ok()?;
    let src_row = (iw as usize) * 4;
    {
        let mut data = surf.data().ok()?;
        for (dst, src) in data
            .chunks_mut(stride)
            .zip(img.bgra.chunks_exact(src_row))
            .take(ih as usize)
        {
            dst[..src_row].copy_from_slice(src);
        }
    }
    surf.mark_dirty();
    let ratio = (box_w / f64::from(iw)).min(box_h / f64::from(ih));
    let fw = f64::from(iw) * ratio;
    let fh = f64::from(ih) * ratio;
    let dx = x + (box_w - fw) * 0.5;
    let dy = y + (box_h - fh) * 0.5;
    cr.save().ok()?;
    cr.translate(dx, dy);
    cr.scale(ratio, ratio);
    cr.set_source_surface(&surf, 0.0, 0.0).ok()?;
    cr.source().set_filter(cairo::Filter::Best);
    cr.paint().ok()?;
    cr.restore().ok()?;
    Some(())
}

/// Largest bitmap side accepted (same bound as the bitmap rasterizer).
const MAX_SIDE: i32 = 16384;

/// Extra texels of distance kept beyond the outline / shadow reach, so the
/// outer anti-aliasing ramp (`0.5 / f` texels) still fits for `f >= 1/6`:
/// a 480 px wide picture with fields made for a 1440p fullscreen is
/// `f = 0.1875`. Below that the shader narrows the ramp (see
/// [`ShadeParams`]) instead of reading the saturated field as a halo.
const SPREAD_MARGIN: f64 = 3.0;

/// One generated comment, plain `Send` data.
#[derive(Debug, Clone)]
pub(crate) struct SdfEntry {
    /// R8 distance field, `w * h` bytes, tightly packed (stride = `w`;
    /// upload with `GL_UNPACK_ALIGNMENT = 1`). See [`encode`] / [`decode`].
    pub(crate) sdf: Vec<u8>,
    /// Texture size in texels.
    pub(crate) w: i32,
    pub(crate) h: i32,
    /// Distance range of the encoding in texels (`spread(cfg, k_s)`).
    pub(crate) spread: f32,
    /// Device pixels per PlayRes pixel the field was generated at.
    pub(crate) k_s: f64,
    /// Text box (pango logical rect) inside the texture, texels. Unhinted,
    /// so fractional. At target scale `k_t` it is `box * k_t / k_s` device
    /// pixels, the size handed to `place()`.
    pub(crate) box_x: f64,
    pub(crate) box_y: f64,
    pub(crate) box_w: f64,
    pub(crate) box_h: f64,
    /// Colour runs (emoji), same size and origin as `sdf`: premultiplied
    /// cairo ARGB32 bytes (BGRA in memory on little endian, like the
    /// bitmap rasterizer), stride `4 * w`. `None` when the comment has no
    /// colour run.
    pub(crate) emoji: Option<Vec<u8>>,
}

/// Distance range in texels for the current style at `k_s`:
/// `ceil((outline + shadow) * k_s + SPREAD_MARGIN)` with the PlayRes border
/// widths of [`danmaku::ass::border_values`].
pub(crate) fn spread(cfg: &LayoutConfig, k_s: f64) -> i32 {
    let (outline, shadow) = danmaku::ass::border_values(cfg);
    ((outline + shadow) * k_s + SPREAD_MARGIN).ceil() as i32
}

/// Generation scale: the largest fullscreen picture height over all
/// outputs, divided by `play_h`. `outputs` are output sizes in device
/// pixels; `dar` is the picture's display aspect (w / h; `None` or not
/// positive = fills the output). The picture is fitted keep-aspect, so
/// its height is `min(h, w / dar)`. `None` if no output has a positive
/// size or `play_h <= 0`. Callers still compare with the current target
/// scale: drawing above `k_s` would magnify, so `k_t > k_s` regenerates.
pub(crate) fn k_s(
    outputs: impl IntoIterator<Item = (f64, f64)>,
    dar: Option<f64>,
    play_h: f64,
) -> Option<f64> {
    if play_h <= 0.0 {
        return None;
    }
    let dar = dar.filter(|d| d.is_finite() && *d > 0.0);
    outputs
        .into_iter()
        .filter(|&(w, h)| w > 0.0 && h > 0.0)
        .map(|(w, h)| dar.map_or(h, |d| h.min(w / d)))
        .reduce(f64::max)
        .map(|h| h / play_h)
}

/// Signed distance (texels, positive outside) to its R8 code:
/// `round((0.5 - d / (2 * spread)) * 255)`, clamped. Inside is above 127.
pub(crate) fn encode(d: f32, spread: f32) -> u8 {
    ((0.5 - d / (2.0 * spread)) * 255.0)
        .round()
        .clamp(0.0, 255.0) as u8
}

/// Inverse of [`encode`]; on the GPU `d = (0.5 - texel.r) * 2 * spread`.
#[cfg(test)]
pub(crate) fn decode(b: u8, spread: f32) -> f32 {
    (0.5 - f32::from(b) / 255.0) * 2.0 * spread
}

/// Per-quad shader parameters for drawing an entry at target scale `k_t`
/// (device pixels per PlayRes pixel), with the frame's [`frame_opacity`]
/// (a uniform). The GL shader (`player::DmQuad`) and the CPU reference use
/// the same formulas:
///
/// ```text
/// d     = decode(sample(uv))                  // texels, + outside
/// dp    = d * f
/// r     = 0.5 / clamp(spread * f - outline_px, 0.001, 0.5)
/// fill  = clamp(0.5 - dp * r)
/// under = outline_px > 0 ? clamp(0.5 - (dp - outline_px) * r)
///       : shadow_tex > 0 ? clamp(0.5 - decode(sample(uv - shadow_tex)) * f * r)
///       : 0
/// (E, e) = emoji sample (premultiplied rgb, alpha), 0 without a layer
/// text  = max(fill - e, 0)                    // comment colour weight
/// a     = max(fill + (1 - fill) * under, e) * opacity
/// rgb   = (color * text + E) * opacity        // premultiplied
/// ```
///
/// `r` is 1 (a one-pixel anti-aliasing ramp) whenever the encoded range
/// reaches past the outer ramp ([`SPREAD_MARGIN`]); for smaller pictures it
/// steepens the ramp so it still ends inside the range (a saturated field
/// would otherwise show as a faint halo over the whole quad).
///
/// `a` is cairo's group (shadow / outline, then the fill over it) times
/// the opacity; the colour runs replace the fill colour where they are
/// opaque instead of being tinted or composited over it. The emoji alpha
/// is folded into the field's coverage, so `fill` already covers `e` and
/// `fill - e` is the text-only part; the `max` only guards the field's
/// filtered edge. `rgb <= a` per channel (`text + e = max(fill, e)`), so
/// the result stays valid premultiplied.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ShadeParams {
    /// Device pixels per texel, `k_t / k_s` (at most 1: only shrinks).
    pub(crate) f: f64,
    /// Outline width in device pixels (`outline * k_t`), 0 = none.
    pub(crate) outline_px: f64,
    /// Shadow offset in texels on both axes (`shadow * k_s`), 0 = none.
    pub(crate) shadow_tex: f64,
    /// Comment colour, `0xRRGGBB`.
    pub(crate) color: u32,
}

/// Opacity of every comment of a frame (not part of the field, so
/// changing it keeps the cache).
pub(crate) fn frame_opacity(cfg: &LayoutConfig) -> f64 {
    cfg.opacity.clamp(0.0, 1.0)
}

/// [`ShadeParams`] for comment `p` of an entry made at `k_s`, drawn at `k_t`.
pub(crate) fn shade_params(p: &Placed, cfg: &LayoutConfig, k_s: f64, k_t: f64) -> ShadeParams {
    let (outline, shadow) = danmaku::ass::border_values(cfg);
    ShadeParams {
        f: k_t / k_s,
        outline_px: outline * k_t,
        shadow_tex: shadow * k_s,
        color: p.color,
    }
}

/// A pango layout on a private font map with hinting off (outlines, metrics
/// and glyph positions), so shapes scale linearly with the font size. The
/// layout belongs to the calling thread.
pub(crate) fn unhinted_layout() -> Option<pango::Layout> {
    let font_map = pangocairo::FontMap::new();
    let context = font_map.create_context();
    let mut options = cairo::FontOptions::new().ok()?;
    options.set_hint_style(cairo::HintStyle::None);
    options.set_hint_metrics(cairo::HintMetrics::Off);
    options.set_antialias(cairo::Antialias::Gray);
    pangocairo::functions::context_set_font_options(&context, Some(&options));
    context.set_round_glyph_positions(false);
    Some(pango::Layout::new(&context))
}

/// Sets font and text of `layout` for `p` at `k` device pixels per PlayRes
/// pixel (same description as the bitmap rasterizer).
pub(crate) fn set_comment(layout: &pango::Layout, p: &Placed, cfg: &LayoutConfig, k: f64) {
    let mut desc = pango::FontDescription::new();
    desc.set_family("sans");
    desc.set_absolute_size(p.fs * k * f64::from(pango::SCALE));
    desc.set_weight(if cfg.bold {
        pango::Weight::Bold
    } else {
        pango::Weight::Normal
    });
    layout.set_font_description(Some(&desc));
    layout.set_text(&p.text);
}

/// Four fractional-pixel values (a rectangle or bounds).
pub(crate) type Rect4 = (f64, f64, f64, f64);

/// Union of ink and logical extents in fractional pixels:
/// `(min_x, min_y, max_x, max_y)`, plus the logical rect `(x, y, w, h)`.
pub(crate) fn extents(layout: &pango::Layout) -> (Rect4, Rect4) {
    let (ink, logical) = layout.extents();
    let s = f64::from(pango::SCALE);
    let px = |v: i32| f64::from(v) / s;
    let bounds = (
        px(ink.x().min(logical.x())),
        px(ink.y().min(logical.y())),
        px((ink.x() + ink.width()).max(logical.x() + logical.width())),
        px((ink.y() + ink.height()).max(logical.y() + logical.height())),
    );
    let lrect = (
        px(logical.x()),
        px(logical.y()),
        px(logical.width()),
        px(logical.height()),
    );
    (bounds, lrect)
}

// harfbuzz is a dependency of pango (`pango.pc` requires it publicly, so
// pango-sys already links it; the attribute only makes it explicit);
// `pango_font_get_hb_font` hands out the font's own `hb_font_t`. No safe
// binding is in the dependency tree. Signatures follow `hb.h`: `hb_bool_t`
// is `int`; the colour queries need harfbuzz >= 7.0 (`has_paint`).
#[link(name = "harfbuzz")]
unsafe extern "C" {
    fn hb_font_get_face(font: *mut c_void) -> *mut c_void;
    fn hb_ot_color_has_png(face: *mut c_void) -> c_int;
    fn hb_ot_color_has_layers(face: *mut c_void) -> c_int;
    fn hb_ot_color_has_paint(face: *mut c_void) -> c_int;
}

/// Whether `font` draws its glyphs in colour: bitmap (CBDT / sbix, i.e.
/// harfbuzz `png`) or COLR v0 / v1 tables. OpenType-SVG is not treated
/// as colour (cairo may not draw it; such fonts carry outlines too).
pub(crate) fn is_color_font(font: &pango::Font) -> bool {
    let ptr: *mut pango::ffi::PangoFont = font.to_glib_none().0;
    // SAFETY: `ptr` is a live PangoFont borrowed from `font` for this call.
    // The returned hb_font_t is owned by the font (not referenced, not
    // freed here) and stays valid while `font` is alive. pango returns it
    // as `gconstpointer`; the harfbuzz calls below only read through it.
    let hb = unsafe { pango::ffi::pango_font_get_hb_font(ptr) } as *mut c_void;
    if hb.is_null() {
        return false;
    }
    // SAFETY: `hb` is a valid hb_font_t (above); hb_font_get_face returns
    // its face without a new reference, valid as long as the font.
    let face = unsafe { hb_font_get_face(hb) };
    if face.is_null() {
        return false;
    }
    // SAFETY: `face` is a valid hb_face_t; the queries only read tables.
    unsafe {
        hb_ot_color_has_png(face) != 0
            || hb_ot_color_has_layers(face) != 0
            || hb_ot_color_has_paint(face) != 0
    }
}

/// Reusable distance-transform buffers.
#[derive(Default)]
struct Scratch {
    /// Coverage in `0..=1`.
    img: Vec<f32>,
    /// Unit edge normal of partially covered texels (into the coverage),
    /// zero elsewhere ([`edge_normals`]).
    gx: Vec<f32>,
    gy: Vec<f32>,
    /// Column pass: squared distance to, and row of, the nearest seed.
    col_d: Vec<f32>,
    col_arg: Vec<u32>,
    /// One line of the 1-D transform: input, output, nearest index, and
    /// the lower envelope (parabola vertices, boundaries).
    f: Vec<f32>,
    d: Vec<f32>,
    arg: Vec<u32>,
    v: Vec<usize>,
    z: Vec<f32>,
    /// Unsigned distances of the two sides.
    outside: Vec<f32>,
    inside: Vec<f32>,
}

/// "Infinite" squared distance of the EDT.
const INF: f32 = 1e20;

/// 1-D squared EDT (Felzenszwalb & Huttenlocher) of `f` into `d`, with
/// the index of the nearest sample in `arg`. `v`, `z`: envelope scratch
/// of at least `f.len()` and `f.len() + 1`.
fn edt_1d(f: &[f32], d: &mut [f32], arg: &mut [u32], v: &mut [usize], z: &mut [f32]) {
    let n = f.len();
    let mut k = 0usize;
    v[0] = 0;
    z[0] = -INF;
    z[1] = INF;
    for q in 1..n {
        loop {
            let r = v[k];
            let (qf, rf) = (q as f32, r as f32);
            // Intersection of the parabolas of q and r.
            let x = ((f[q] + qf * qf) - (f[r] + rf * rf)) / (2.0 * (qf - rf));
            if x <= z[k] {
                if k > 0 {
                    k -= 1;
                    continue;
                }
                // The parabola of q hides v[0] everywhere: q replaces it.
                v[0] = q;
                z[0] = -INF;
                z[1] = INF;
            } else {
                k += 1;
                v[k] = q;
                z[k] = x;
                z[k + 1] = INF;
            }
            break;
        }
    }
    k = 0;
    for q in 0..n {
        while z[k + 1] < q as f32 {
            k += 1;
        }
        let r = v[k];
        let dq = q as f32 - r as f32;
        d[q] = f[r] + dq * dq;
        arg[q] = r as u32;
    }
}

/// Distance from a texel's centre to the straight edge crossing it, from
/// its coverage `a` and the unit edge normal `(nx, ny)` (either sign):
/// Gustavson & Strand's `edgedf` ("Anti-aliased Euclidean distance
/// transform", 2011). Negative when the centre is covered.
fn edge_df(nx: f32, ny: f32, a: f32) -> f32 {
    let (mut gx, mut gy) = (nx.abs(), ny.abs());
    if gx < gy {
        std::mem::swap(&mut gx, &mut gy);
    }
    if gy == 0.0 {
        return 0.5 - a;
    }
    let a1 = 0.5 * gy / gx;
    if a < a1 {
        0.5 * (gx + gy) - (2.0 * gx * gy * a).sqrt()
    } else if a < 1.0 - a1 {
        (0.5 - a) * gx
    } else {
        -0.5 * (gx + gy) + (2.0 * gx * gy * (1.0 - a)).sqrt()
    }
}

/// Unit edge normals of the partially covered texels of `s.img` (Sobel
/// with `sqrt 2` weights); zero elsewhere and on the border.
fn edge_normals(s: &mut Scratch, w: usize, h: usize) {
    let (img, gx, gy) = (&s.img, &mut s.gx, &mut s.gy);
    gx.clear();
    gx.resize(w * h, 0.0);
    gy.clear();
    gy.resize(w * h, 0.0);
    let s2 = std::f32::consts::SQRT_2;
    for y in 1..h.saturating_sub(1) {
        for x in 1..w - 1 {
            let k = y * w + x;
            if img[k] <= 0.0 || img[k] >= 1.0 {
                continue;
            }
            let nx = img[k - w + 1] + s2 * img[k + 1] + img[k + w + 1]
                - img[k - w - 1]
                - s2 * img[k - 1]
                - img[k + w - 1];
            let ny = img[k + w - 1] + s2 * img[k + w] + img[k + w + 1]
                - img[k - w - 1]
                - s2 * img[k - w]
                - img[k - w + 1];
            let len = (nx * nx + ny * ny).sqrt();
            if len > 0.0 {
                gx[k] = nx / len;
                gy[k] = ny / len;
            }
        }
    }
}

/// Unsigned distance (texels) from every texel to the edge of the shape
/// whose coverage is `s.img` (`inside == false`) or `1 - s.img`
/// (`inside == true`), into `out`; 0 where fully covered. The nearest
/// texel with any coverage (the seed) is found by an exact EDT over texel
/// centres; the distance is then refined by the sub-texel edge offset in
/// the seed ([`edge_df`]): the mean of the distance to the seed's edge
/// line and of the centre distance corrected along the direction to it.
/// `INF` where this side has no seed at all.
fn side_distance(s: &mut Scratch, inside: bool, w: usize, h: usize, out: &mut Vec<f32>) {
    let n = w * h;
    let m = w.max(h);
    let Scratch {
        img,
        gx,
        gy,
        col_d,
        col_arg,
        f,
        d,
        arg,
        v,
        z,
        ..
    } = s;
    let cov = |i: usize| if inside { 1.0 - img[i] } else { img[i] };
    col_d.clear();
    col_d.resize(n, INF);
    col_arg.clear();
    col_arg.resize(n, 0);
    f.resize(m, 0.0);
    d.resize(m, 0.0);
    arg.resize(m, 0);
    v.resize(m, 0);
    z.resize(m + 1, 0.0);
    for x in 0..w {
        let (mut any, mut all) = (false, true);
        for (y, fy) in f[..h].iter_mut().enumerate() {
            let seed = cov(y * w + x) > 0.0;
            any |= seed;
            all &= seed;
            *fy = if seed { 0.0 } else { INF };
        }
        if !any {
            continue;
        }
        if all {
            // Every texel is its own nearest seed (common on the inside
            // side, whose seeds are all texels not fully covered).
            for y in 0..h {
                col_d[y * w + x] = 0.0;
                col_arg[y * w + x] = y as u32;
            }
            continue;
        }
        edt_1d(&f[..h], &mut d[..h], &mut arg[..h], v, z);
        for y in 0..h {
            col_d[y * w + x] = d[y];
            col_arg[y * w + x] = arg[y];
        }
    }
    out.clear();
    out.resize(n, 0.0);
    for y in 0..h {
        let row = &col_d[y * w..(y + 1) * w];
        if row.iter().all(|&c| c == 0.0) {
            for (x, a) in arg[..w].iter_mut().enumerate() {
                *a = x as u32;
            }
        } else {
            edt_1d(row, &mut d[..w], &mut arg[..w], v, z);
        }
        for (x, &ax) in arg[..w].iter().enumerate() {
            let i = y * w + x;
            if cov(i) >= 1.0 {
                continue;
            }
            let sx = ax as usize;
            if row[sx] >= INF {
                out[i] = INF;
                continue;
            }
            let sy = col_arg[y * w + sx] as usize;
            let si = sy * w + sx;
            let a = cov(si).clamp(0.0, 1.0);
            let (dx, dy) = (x as f32 - sx as f32, y as f32 - sy as f32);
            // Outward normal of this side's shape (the gradient points
            // into the coverage of `img`).
            let (nx, ny) = if inside {
                (gx[si], gy[si])
            } else {
                (-gx[si], -gy[si])
            };
            let di = (dx * dx + dy * dy).sqrt();
            out[i] = if nx != 0.0 || ny != 0.0 {
                // Two estimates of the distance to the edge crossing the
                // seed texel. `line`: to the straight edge through it
                // along its own normal; exact for straight edges, short
                // past stroke ends and around curves (bounded by the
                // texel's half diagonal: the edge crosses its square).
                // `toward`: taking the direction to the seed as the
                // normal (Gustavson's propagation estimate), long when
                // the edge is oblique to it. Their mean tracks the exact
                // raster best (`outline_edges_follow_the_exact_raster`).
                let line = (dx * nx + dy * ny + edge_df(nx, ny, a))
                    .clamp(di - FRAC_1_SQRT_2, di + FRAC_1_SQRT_2);
                let toward = if di == 0.0 {
                    edge_df(nx, ny, a)
                } else {
                    di + edge_df(dx / di, dy / di, a)
                };
                (0.5 * (line + toward)).max(0.0)
            } else {
                // A fully covered seed (an edge on the texel grid).
                let df = if di == 0.0 {
                    0.5 - a
                } else {
                    edge_df(dx / di, dy / di, a)
                };
                (di + df).max(0.0)
            };
        }
    }
}

/// Signed distance field (texels, positive outside) of an anti-aliased
/// coverage image (`w * h`, tightly packed), encoded to R8 over
/// `+-spread`. Partially covered texels locate the edge to a fraction of
/// a texel from their coverage and edge normal (see [`side_distance`]).
fn coverage_to_sdf(cov: &[u8], w: usize, h: usize, spread: f32, s: &mut Scratch) -> Vec<u8> {
    s.img.clear();
    s.img
        .extend(cov[..w * h].iter().map(|&c| f32::from(c) / 255.0));
    edge_normals(s, w, h);
    let mut outside = std::mem::take(&mut s.outside);
    let mut inside = std::mem::take(&mut s.inside);
    side_distance(s, false, w, h, &mut outside);
    side_distance(s, true, w, h, &mut inside);
    let out = outside
        .iter()
        .zip(&inside)
        .map(|(o, i)| encode(o - i, spread))
        .collect();
    s.outside = outside;
    s.inside = inside;
    out
}

/// One run to draw: its font, glyphs and pen origin (fractional px, in the
/// texture's frame).
struct Run {
    font: pango::Font,
    glyphs: pango::GlyphString,
    x: f64,
    y: f64,
}

/// Distance-field generator owning an unhinted pango layout and the EDT
/// buffers. `!Send`: create it on the thread that generates.
pub(crate) struct SdfGen {
    layout: pango::Layout,
    scratch: Scratch,
}

impl SdfGen {
    pub(crate) fn new() -> Option<Self> {
        Some(Self {
            layout: unhinted_layout()?,
            scratch: Scratch::default(),
        })
    }

    /// Generates the entry of `p` at `k_s` (see [`k_s`]). `None` if the
    /// texture would be empty or too large, or cairo fails.
    #[cfg(test)]
    pub(crate) fn generate(
        &mut self,
        p: &Placed,
        cfg: &LayoutConfig,
        k_s: f64,
    ) -> Option<SdfEntry> {
        self.generate_with_emotes(p, cfg, k_s, None)
            .map(|(entry, _)| entry)
    }

    /// Generates the entry of `p` at `k_s`, resolving live danmaku emotes from
    /// `bank` when present. Returns `(entry, missing_emote)`.
    pub(crate) fn generate_with_emotes(
        &mut self,
        p: &Placed,
        cfg: &LayoutConfig,
        k_s: f64,
        bank: Option<&DmEmoteBank>,
    ) -> Option<(SdfEntry, bool)> {
        match p.rich.as_deref() {
            Some(DanmakuRich::Big { emote, fallback }) => {
                if let Some(img) = bank.and_then(|b| b.get(&emote.url)) {
                    return self
                        .generate_big_emote(p, cfg, k_s, &img)
                        .map(|e| (e, false));
                }
                let mut fb = p.clone();
                fb.text = fallback.clone();
                fb.rich = None;
                self.generate_text_and_inline(p, &fb.text, &[], cfg, k_s)
                    .map(|e| (e, true))
            }
            Some(DanmakuRich::Inline(segs)) => {
                if let Some(bank) = bank
                    && let Some((text, emotes)) = resolve_inline_emotes(segs, p.fs, k_s, bank)
                {
                    return self
                        .generate_text_and_inline(p, &text, &emotes, cfg, k_s)
                        .map(|e| (e, false));
                }
                self.generate_text_and_inline(p, &p.text, &[], cfg, k_s)
                    .map(|e| (e, true))
            }
            None => self
                .generate_text_and_inline(p, &p.text, &[], cfg, k_s)
                .map(|e| (e, false)),
        }
    }

    fn generate_big_emote(
        &mut self,
        p: &Placed,
        cfg: &LayoutConfig,
        k_s: f64,
        img: &DmEmoteImage,
    ) -> Option<SdfEntry> {
        let spread = spread(cfg, k_s);
        let box_h = p.fs * BIG_EMOTE_SCALE * k_s;
        let box_w = p.width * k_s;
        let w = box_w.ceil() as i32 + 2 * spread;
        let h = box_h.ceil() as i32 + 2 * spread;
        if w <= 0 || h <= 0 || w > MAX_SIDE || h > MAX_SIDE {
            return None;
        }
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
        {
            let cr = cairo::Context::new(&surface).ok()?;
            blit_emote_to_cairo(&cr, img, f64::from(spread), f64::from(spread), box_w, box_h)?;
        }
        surface.flush();
        let stride = usize::try_from(surface.stride()).ok()?;
        let row = 4 * usize::try_from(w).ok()?;
        let hu = usize::try_from(h).ok()?;
        let wu = usize::try_from(w).ok()?;
        let data = surface.data().ok()?;
        let mut layer = Vec::with_capacity(row * hu);
        for src in data.chunks(stride).take(hu) {
            layer.extend_from_slice(&src[..row]);
        }
        // `encode(+spread, spread) == 0`: everywhere outside, zero black outline.
        let sdf = vec![encode(spread as f32, spread as f32); wu * hu];
        Some(SdfEntry {
            sdf,
            w,
            h,
            spread: spread as f32,
            k_s,
            box_x: f64::from(spread),
            box_y: f64::from(spread),
            box_w,
            box_h,
            emoji: Some(layer),
        })
    }

    fn generate_text_and_inline(
        &mut self,
        p: &Placed,
        override_text: &str,
        inline_emotes: &[ResolvedInlineEmote],
        cfg: &LayoutConfig,
        k_s: f64,
    ) -> Option<SdfEntry> {
        let layout = &self.layout;
        let inline_mid = if inline_emotes.is_empty() {
            layout.set_attributes(None);
            let mut tp = p.clone();
            tp.text = override_text.to_owned();
            set_comment(layout, &tp, cfg, k_s);
            0
        } else {
            apply_inline_layout(layout, override_text, inline_emotes, p.fs, k_s, cfg.bold)
        };
        let ((min_x, min_y, max_x, max_y), (lx, ly, lw, lh)) = extents(layout);
        let spread = spread(cfg, k_s);
        let (x0, y0) = (min_x.floor() as i32, min_y.floor() as i32);
        let w = max_x.ceil() as i32 - x0 + 2 * spread;
        let h = max_y.ceil() as i32 - y0 + 2 * spread;
        if w <= 0 || h <= 0 || w > MAX_SIDE || h > MAX_SIDE {
            return None;
        }
        // Layout origin inside the texture: whole texels.
        let ox = f64::from(spread - x0);
        let oy = f64::from(spread - y0);
        let (wu, hu) = (usize::try_from(w).ok()?, usize::try_from(h).ok()?);

        let mut surface = cairo::ImageSurface::create(cairo::Format::A8, w, h).ok()?;
        let mut color_runs = Vec::new();
        {
            let cr = cairo::Context::new(&surface).ok()?;
            pangocairo::functions::update_layout(&cr, layout);
            let runs: Vec<(Run, bool)> = runs(layout, ox, oy)
                .into_iter()
                .map(|r| {
                    let color = is_color_font(&r.font);
                    (r, color)
                })
                .collect();
            if runs.iter().any(|&(_, color)| color) || !inline_emotes.is_empty() {
                for (mut r, color) in runs {
                    if color {
                        color_runs.push(r);
                    } else if r
                        .glyphs
                        .glyph_info()
                        .iter()
                        .any(|g| g.glyph() != pango::GLYPH_EMPTY)
                    {
                        cr.move_to(r.x, r.y);
                        pangocairo::functions::glyph_string_path(&cr, &r.font, &mut r.glyphs);
                    }
                }
            } else {
                cr.move_to(ox, oy);
                pangocairo::functions::layout_path(&cr, layout);
            }
            cr.fill().ok()?;
        }
        surface.flush();
        let stride = usize::try_from(surface.stride()).ok()?;
        let mut cov = vec![0u8; wu * hu];
        {
            let data = surface.data().ok()?;
            for (dst, src) in cov.chunks_exact_mut(wu).zip(data.chunks(stride)) {
                dst.copy_from_slice(&src[..wu]);
            }
        }

        let emoji = if color_runs.is_empty() && inline_emotes.is_empty() {
            None
        } else {
            let mut layer = if color_runs.is_empty() {
                vec![0u8; 4 * wu * hu]
            } else {
                let layer = draw_color_runs(layout, &mut color_runs, p.color, w, h)?;
                // Fold ONLY system color font emoji alpha into `cov` (`a + e*(1-a)`),
                // leaving inline Bilibili emotes at `cov = 0` so they get no black outline.
                for (c, px) in cov.iter_mut().zip(layer.as_chunks::<4>().0) {
                    let (a, e) = (u32::from(*c), u32::from(px[3]));
                    *c = (a + (e * (255 - a) + 127) / 255).min(255) as u8;
                }
                layer
            };
            if !inline_emotes.is_empty() {
                paint_inline_emotes_into_layer(
                    layout,
                    inline_emotes,
                    ox,
                    oy,
                    inline_mid,
                    w,
                    h,
                    &mut layer,
                )?;
            }
            Some(layer)
        };

        let sdf = coverage_to_sdf(&cov, wu, hu, spread as f32, &mut self.scratch);
        Some(SdfEntry {
            sdf,
            w,
            h,
            spread: spread as f32,
            k_s,
            box_x: ox + lx,
            box_y: oy + ly,
            box_w: lw,
            box_h: lh,
            emoji,
        })
    }

    /// The generator's layout (tests and benchmarks).
    #[cfg(test)]
    pub(crate) fn layout(&self) -> &pango::Layout {
        &self.layout
    }
}

/// All glyph runs of `layout` with their pen origins (baseline), the
/// layout origin at `(ox, oy)`.
fn runs(layout: &pango::Layout, ox: f64, oy: f64) -> Vec<Run> {
    let s = f64::from(pango::SCALE);
    let mut out = Vec::new();
    let mut iter = layout.iter();
    loop {
        if let Some(run) = iter.run_readonly() {
            let (_, logical) = iter.run_extents();
            let baseline = iter.baseline();
            out.push(Run {
                font: run.item().analysis().font(),
                glyphs: run.glyph_string(),
                x: ox + f64::from(logical.x()) / s,
                y: oy + f64::from(baseline) / s,
            });
        }
        if !iter.next_run() {
            break;
        }
    }
    out
}

/// The colour runs drawn as they are into a premultiplied ARGB32 layer
/// (`4 * w` bytes per row). `color` (0xRRGGBB) is the foreground for
/// glyph layers that use it (COLR palette index 0xFFFF).
fn draw_color_runs(
    layout: &pango::Layout,
    runs: &mut [Run],
    color: u32,
    w: i32,
    h: i32,
) -> Option<Vec<u8>> {
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    {
        let cr = cairo::Context::new(&surface).ok()?;
        pangocairo::functions::update_layout(&cr, layout);
        let c = |shift: u32| f64::from((color >> shift) & 0xff) / 255.0;
        cr.set_source_rgb(c(16), c(8), c(0));
        for r in runs.iter_mut() {
            cr.move_to(r.x, r.y);
            pangocairo::functions::show_glyph_string(&cr, &r.font, &mut r.glyphs);
        }
    }
    surface.flush();
    let stride = usize::try_from(surface.stride()).ok()?;
    let row = 4 * usize::try_from(w).ok()?;
    let data = surface.data().ok()?;
    let mut out = Vec::with_capacity(row * usize::try_from(h).ok()?);
    for src in data.chunks(stride).take(usize::try_from(h).ok()?) {
        out.extend_from_slice(&src[..row]);
    }
    Some(out)
}

#[allow(clippy::too_many_arguments)]
fn paint_inline_emotes_into_layer(
    layout: &pango::Layout,
    emotes: &[ResolvedInlineEmote],
    ox: f64,
    oy: f64,
    mid: i32,
    w: i32,
    h: i32,
    layer: &mut [u8],
) -> Option<()> {
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    let stride = usize::try_from(surface.stride()).ok()?;
    let row = 4 * usize::try_from(w).ok()?;
    let hu = usize::try_from(h).ok()?;
    {
        let mut data = surface.data().ok()?;
        for (dst, src) in data
            .chunks_mut(stride)
            .zip(layer.chunks_exact(row))
            .take(hu)
        {
            dst[..row].copy_from_slice(src);
        }
    }
    surface.mark_dirty();
    {
        let cr = cairo::Context::new(&surface).ok()?;
        let s = f64::from(pango::SCALE);
        let baseline = f64::from(layout.baseline()) / s;
        for em in emotes {
            let pos = layout.index_to_pos(em.byte);
            let x = ox + f64::from(pos.x().min(pos.x() + pos.width())) / s;
            let y = oy + baseline + (f64::from(mid) / s) - em.h_px * 0.5;
            blit_emote_to_cairo(&cr, &em.img, x, y, em.w_px, em.h_px);
        }
    }
    surface.flush();
    let data = surface.data().ok()?;
    for (dst, src) in layer
        .chunks_exact_mut(row)
        .zip(data.chunks(stride))
        .take(hu)
    {
        dst.copy_from_slice(&src[..row]);
    }
    Some(())
}

/// CPU reference of the distance-field shader ([`ShadeParams`], opacity
/// `opacity`) for tests and the GPU readback test: draws `e` into an
/// `out_w * out_h`
/// premultiplied ARGB32 image (BGRA bytes, stride `4 * out_w`) with the
/// texture's top-left corner at `(tex_x, tex_y)` output pixels. Bilinear
/// sampling with clamp-to-edge at texel centres, like `GL_LINEAR`.
#[cfg(test)]
pub(crate) fn shade(
    e: &SdfEntry,
    sp: &ShadeParams,
    opacity: f64,
    out_w: usize,
    out_h: usize,
    tex_x: f64,
    tex_y: f64,
) -> Vec<u8> {
    shade_with(e, sp, opacity, out_w, out_h, tex_x, tex_y, &TAPS, TAP_RAMP)
}

/// Sample offsets inside a pixel (pixels from its centre) where an edge
/// is near: a 4 x 4 grid, 1/4 px apart.
#[cfg(test)]
const TAPS: [(f64, f64); 16] = {
    let mut t = [(0.0, 0.0); 16];
    let mut i = 0;
    while i < 16 {
        t[i] = (((i % 4) as f64 - 1.5) / 4.0, ((i / 4) as f64 - 1.5) / 4.0);
        i += 1;
    }
    t
};
/// Ramp steepening of each tap (to the grid spacing).
#[cfg(test)]
const TAP_RAMP: f64 = 4.0;

/// [`shade`] with sample offsets `taps` (none: one sample at the centre),
/// each tap's ramp `tap_ramp` times steeper; the pixel takes the mean
/// coverage. Pixels whose centre is further than the taps' reach plus a
/// tap ramp from every edge take the centre sample alone.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn shade_with(
    e: &SdfEntry,
    sp: &ShadeParams,
    opacity: f64,
    out_w: usize,
    out_h: usize,
    tex_x: f64,
    tex_y: f64,
    taps: &[(f64, f64)],
    tap_ramp: f64,
) -> Vec<u8> {
    let (w, h) = (e.w as usize, e.h as usize);
    let dist =
        |u: f64, v: f64| -> f64 { bilinear(w, h, u, v, |i| f64::from(decode(e.sdf[i], e.spread))) };
    let col = |shift: u32| f64::from((sp.color >> shift) & 0xff) / 255.0;
    let (cr, cg, cb) = (col(16), col(8), col(0));
    let q = |v: f64| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    let mut out = vec![0u8; 4 * out_w * out_h];
    let ramp = 0.5 / (f64::from(e.spread) * sp.f - sp.outline_px).clamp(0.001, 0.5);
    // (fill, under) at texel coordinates (u, v) with ramp r, plus the
    // distances (px) to the nearest edge of each.
    let cover = |u: f64, v: f64, r: f64| -> (f64, f64, f64) {
        let dp = dist(u, v) * sp.f;
        let fill = (0.5 - dp * r).clamp(0.0, 1.0);
        let (under, edge) = if sp.outline_px > 0.0 {
            let du = dp - sp.outline_px;
            ((0.5 - du * r).clamp(0.0, 1.0), dp.abs().min(du.abs()))
        } else if sp.shadow_tex > 0.0 {
            let ds = dist(u - sp.shadow_tex, v - sp.shadow_tex) * sp.f;
            ((0.5 - ds * r).clamp(0.0, 1.0), dp.abs().min(ds.abs()))
        } else {
            (0.0, dp.abs())
        };
        (fill, under, edge)
    };
    // A tap's distance differs from the centre's by at most |ox| + |oy|.
    let reach = taps
        .iter()
        .map(|&(ox, oy)| ox.abs() + oy.abs())
        .fold(0.0, f64::max);
    let band = reach + 0.5 / (ramp * tap_ramp);
    for y in 0..out_h {
        for x in 0..out_w {
            let u = (x as f64 + 0.5 - tex_x) / sp.f;
            let v = (y as f64 + 0.5 - tex_y) / sp.f;
            let (mut fill, under, edge) = cover(u, v, ramp);
            let mut cov = fill + (1.0 - fill) * under;
            if !taps.is_empty() && edge < band {
                (fill, cov) = (0.0, 0.0);
                for &(ox, oy) in taps {
                    let (tf, tu, _) = cover(u + ox / sp.f, v + oy / sp.f, ramp * tap_ramp);
                    fill += tf;
                    cov += tf + (1.0 - tf) * tu;
                }
                let n = taps.len() as f64;
                (fill, cov) = (fill / n, cov / n);
            }
            let em = |ch: usize| -> f64 {
                e.emoji.as_ref().map_or(0.0, |l| {
                    bilinear(w, h, u, v, |i| f64::from(l[4 * i + ch]) / 255.0)
                })
            };
            let (eb, eg, er, ea) = (em(0), em(1), em(2), em(3));
            let text = (fill - ea).max(0.0);
            let a = cov.max(ea) * opacity;
            let i = 4 * (y * out_w + x);
            out[i] = q((cb * text + eb) * opacity);
            out[i + 1] = q((cg * text + eg) * opacity);
            out[i + 2] = q((cr * text + er) * opacity);
            out[i + 3] = q(a);
        }
    }
    out
}

/// Bilinear sample at texel coordinates `(u, v)` (texel centres at
/// `+0.5`), clamp-to-edge; `at(i)` reads texel `i = y * w + x`.
#[cfg(test)]
fn bilinear(w: usize, h: usize, u: f64, v: f64, at: impl Fn(usize) -> f64) -> f64 {
    let (x, y) = (u - 0.5, v - 0.5);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let g = |xi: f64, yi: f64| {
        let xi = xi.clamp(0.0, (w - 1) as f64) as usize;
        let yi = yi.clamp(0.0, (h - 1) as f64) as usize;
        at(yi * w + xi)
    };
    let top = g(x0, y0) * (1.0 - fx) + g(x0 + 1.0, y0) * fx;
    let bottom = g(x0, y0 + 1.0) * (1.0 - fx) + g(x0 + 1.0, y0 + 1.0) * fx;
    top * (1.0 - fy) + bottom * fy
}

#[cfg(test)]
mod tests {
    use super::*;
    use danmaku::{BorderStyle, Kind};
    use std::time::Instant;

    use crate::widgets::danmaku_overlay::tests::bench_comments;
    use crate::widgets::danmaku_overlay::{Raster, RasterStages, rasterize, subpixel_split};

    /// Fullscreen 16:9 on a 1440p output.
    const K_S: f64 = 1440.0 / 1080.0;

    fn comment(text: &str, color: u32) -> Placed {
        Placed {
            id: 1,
            time_ms: 0,
            kind: Kind::Scroll,
            color,
            fs: 36.0,
            text: text.into(),
            y: 0.0,
            width: 100.0,
            duration_ms: 6000,
            own: false,
            rich: None,
        }
    }

    fn cfg_with(border: BorderStyle, opacity: f64) -> LayoutConfig {
        LayoutConfig {
            border,
            opacity,
            ..LayoutConfig::default()
        }
    }

    /// Unhinted cairo raster of `p` at `k`, the current rasterizer's
    /// drawing (shadow / round-join outline, fill, group times opacity) at
    /// 1x: premultiplied ARGB32 (stride `4 * w`), size, text box origin.
    struct Reference {
        data: Vec<u8>,
        w: usize,
        h: usize,
        box_x: f64,
        box_y: f64,
    }

    fn reference(layout: &pango::Layout, p: &Placed, cfg: &LayoutConfig, k: f64) -> Reference {
        reference_at(layout, p, cfg, k, 0.0)
    }

    /// [`reference`] with the drawing shifted right by `dx` pixels inside
    /// the same bitmap (box origin included).
    fn reference_at(
        layout: &pango::Layout,
        p: &Placed,
        cfg: &LayoutConfig,
        k: f64,
        dx: f64,
    ) -> Reference {
        let (outline, shadow) = danmaku::ass::border_values(cfg);
        let (outline, shadow) = (outline * k, shadow * k);
        set_comment(layout, p, cfg, k);
        let ((min_x, min_y, max_x, max_y), (lx, ly, _, _)) = extents(layout);
        let pad = (outline.ceil() + shadow.ceil()) as i32 + 2;
        let (x0, y0) = (min_x.floor() as i32, min_y.floor() as i32);
        let w = max_x.ceil() as i32 - x0 + 2 * pad;
        let h = max_y.ceil() as i32 - y0 + 2 * pad;
        let ox = f64::from(pad - x0) + dx;
        let oy = f64::from(pad - y0);
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).unwrap();
        {
            let cr = cairo::Context::new(&surface).unwrap();
            pangocairo::functions::update_layout(&cr, layout);
            cr.move_to(ox, oy);
            pangocairo::functions::layout_path(&cr, layout);
            let path = cr.copy_path().unwrap();
            cr.new_path();
            let c = |shift: u32| f64::from((p.color >> shift) & 0xff) / 255.0;
            cr.push_group();
            if shadow > 0.0 {
                cr.save().unwrap();
                cr.translate(shadow, shadow);
                cr.append_path(&path);
                cr.set_source_rgb(0.0, 0.0, 0.0);
                cr.fill().unwrap();
                cr.restore().unwrap();
            }
            if outline > 0.0 {
                cr.append_path(&path);
                cr.set_source_rgb(0.0, 0.0, 0.0);
                cr.set_line_width(2.0 * outline);
                cr.set_line_join(cairo::LineJoin::Round);
                cr.stroke().unwrap();
            }
            cr.append_path(&path);
            cr.set_source_rgb(c(16), c(8), c(0));
            cr.fill().unwrap();
            cr.pop_group_to_source().unwrap();
            cr.paint_with_alpha(cfg.opacity).unwrap();
        }
        surface.flush();
        let stride = surface.stride() as usize;
        let (wu, hu) = (w as usize, h as usize);
        let src = surface.data().unwrap();
        let mut data = Vec::with_capacity(4 * wu * hu);
        for row in src.chunks(stride).take(hu) {
            data.extend_from_slice(&row[..4 * wu]);
        }
        Reference {
            data,
            w: wu,
            h: hu,
            box_x: ox + lx,
            box_y: oy + ly,
        }
    }

    /// Draws `e` into the frame of `r` (text boxes aligned, as `place()`
    /// aligns them) at `k_t` and returns the mean |alpha difference|.
    fn alpha_diff(e: &SdfEntry, r: &Reference, p: &Placed, cfg: &LayoutConfig, k_t: f64) -> f64 {
        let sp = shade_params(p, cfg, e.k_s, k_t);
        let tex_x = r.box_x - e.box_x * sp.f;
        let tex_y = r.box_y - e.box_y * sp.f;
        let out = shade(e, &sp, frame_opacity(cfg), r.w, r.h, tex_x, tex_y);
        let sum: u64 = out
            .as_chunks::<4>()
            .0
            .iter()
            .zip(r.data.as_chunks::<4>().0)
            .map(|(a, b)| u64::from(a[3].abs_diff(b[3])))
            .sum();
        sum as f64 / (r.w * r.h) as f64
    }

    /// Share of pixels whose alpha is off by more than 24/255 when `e` is
    /// drawn into the frame of `r` at `k_t`: ragged outline edges show up
    /// here while the mean stays small.
    fn stray_pixels(
        e: &SdfEntry,
        r: &Reference,
        p: &Placed,
        cfg: &LayoutConfig,
        k_t: f64,
    ) -> (usize, usize) {
        let sp = shade_params(p, cfg, e.k_s, k_t);
        let tex_x = r.box_x - e.box_x * sp.f;
        let tex_y = r.box_y - e.box_y * sp.f;
        let out = shade(e, &sp, frame_opacity(cfg), r.w, r.h, tex_x, tex_y);
        let stray = out
            .as_chunks::<4>()
            .0
            .iter()
            .zip(r.data.as_chunks::<4>().0)
            .filter(|(a, b)| a[3].abs_diff(b[3]) > 24)
            .count();
        (stray, r.w * r.h)
    }

    #[test]
    fn outline_edges_follow_the_exact_raster() {
        // The outline sits 1-5 texels off the glyph edge, where an
        // imprecise field shows as ragged edges (few pixels far off).
        let mut generator = SdfGen::new().unwrap();
        let reference_layout = unhinted_layout().unwrap();
        let items = bench_comments(60);
        for (border, opacity) in [(BorderStyle::Outline, 0.75), (BorderStyle::Heavy, 1.0)] {
            let cfg = cfg_with(border, opacity);
            for k_t in [K_S, 720.0 / 1080.0, 360.0 / 1080.0] {
                let (mut stray, mut n) = (0, 0);
                for p in &items {
                    let e = generator.generate(p, &cfg, K_S).unwrap();
                    let r = reference(&reference_layout, p, &cfg, k_t);
                    let (s, t) = stray_pixels(&e, &r, p, &cfg, k_t);
                    stray += s;
                    n += t;
                }
                let pct = 100.0 * stray as f64 / n as f64;
                println!("{border:?} k_t {k_t:.3}: {pct:.3}% of pixels off by > 24/255");
                // Coverage-only seed offsets (TinySDF style) were at
                // 3.6-6.5 % here.
                let bound = if k_t < 0.5 { 3.5 } else { 2.0 };
                assert!(pct <= bound, "{border:?} k_t {k_t}: {pct:.3}%");
            }
        }
    }

    #[test]
    fn spread_follows_border_style_and_scale() {
        let at = |border, base_fs| {
            let cfg = LayoutConfig {
                border,
                base_fs,
                ..LayoutConfig::default()
            };
            spread(&cfg, K_S)
        };
        assert_eq!(at(BorderStyle::Outline, 36.0), 5);
        assert_eq!(at(BorderStyle::Heavy, 36.0), 7);
        assert_eq!(at(BorderStyle::Shadow, 36.0), 5);
        // Font size 160 %: heavy outline 2 * 2.304 PlayRes px.
        assert_eq!(at(BorderStyle::Heavy, 57.6), 10);
        // Small base sizes keep the 1 PlayRes px minimum border.
        assert_eq!(at(BorderStyle::Outline, 10.0), 5);
    }

    #[test]
    fn k_s_is_the_largest_fullscreen_picture_height() {
        let outs = [(2560.0, 1440.0), (2560.0, 1600.0)];
        let k = |dar| k_s(outs, dar, 1080.0).unwrap();
        assert!((k(Some(16.0 / 9.0)) - 1440.0 / 1080.0).abs() < 1e-12);
        // 4:3 is height-bound on both: 1600 wins.
        assert!((k(Some(4.0 / 3.0)) - 1600.0 / 1080.0).abs() < 1e-12);
        // Ultra-wide is width-bound.
        assert!((k(Some(2.4)) - (2560.0 / 2.4) / 1080.0).abs() < 1e-12);
        // Unknown aspect fills the output.
        assert!((k(None) - 1600.0 / 1080.0).abs() < 1e-12);
        assert!((k(Some(0.0)) - 1600.0 / 1080.0).abs() < 1e-12);
        assert_eq!(k_s([(0.0, 0.0)], None, 1080.0), None);
        assert_eq!(k_s(outs, None, 0.0), None);
    }

    #[test]
    fn r8_encoding_round_trips_within_half_a_step() {
        for spread in [4.0f32, 6.0, 9.0] {
            let step = 2.0 * spread / 255.0;
            let mut d = -spread;
            while d <= spread {
                let back = decode(encode(d, spread), spread);
                assert!((back - d).abs() <= step / 2.0 + 1e-5, "{spread} {d} {back}");
                d += 0.01;
            }
            // Outside the range clamps; the sign is kept (inside > 127).
            assert_eq!(encode(spread * 3.0, spread), 0);
            assert_eq!(encode(-spread * 3.0, spread), 255);
            assert!(encode(-0.1, spread) > 127 && encode(0.1, spread) < 128);
        }
    }

    #[test]
    fn nearest_covered_texel_is_exact() {
        // Random binary coverage: every texel outside gets the centre
        // distance to a nearest covered texel (brute force), minus that
        // texel's half extent along the direction (`edge_df` at a = 1).
        let (w, h) = (23usize, 17usize);
        let mut seed = 7u64;
        let cov: Vec<u8> = (0..w * h)
            .map(|_| {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                if (seed >> 60) == 0 { 255 } else { 0 }
            })
            .collect();
        let seeds: Vec<(f32, f32)> = (0..w * h)
            .filter(|&i| cov[i] == 255)
            .map(|i| ((i % w) as f32, (i / w) as f32))
            .collect();
        assert!(!seeds.is_empty());
        let mut s = Scratch {
            img: cov.iter().map(|&c| f32::from(c) / 255.0).collect(),
            ..Scratch::default()
        };
        edge_normals(&mut s, w, h);
        let mut out = Vec::new();
        side_distance(&mut s, false, w, h, &mut out);
        for y in 0..h {
            for x in 0..w {
                let i = y * w + x;
                if cov[i] == 255 {
                    assert_eq!(out[i], 0.0);
                    continue;
                }
                let (px, py) = (x as f32, y as f32);
                let dist = |&(sx, sy): &(f32, f32)| ((px - sx).powi(2) + (py - sy).powi(2)).sqrt();
                let best = seeds.iter().map(dist).fold(f32::MAX, f32::min);
                let ok = seeds.iter().filter(|q| dist(q) - best < 1e-4).any(|q| {
                    let di = dist(q);
                    let want = di - 0.5 * ((px - q.0).abs() + (py - q.1).abs()) / di;
                    (out[i] - want).abs() < 1e-4
                });
                assert!(ok, "({x}, {y}): {} (nearest at {best})", out[i]);
            }
        }
    }

    #[test]
    fn field_of_a_disc_is_subtexel_accurate() {
        // Anti-aliased disc (16x16 supersampled coverage): within the band
        // the field matches |p - c| - r to a fraction of a texel, the
        // property the outline offset relies on.
        let (w, h) = (48usize, 48usize);
        let (cx, cy, r) = (23.37f32, 24.81f32, 13.3f32);
        let cov: Vec<u8> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                let mut inside = 0u32;
                for sy in 0..16 {
                    for sx in 0..16 {
                        let px = x + (sx as f32 + 0.5) / 16.0 - cx;
                        let py = y + (sy as f32 + 0.5) / 16.0 - cy;
                        inside += u32::from(px * px + py * py <= r * r);
                    }
                }
                ((inside * 255 + 128) / 256) as u8
            })
            .collect();
        let spread = 8.0;
        let sdf = coverage_to_sdf(&cov, w, h, spread, &mut Scratch::default());
        let (mut worst, mut sum, mut n) = (0.0f32, 0.0f32, 0);
        for y in 0..h {
            for x in 0..w {
                let (px, py) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                let exact = (px * px + py * py).sqrt() - r;
                if exact.abs() > 5.0 {
                    continue;
                }
                let err = (decode(sdf[y * w + x], spread) - exact).abs();
                worst = worst.max(err);
                sum += err;
                n += 1;
            }
        }
        println!(
            "disc: mean error {:.3}, max {worst:.3} texels",
            sum / n as f32
        );
        assert!(sum / n as f32 <= 0.06, "mean error {}", sum / n as f32);
        assert!(worst <= 0.5, "max error {worst}");
    }

    #[test]
    fn sdf_matches_unhinted_cairo_at_generation_scale() {
        let mut generator = SdfGen::new().unwrap();
        let reference_layout = unhinted_layout().unwrap();
        let items = bench_comments(40);
        for (border, opacity) in [
            (BorderStyle::Outline, 0.75),
            (BorderStyle::Heavy, 1.0),
            (BorderStyle::Shadow, 0.75),
        ] {
            let cfg = cfg_with(border, opacity);
            let mut diffs: Vec<f64> = items
                .iter()
                .map(|p| {
                    let e = generator.generate(p, &cfg, K_S).unwrap();
                    assert!(e.emoji.is_none(), "{:?}", p.text);
                    let r = reference(&reference_layout, p, &cfg, K_S);
                    alpha_diff(&e, &r, p, &cfg, K_S)
                })
                .collect();
            let mean = diffs.iter().sum::<f64>() / diffs.len() as f64;
            diffs.sort_by(f64::total_cmp);
            let max = diffs[diffs.len() - 1];
            println!("{border:?}: mean {mean:.2}/255, worst comment {max:.2}/255");
            assert!(mean <= 4.0, "{border:?} mean alpha diff {mean:.2}/255");
        }
    }

    #[test]
    fn sdf_tracks_cairo_when_shrunk() {
        // Drawn smaller than generated (f = 0.75, 0.5): still close to the
        // unhinted cairo raster at that scale.
        let mut generator = SdfGen::new().unwrap();
        let reference_layout = unhinted_layout().unwrap();
        let cfg = cfg_with(BorderStyle::Outline, 0.75);
        for k_t in [1.0, K_S / 2.0] {
            let diffs: Vec<f64> = bench_comments(20)
                .iter()
                .map(|p| {
                    let e = generator.generate(p, &cfg, K_S).unwrap();
                    let r = reference(&reference_layout, p, &cfg, k_t);
                    alpha_diff(&e, &r, p, &cfg, k_t)
                })
                .collect();
            let mean = diffs.iter().sum::<f64>() / diffs.len() as f64;
            println!("k_t {k_t:.3}: mean {mean:.2}/255");
            assert!(mean <= 6.0, "k_t {k_t}: mean alpha diff {mean:.2}/255");
        }
    }

    #[test]
    fn entry_geometry_and_opacity() {
        let mut generator = SdfGen::new().unwrap();
        let cfg = LayoutConfig::default();
        let p = comment("弹幕测试", 0xffffff);
        let e = generator.generate(&p, &cfg, K_S).unwrap();
        assert_eq!(e.sdf.len(), (e.w * e.h) as usize);
        assert_eq!(e.spread, spread(&cfg, K_S) as f32);
        // The text box keeps a spread margin to every edge.
        let s = f64::from(e.spread);
        assert!(e.box_x >= s - 1.0 && e.box_y >= s - 1.0);
        assert!(e.box_x + e.box_w <= f64::from(e.w) - s + 1.0);
        assert!(e.box_y + e.box_h <= f64::from(e.h) - s + 1.0);
        // Box height ~ font size at k_s (line height a bit larger).
        assert!(e.box_h > p.fs * K_S && e.box_h < 2.0 * p.fs * K_S);
        // Edges are far outside; the texture holds an inside.
        assert_eq!(e.sdf[0], 0);
        assert!(e.sdf.iter().any(|&b| b > 160));
        // Opacity is not in the texture.
        let half = generator
            .generate(&p, &cfg_with(BorderStyle::Outline, 0.3), K_S)
            .unwrap();
        assert_eq!(half.sdf, e.sdf);
        // Unhinted shapes scale linearly: the box scales with k_s.
        let big = generator.generate(&p, &cfg, 2.0 * K_S).unwrap();
        assert!(
            (big.box_w / e.box_w - 2.0).abs() < 0.02,
            "{} {}",
            big.box_w,
            e.box_w
        );
    }

    /// Whether a colour emoji font is installed (tests skip otherwise).
    fn has_color_emoji(layout: &pango::Layout) -> bool {
        set_comment(
            layout,
            &comment("😂", 0xffffff),
            &LayoutConfig::default(),
            1.0,
        );
        runs(layout, 0.0, 0.0)
            .iter()
            .any(|r| is_color_font(&r.font))
    }

    /// Alpha of the emoji layer and of the shaded result at f = 1.
    fn shaded(e: &SdfEntry, p: &Placed, cfg: &LayoutConfig) -> Vec<u8> {
        let sp = shade_params(p, cfg, e.k_s, e.k_s);
        shade(
            e,
            &sp,
            frame_opacity(cfg),
            e.w as usize,
            e.h as usize,
            0.0,
            0.0,
        )
    }

    #[test]
    fn plain_text_has_no_emoji_layer() {
        let mut generator = SdfGen::new().unwrap();
        let cfg = LayoutConfig::default();
        // Symbols with outline glyphs in text fonts stay in the field.
        for text in ["弹幕测试", "awsl 2333", "❤☺"] {
            let e = generator
                .generate(&comment(text, 0xffffff), &cfg, K_S)
                .unwrap();
            if text == "❤☺" && e.emoji.is_some() {
                // Some systems map these to the emoji font; not an error.
                continue;
            }
            assert!(e.emoji.is_none(), "{text}");
        }
    }

    #[test]
    fn color_emoji_keeps_its_colours_inside_an_outline() {
        let mut generator = SdfGen::new().unwrap();
        if !has_color_emoji(generator.layout()) {
            eprintln!("no colour emoji font installed; skipping");
            return;
        }
        let cfg = cfg_with(BorderStyle::Outline, 1.0);
        let white = comment("草😂", 0xffffff);
        let red = comment("草😂", 0xff0000);
        let ew = generator.generate(&white, &cfg, K_S).unwrap();
        let er = generator.generate(&red, &cfg, K_S).unwrap();
        let layer = ew.emoji.as_ref().expect("emoji layer");
        assert_eq!(layer.len(), 4 * (ew.w * ew.h) as usize);
        // Real colours (not a gray silhouette).
        assert!(
            layer
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[3] > 200 && (px[0] != px[1] || px[1] != px[2])),
            "emoji layer is not coloured"
        );
        let (w, h) = (ew.w as usize, ew.h as usize);
        let sw = shaded(&ew, &white, &cfg);
        let sr = shaded(&er, &red, &cfg);
        // Not tinted: fully opaque emoji pixels look the same for any
        // comment colour (the colour weight `fill - e` is 0 there; at
        // alpha 250 up to 5/255 of the comment colour may show).
        let mut opaque = 0;
        for i in 0..w * h {
            if layer[4 * i + 3] == 255 {
                opaque += 1;
                for ch in 0..4 {
                    let d = sw[4 * i + ch].abs_diff(sr[4 * i + ch]);
                    assert!(d <= 2, "pixel {i} ch {ch}: {d}");
                }
            }
        }
        assert!(opaque > 100, "{opaque} opaque emoji pixels");
        // The outline encloses the emoji: right of its rightmost opaque
        // column (the emoji is last), on its middle row, is opaque black.
        let rows: Vec<usize> = (0..h)
            .filter(|&y| (0..w).any(|x| layer[4 * (y * w + x) + 3] > 0))
            .collect();
        let mid = rows[rows.len() / 2];
        let right = (0..w)
            .rev()
            .find(|&x| layer[4 * (mid * w + x) + 3] >= 128)
            .unwrap();
        // First column past the emoji's anti-aliased edge, and the rest of
        // the outline width after it.
        let clear = (right..w)
            .find(|&x| layer[4 * (mid * w + x) + 3] == 0)
            .unwrap();
        let outline_px = danmaku::ass::border_values(&cfg).0 * K_S;
        for x in clear..clear + outline_px.floor() as usize {
            let px = &sw[4 * (mid * w + x)..][..4];
            assert!(px[3] >= 200, "outline alpha {} at x {x}", px[3]);
            assert!(
                px[..3].iter().all(|&c| c <= 8),
                "outline colour {px:?} at x {x}"
            );
        }
        // The emoji alpha is part of the coverage: the field is inside
        // where the emoji is opaque.
        let i = mid * w + right - 2;
        assert!(layer[4 * i + 3] >= 250 && ew.sdf[i] > 127);
    }

    /// Smallest realistic picture: 480 device px wide (16:9, 270 tall), so
    /// `k_t = 0.25` against the 1440p fullscreen `k_s`.
    const F_MIN: f64 = (270.0 / 1080.0) / K_S;

    #[test]
    fn sdf_at_the_smallest_picture() {
        // f = 0.1875: each pixel spans 5.3 texels and the shader takes one
        // bilinear sample, so thin strokes are thresholded from a sparse
        // sample of the field. Compared with the unhinted cairo raster at
        // that size (36 px comments drop to 9 px): whole-image mean, and
        // the alpha mass ratio (strokes dropping out lower it, a halo from
        // a too short spread raises it).
        let mut generator = SdfGen::new().unwrap();
        let reference_layout = unhinted_layout().unwrap();
        let cfg = cfg_with(BorderStyle::Outline, 1.0);
        let k_t = K_S * F_MIN;
        let (mut diffs, mut ink) = (Vec::new(), (0.0, 0.0));
        for p in bench_comments(20) {
            let e = generator.generate(&p, &cfg, K_S).unwrap();
            let r = reference(&reference_layout, &p, &cfg, k_t);
            diffs.push(alpha_diff(&e, &r, &p, &cfg, k_t));
            let sp = shade_params(&p, &cfg, e.k_s, k_t);
            let out = shade(
                &e,
                &sp,
                1.0,
                r.w,
                r.h,
                r.box_x - e.box_x * sp.f,
                r.box_y - e.box_y * sp.f,
            );
            let sum = |v: &[u8]| {
                v.as_chunks::<4>()
                    .0
                    .iter()
                    .map(|px| f64::from(px[3]))
                    .sum::<f64>()
            };
            ink.0 += sum(&out);
            ink.1 += sum(&r.data);
        }
        let mean = diffs.iter().sum::<f64>() / diffs.len() as f64;
        println!(
            "f {F_MIN:.4} (k_t {k_t:.3}): mean alpha diff {mean:.2}/255, alpha mass sdf/cairo {:.3}",
            ink.0 / ink.1
        );
        assert!(mean <= 6.0, "mean alpha diff {mean:.2}/255 at f {F_MIN}");
        assert!(
            (ink.0 / ink.1 - 1.0).abs() < 0.05,
            "alpha mass ratio {:.3}",
            ink.0 / ink.1
        );
    }

    /// GPU readback against the CPU reference [`shade`]: `cargo test
    /// --release -p bilinux -- --ignored dm_compose_sdf --nocapture` (needs
    /// an EGL device). Each entry is drawn alone at a fractional x into a
    /// target of its size at `f`; mean |alpha difference| over that region
    /// for f = 1, 0.5 and [`F_MIN`], over the three border styles (and a
    /// colour emoji comment when the font is installed), with the largest
    /// single-channel difference.
    #[test]
    #[ignore = "needs an EGL device (GPU)"]
    fn dm_compose_sdf_readback_matches_cpu_shade() {
        let mut comp = player::DmCompositor::new(1).expect("EGL");
        let mut generator = SdfGen::new().unwrap();
        let emoji = has_color_emoji(generator.layout());
        let mut items = bench_comments(12);
        if emoji {
            items.push(comment("草😂🇨🇳", 0xff6699));
        } else {
            eprintln!("no colour emoji font installed; emoji not covered");
        }
        for f in [1.0, 0.5, F_MIN] {
            for (border, opacity) in [
                (BorderStyle::Outline, 0.75),
                (BorderStyle::Heavy, 1.0),
                (BorderStyle::Shadow, 0.6),
            ] {
                let cfg = cfg_with(border, opacity);
                let (mut sum, mut n, mut worst) = (0.0, 0usize, 0u8);
                let mut mean_max = 0.0f64;
                for p in &items {
                    let e = generator.generate(p, &cfg, K_S).unwrap();
                    let sdf = comp.upload_r8(e.w, e.h, e.w as usize, &e.sdf).unwrap();
                    let layer = e
                        .emoji
                        .as_ref()
                        .map(|l| comp.upload(e.w, e.h, 4 * e.w as usize, l).unwrap());
                    let sp = shade_params(p, &cfg, e.k_s, K_S * f);
                    let (x, y) = (0.37, 0.0);
                    let ow = (f64::from(e.w) * sp.f + x).ceil() as u32 + 1;
                    let oh = (f64::from(e.h) * sp.f).ceil() as u32 + 1;
                    comp.target(0, ow, oh).unwrap();
                    let quad = player::DmQuad {
                        sdf,
                        emoji: layer,
                        x,
                        y,
                        f: sp.f,
                        spread: e.spread,
                        outline_px: sp.outline_px as f32,
                        shadow_tex: sp.shadow_tex as f32,
                        color: sp.color,
                        size: None,
                    };
                    let op = frame_opacity(&cfg);
                    comp.draw(0, &[quad], op as f32).unwrap();
                    let gpu = comp.read_back(0).unwrap();
                    let cpu = shade(&e, &sp, op, ow as usize, oh as usize, x, y);
                    let mut s = 0.0;
                    for (g, c) in gpu.as_chunks::<4>().0.iter().zip(cpu.as_chunks::<4>().0) {
                        s += f64::from(g[3].abs_diff(c[3]));
                        // RGBA readback against BGRA bytes.
                        for (gi, ci) in [(0, 2), (1, 1), (2, 0), (3, 3)] {
                            worst = worst.max(g[gi].abs_diff(c[ci]));
                        }
                    }
                    let px = (ow * oh) as usize;
                    mean_max = mean_max.max(s / px as f64);
                    sum += s;
                    n += px;
                    comp.delete(sdf);
                    if let Some(l) = layer {
                        comp.delete(l);
                    }
                }
                let mean = sum / n as f64;
                println!(
                    "f {f:.4} {border:?}: mean alpha diff {mean:.3}/255 (worst comment {mean_max:.3}), max channel diff {worst}"
                );
                assert!(mean <= 4.0, "f {f} {border:?}: {mean:.3}/255");
            }
        }
    }

    fn p50_p99(v: &mut [f64]) -> (f64, f64) {
        v.sort_by(f64::total_cmp);
        (v[v.len() / 2], v[v.len() * 99 / 100])
    }

    /// Generation cost against the current bitmap rasterizer. Run with
    /// `cargo test --release -p bilinux sdf_bench -- --ignored --nocapture`.
    #[test]
    #[ignore = "benchmark"]
    fn sdf_bench() {
        let items = bench_comments(200);
        let cfg = LayoutConfig::default();
        let font_map = pangocairo::FontMap::new();
        let hinted = pango::Layout::new(&font_map.create_context());
        let mut generator = SdfGen::new().unwrap();
        let rounds = 5;
        let time = |f: &mut dyn FnMut(&Placed)| {
            let mut scroll = Vec::new();
            let mut fixed = Vec::new();
            for round in 0..=rounds {
                for p in &items {
                    let t = Instant::now();
                    f(p);
                    let us = t.elapsed().as_secs_f64() * 1e6;
                    if round > 0 {
                        if p.kind == Kind::Scroll {
                            scroll.push(us);
                        } else {
                            fixed.push(us);
                        }
                    }
                }
            }
            (p50_p99(&mut scroll), p50_p99(&mut fixed))
        };
        for k in [0.9, K_S] {
            let ((s50, s99), (f50, f99)) = time(&mut |p| {
                let r = rasterize(&hinted, p, &cfg, k, &mut RasterStages::default());
                std::hint::black_box(r);
            });
            println!(
                "rasterize k={k:.3}: scroll p50 {s50:.0} p99 {s99:.0} µs | fixed p50 {f50:.0} p99 {f99:.0} µs"
            );
        }
        let ((s50, s99), (f50, f99)) = time(&mut |p| {
            std::hint::black_box(generator.generate(p, &cfg, K_S));
        });
        println!(
            "sdf k_s={K_S:.3}: scroll p50 {s50:.0} p99 {s99:.0} µs | fixed p50 {f50:.0} p99 {f99:.0} µs"
        );
        let emoji: Vec<Placed> = items
            .iter()
            .map(|p| Placed {
                text: format!("{}😂", p.text),
                ..p.clone()
            })
            .collect();
        let mut t = Vec::new();
        for round in 0..=rounds {
            for p in &emoji {
                let start = Instant::now();
                std::hint::black_box(generator.generate(p, &cfg, K_S));
                if round > 0 {
                    t.push(start.elapsed().as_secs_f64() * 1e6);
                }
            }
        }
        let (e50, e99) = p50_p99(&mut t);
        println!("sdf + emoji k_s={K_S:.3}: p50 {e50:.0} p99 {e99:.0} µs");
        let sizes: Vec<usize> = items
            .iter()
            .filter_map(|p| generator.generate(p, &cfg, K_S))
            .map(|e| e.sdf.len())
            .collect();
        println!(
            "R8 bytes: sum over {} = {} KB, max {} B",
            sizes.len(),
            sizes.iter().sum::<usize>() / 1024,
            sizes.iter().max().unwrap()
        );
    }

    /// RGB canvas for the old / new comparison dump.
    struct Canvas {
        w: usize,
        h: usize,
        rgb: Vec<u8>,
    }

    impl Canvas {
        fn new(w: usize, h: usize) -> Self {
            Self {
                w,
                h,
                rgb: vec![0; 3 * w * h],
            }
        }

        fn fill_rows(&mut self, y0: usize, y1: usize, c: u8) {
            let w = self.w;
            for y in y0..y1.min(self.h) {
                self.rgb[3 * y * w..3 * (y + 1) * w].fill(c);
            }
        }

        /// Composites premultiplied BGRA `src` (`sw` x `sh`, `stride` bytes
        /// per row) with its top-left corner at `(x, y)`.
        fn over(&mut self, src: &[u8], stride: usize, sw: usize, sh: usize, x: i64, y: i64) {
            for sy in 0..sh {
                let cy = y + sy as i64;
                if cy < 0 || cy >= self.h as i64 {
                    continue;
                }
                for sx in 0..sw {
                    let cx = x + sx as i64;
                    if cx < 0 || cx >= self.w as i64 {
                        continue;
                    }
                    let s = &src[sy * stride + 4 * sx..][..4];
                    let d = &mut self.rgb[3 * (cy as usize * self.w + cx as usize)..][..3];
                    let inv = 255 - u32::from(s[3]);
                    for (ch, si) in [(0, 2), (1, 1), (2, 0)] {
                        let v = u32::from(s[si]) + (u32::from(d[ch]) * inv + 127) / 255;
                        d[ch] = v.min(255) as u8;
                    }
                }
            }
        }

        /// `w` x `h` region at `(x, y)` scaled `z` times, nearest neighbour.
        fn zoom(&self, x: usize, y: usize, w: usize, h: usize, z: usize) -> Canvas {
            let mut out = Canvas::new(w * z, h * z);
            for oy in 0..h * z {
                for ox in 0..w * z {
                    let (sx, sy) = ((x + ox / z).min(self.w - 1), (y + oy / z).min(self.h - 1));
                    let s = 3 * (sy * self.w + sx);
                    let d = 3 * (oy * out.w + ox);
                    out.rgb[d..d + 3].copy_from_slice(&self.rgb[s..s + 3]);
                }
            }
            out
        }

        /// Side by side (`vertical == false`) or stacked, `gap` px of gray
        /// between the parts.
        fn cat(parts: &[&Canvas], gap: usize, vertical: bool) -> Canvas {
            let n = parts.len();
            let (w, h) = if vertical {
                let w = parts.iter().map(|c| c.w).max().unwrap();
                (w, parts.iter().map(|c| c.h).sum::<usize>() + gap * (n - 1))
            } else {
                let h = parts.iter().map(|c| c.h).max().unwrap();
                (parts.iter().map(|c| c.w).sum::<usize>() + gap * (n - 1), h)
            };
            let mut out = Canvas::new(w, h);
            out.rgb.fill(110);
            let mut at = 0;
            for c in parts {
                for y in 0..c.h {
                    let (dx, dy) = if vertical { (0, at + y) } else { (at, y) };
                    let d = 3 * (dy * w + dx);
                    out.rgb[d..d + 3 * c.w].copy_from_slice(&c.rgb[3 * y * c.w..3 * (y + 1) * c.w]);
                }
                at += if vertical { c.h } else { c.w } + gap;
            }
            out
        }

        /// Writes a PNG through ffmpeg (no PNG encoder in the deps).
        fn save_png(&self, path: &std::path::Path) {
            use std::io::Write;
            let mut ff = std::process::Command::new("ffmpeg")
                .args([
                    "-y",
                    "-loglevel",
                    "error",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "rgb24",
                ])
                .args(["-s", &format!("{}x{}", self.w, self.h), "-i", "-"])
                .arg(path)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .expect("ffmpeg");
            ff.stdin.take().unwrap().write_all(&self.rgb).unwrap();
            assert!(ff.wait().unwrap().success(), "ffmpeg {}", path.display());
        }
    }

    /// The old dm-compose drawing: hinted bitmap at `k_t`, the text box's
    /// x snapped to a quarter pixel (phase), y to the pixel.
    fn put_old(c: &mut Canvas, r: &Raster, x_box: f64, y_box: f64) {
        let (dx, phase) = subpixel_split(x_box, r.phases.len());
        c.over(
            &r.phases[phase],
            r.stride,
            r.w as usize,
            r.h as usize,
            dx as i64 - i64::from(r.box_x),
            y_box.round() as i64 - i64::from(r.box_y),
        );
    }

    /// The new drawing: distance field from `K_S` shaded at `k_t`, x
    /// continuous, the text box's top on the pixel grid.
    fn put_new(
        c: &mut Canvas,
        e: &SdfEntry,
        p: &Placed,
        cfg: &LayoutConfig,
        k_t: f64,
        x_box: f64,
        y_box: f64,
    ) {
        put_new_with(c, e, p, cfg, k_t, x_box, y_box, &TAPS, TAP_RAMP);
    }

    /// [`put_new`] through [`shade_with`].
    #[allow(clippy::too_many_arguments)]
    fn put_new_with(
        c: &mut Canvas,
        e: &SdfEntry,
        p: &Placed,
        cfg: &LayoutConfig,
        k_t: f64,
        x_box: f64,
        y_box: f64,
        taps: &[(f64, f64)],
        tap_ramp: f64,
    ) {
        let sp = shade_params(p, cfg, e.k_s, k_t);
        let tx = x_box - e.box_x * sp.f;
        let ty = y_box.round() - e.box_y * sp.f;
        let (ix, iy) = (tx.floor(), ty.floor());
        let ow = (f64::from(e.w) * sp.f).ceil() as usize + 2;
        let oh = (f64::from(e.h) * sp.f).ceil() as usize + 2;
        let out = shade_with(
            e,
            &sp,
            frame_opacity(cfg),
            ow,
            oh,
            tx - ix,
            ty - iy,
            taps,
            tap_ramp,
        );
        c.over(&out, 4 * ow, ow, oh, ix as i64, iy as i64);
    }

    /// [`put_new`] with `n` x `n` samples per pixel, each with a 1/n px
    /// edge ramp, averaged (area coverage of the thresholded shape).
    #[allow(clippy::too_many_arguments)]
    fn put_new_ss(
        c: &mut Canvas,
        e: &SdfEntry,
        p: &Placed,
        cfg: &LayoutConfig,
        k_t: f64,
        x_box: f64,
        y_box: f64,
        n: usize,
    ) {
        let sp = shade_params(p, cfg, e.k_s, k_t);
        let tx = x_box - e.box_x * sp.f;
        let ty = y_box.round() - e.box_y * sp.f;
        let (ix, iy) = (tx.floor(), ty.floor());
        let ow = (f64::from(e.w) * sp.f).ceil() as usize + 2;
        let oh = (f64::from(e.h) * sp.f).ceil() as usize + 2;
        let nf = n as f64;
        let hi = ShadeParams {
            f: sp.f * nf,
            outline_px: sp.outline_px * nf,
            ..sp
        };
        let big = shade(
            e,
            &hi,
            frame_opacity(cfg),
            ow * n,
            oh * n,
            (tx - ix) * nf,
            (ty - iy) * nf,
        );
        let mut out = vec![0u8; 4 * ow * oh];
        for y in 0..oh {
            for x in 0..ow {
                for ch in 0..4 {
                    let mut sum = 0u32;
                    for sy in 0..n {
                        for sx in 0..n {
                            sum += u32::from(big[4 * ((y * n + sy) * ow * n + x * n + sx) + ch]);
                        }
                    }
                    out[4 * (y * ow + x) + ch] =
                        ((sum + (n * n / 2) as u32) / (n * n) as u32) as u8;
                }
            }
        }
        c.over(&out, 4 * ow, ow, oh, ix as i64, iy as i64);
    }

    fn cmp_dir() -> std::path::PathBuf {
        let dir = std::env::var_os("BILINUX_CMP_DIR")
            .map_or_else(|| "/tmp/bilinux-dm-cmp".into(), std::path::PathBuf::from);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A label bar (white text, old rasterizer) of width `w`.
    fn label(layout: &pango::Layout, text: &str, w: usize) -> Canvas {
        let cfg = cfg_with(BorderStyle::Outline, 1.0);
        let p = Placed {
            kind: Kind::Top,
            fs: 22.0,
            ..comment(text, 0xffffff)
        };
        let r = rasterize(layout, &p, &cfg, 1.0, &mut RasterStages::default()).unwrap();
        let mut c = Canvas::new(w, r.box_h as usize + 12);
        c.rgb.fill(80);
        put_old(&mut c, &r, 8.0, 6.0);
        c
    }

    fn comparison_comments() -> Vec<Placed> {
        vec![
            comment("弹幕测试 前排 高能预警", 0xffffff),
            comment("awsl 2333 hello WWW iii", 0xffffff),
            Placed {
                fs: 25.0,
                ..comment("小字弹幕 small 25px 小号字", 0xffffff)
            },
            comment("课代表来了 三连了", 0xff6699),
            comment("好活 已阅 66ccff", 0x66ccff),
            comment("草😂🇨🇳 emoji 测试", 0xffe14d),
        ]
    }

    /// Mean |∂x| + |∂y| of luminance: a sharpness proxy.
    fn sharpness(c: &Canvas) -> f64 {
        let lum = |x: usize, y: usize| {
            let i = 3 * (y * c.w + x);
            0.299 * f64::from(c.rgb[i])
                + 0.587 * f64::from(c.rgb[i + 1])
                + 0.114 * f64::from(c.rgb[i + 2])
        };
        let mut s = 0.0;
        for y in 0..c.h - 1 {
            for x in 0..c.w - 1 {
                s += (lum(x + 1, y) - lum(x, y)).abs() + (lum(x, y + 1) - lum(x, y)).abs();
            }
        }
        s / (c.w * c.h) as f64
    }

    /// Old (hinted 4-phase bitmaps rasterized at the current size) against
    /// new (distance field at `K_S` shaded at that size), for eyeballing,
    /// not an acceptance check: PNG sheets (old | new | difference x4) for
    /// fullscreen / 720p / 360p pictures and the three border styles, plus
    /// 4x zooms, in `$BILINUX_CMP_DIR` (default `/tmp/bilinux-dm-cmp`). Run
    /// with `cargo test --release -p bilinux compare_old_new_sheets --
    /// --ignored --nocapture` (needs ffmpeg).
    #[test]
    #[ignore = "writes comparison images"]
    fn compare_old_new_sheets() {
        let dir = cmp_dir();
        let font_map = pangocairo::FontMap::new();
        let hinted = pango::Layout::new(&font_map.create_context());
        let mut generator = SdfGen::new().unwrap();
        let items = comparison_comments();
        for (tag, k_t) in [
            ("1440p", K_S),
            ("720p", 720.0 / 1080.0),
            ("360p", 360.0 / 1080.0),
        ] {
            for (border, bname) in [
                (BorderStyle::Outline, "outline"),
                (BorderStyle::Heavy, "heavy"),
                (BorderStyle::Shadow, "shadow"),
            ] {
                let cfg = cfg_with(border, LayoutConfig::default().opacity);
                let olds: Vec<_> = items
                    .iter()
                    .map(|p| {
                        rasterize(&hinted, p, &cfg, k_t, &mut RasterStages::default()).unwrap()
                    })
                    .collect();
                let news: Vec<_> = items
                    .iter()
                    .map(|p| generator.generate(p, &cfg, K_S).unwrap())
                    .collect();
                let row_h = (36.0 * k_t * 1.6).ceil() as usize + 10;
                let col_w = olds.iter().map(|r| r.w as usize).max().unwrap() + 24;
                let h = row_h * items.len();
                let (mut old, mut new) = (Canvas::new(col_w, h), Canvas::new(col_w, h));
                for (i, p) in items.iter().enumerate() {
                    let bg = if i % 2 == 0 { 40 } else { 170 };
                    old.fill_rows(i * row_h, (i + 1) * row_h, bg);
                    new.fill_rows(i * row_h, (i + 1) * row_h, bg);
                    // A fractional x as while scrolling.
                    let (x, y) = (12.37, (i * row_h + 5) as f64);
                    put_old(&mut old, &olds[i], x, y);
                    put_new(&mut new, &news[i], p, &cfg, k_t, x, y);
                }
                let mut heat = Canvas::new(col_w, h);
                let mut diff_sum = 0.0;
                for i in 0..col_w * h {
                    let d = (0..3)
                        .map(|ch| old.rgb[3 * i + ch].abs_diff(new.rgb[3 * i + ch]))
                        .max()
                        .unwrap();
                    diff_sum += f64::from(d);
                    let v = (u32::from(d) * 4).min(255);
                    heat.rgb[3 * i] = v as u8;
                    heat.rgb[3 * i + 1] = (v.saturating_sub(128) * 2) as u8;
                }
                println!(
                    "{tag} {bname}: mean max-channel diff {:.2}/255, sharpness old {:.2} new {:.2}",
                    diff_sum / (col_w * h) as f64,
                    sharpness(&old),
                    sharpness(&new)
                );
                let body = Canvas::cat(&[&old, &new, &heat], 6, false);
                let head = Canvas::cat(
                    &[
                        &label(&hinted, "旧：hinted 位图 + 4 相位", col_w),
                        &label(&hinted, "新：距离场", col_w),
                        &label(&hinted, "差异 ×4", col_w),
                    ],
                    6,
                    false,
                );
                Canvas::cat(&[&head, &body], 0, true)
                    .save_png(&dir.join(format!("sheet-{tag}-{bname}.png")));
                if border == BorderStyle::Outline {
                    // First three rows and the emoji row, 4x.
                    let zw = col_w.min(if k_t > 1.0 { 300 } else { 220 });
                    let crop = |c: &Canvas, row: usize, rows: usize| {
                        c.zoom(0, row * row_h, zw, rows * row_h, 4)
                    };
                    let zoomed = Canvas::cat(
                        &[
                            &label(&hinted, "旧 ×4", 4 * zw),
                            &crop(&old, 0, 3),
                            &crop(&old, 5, 1),
                            &label(&hinted, "新 ×4", 4 * zw),
                            &crop(&new, 0, 3),
                            &crop(&new, 5, 1),
                        ],
                        6,
                        true,
                    );
                    zoomed.save_png(&dir.join(format!("zoom-{tag}.png")));
                }
            }
        }
        println!("written to {}", dir.display());
    }

    /// Scrolling at 240 fps in a 1280x720 picture (`k_t` = 2/3), old on
    /// top, new below, both at the same video-clock positions: a lossless
    /// real-time video (play it 1:1 on a 240 Hz output) and a 4x zoom of
    /// the middle slowed down 8x, in `$BILINUX_CMP_DIR`. Prints the old
    /// per-frame step sizes (quarter-pixel phases) against the new
    /// constant step. Run with `cargo test --release -p bilinux
    /// compare_old_new_motion -- --ignored --nocapture` (needs ffmpeg).
    #[test]
    #[ignore = "writes comparison videos"]
    fn compare_old_new_motion() {
        use std::io::Write;
        const FPS: f64 = 240.0;
        let dir = cmp_dir();
        let font_map = pangocairo::FontMap::new();
        let hinted = pango::Layout::new(&font_map.create_context());
        let mut generator = SdfGen::new().unwrap();
        let cfg = LayoutConfig::default();
        let k_t = 720.0 / 1080.0;
        let items: Vec<Placed> = comparison_comments().into_iter().take(4).collect();
        let olds: Vec<_> = items
            .iter()
            .map(|p| rasterize(&hinted, p, &cfg, k_t, &mut RasterStages::default()).unwrap())
            .collect();
        let news: Vec<_> = items
            .iter()
            .map(|p| generator.generate(p, &cfg, K_S).unwrap())
            .collect();
        let w = 1280usize;
        let row_h = (36.0 * k_t * 1.6).ceil() as usize + 10;
        let head_old = label(&hinted, "旧：hinted 位图 + 4 相位", w);
        let head_new = label(&hinted, "新：距离场", w);
        let lh = head_old.h;
        let half = lh + row_h * items.len();
        let h = 2 * half + 6;
        let (zx, zw) = (480usize, 320usize);
        let filter = format!(
            "[0]split[a][b];[b]crop={zw}:{h}:{zx}:0,scale={}:{}:flags=neighbor,setpts=8*PTS[z]",
            zw * 4,
            h * 4
        );
        let real = dir.join("motion-240fps.mkv");
        let slow = dir.join("motion-zoom4x-slow8x.mkv");
        let mut ff = std::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-loglevel",
                "error",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "rgb24",
            ])
            .args(["-s", &format!("{w}x{h}"), "-r", "240", "-i", "-"])
            .args(["-filter_complex", &filter])
            .args([
                "-map",
                "[a]",
                "-c:v",
                "libx264rgb",
                "-crf",
                "0",
                "-preset",
                "ultrafast",
            ])
            .arg(&real)
            .args(["-map", "[z]", "-r", "30", "-c:v", "libx264rgb", "-crf", "0"])
            .args(["-preset", "ultrafast"])
            .arg(&slow)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .expect("ffmpeg");
        let mut stdin = ff.stdin.take().unwrap();
        let dur = f64::from(items[0].duration_ms) / 1000.0;
        let starts: Vec<f64> = (0..items.len()).map(|j| j as f64 * 0.35).collect();
        let frames = ((starts[items.len() - 1] + dur) * FPS).ceil() as usize;
        let mut old_x = Vec::new();
        let mut new_x = Vec::new();
        for i in 0..frames {
            let t = i as f64 / FPS;
            let mut c = Canvas::new(w, h);
            c.rgb.fill(110);
            for (y0, head) in [(0, &head_old), (half + 6, &head_new)] {
                let row = 3 * w * y0;
                c.rgb[row..row + head.rgb.len()].copy_from_slice(&head.rgb);
                for j in 0..items.len() {
                    let top = y0 + lh + j * row_h;
                    c.fill_rows(top, top + row_h, if j % 2 == 0 { 40 } else { 170 });
                }
            }
            for (j, p) in items.iter().enumerate() {
                let e = &news[j];
                let bw = e.box_w * k_t / e.k_s;
                let prog = (t - starts[j]) / dur;
                if !(0.0..=1.0).contains(&prog) {
                    continue;
                }
                // Same video-clock position for both.
                let x = w as f64 - (w as f64 + bw) * prog;
                let y = (lh + j * row_h + 5) as f64;
                put_old(&mut c, &olds[j], x, y);
                put_new(&mut c, e, p, &cfg, k_t, x, y + (half + 6) as f64);
                if j == 0 {
                    let (dx, phase) = subpixel_split(x, olds[j].phases.len());
                    old_x.push(dx + phase as f64 / olds[j].phases.len() as f64);
                    new_x.push(x);
                }
            }
            stdin.write_all(&c.rgb).unwrap();
        }
        drop(stdin);
        assert!(ff.wait().unwrap().success(), "ffmpeg");
        let steps = |v: &[f64]| -> Vec<f64> { v.windows(2).map(|p| p[0] - p[1]).collect() };
        let mut hist = std::collections::BTreeMap::new();
        for s in steps(&old_x) {
            *hist.entry((s * 4.0).round() as i64).or_insert(0usize) += 1;
        }
        let ns = steps(&new_x);
        println!(
            "{frames} frames; new step {:.4} px/frame; old steps (px: frames): {}",
            ns.iter().sum::<f64>() / ns.len() as f64,
            hist.iter()
                .map(|(q, n)| format!("{:.2}: {n}", *q as f64 / 4.0))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let err: Vec<f64> = old_x
            .iter()
            .zip(&new_x)
            .map(|(o, n)| (o - n).abs())
            .collect();
        println!(
            "old position error vs clock: mean {:.3} px, max {:.3} px",
            err.iter().sum::<f64>() / err.len() as f64,
            err.iter().copied().fold(0.0, f64::max)
        );
        println!("written {} and {}", real.display(), slow.display());
    }

    /// How much a comment's look changes with its subpixel x phase (what
    /// scrolling shows as shimmer): old 4-phase hinted bitmaps, exact
    /// unhinted cairo at the phase, distance field at the phase. Per
    /// phase (1/32 px steps) over a dark background: ink (sum of
    /// luminance above the background), horizontal edge energy (sum of
    /// squared luminance steps, what vertical strokes contribute) and
    /// vertical edge energy (mean only, horizontal strokes); prints
    /// their range relative to the mean.
    #[test]
    #[ignore = "experiment"]
    fn compare_phase_shimmer() {
        let font_map = pangocairo::FontMap::new();
        let hinted = pango::Layout::new(&font_map.create_context());
        let exact_layout = unhinted_layout().unwrap();
        let mut generator = SdfGen::new().unwrap();
        let cfg = LayoutConfig::default();
        for (text, k_t) in [
            ("测", 720.0 / 1080.0),
            ("弹幕测试", 720.0 / 1080.0),
            ("测", K_S),
            ("测", 360.0 / 1080.0),
        ] {
            let p = comment(text, 0xffffff);
            let o = rasterize(&hinted, &p, &cfg, k_t, &mut RasterStages::default()).unwrap();
            let e = generator.generate(&p, &cfg, K_S).unwrap();
            let (w, h) = (o.w as usize + 24, o.h as usize + 8);
            let metrics = |c: &Canvas| {
                let lum = |x: usize, y: usize| f64::from(c.rgb[3 * (y * c.w + x)]);
                let (mut ink, mut edge, mut edge_y) = (0.0, 0.0, 0.0);
                for y in 0..c.h {
                    for x in 0..c.w {
                        ink += lum(x, y) - 40.0;
                        if x + 1 < c.w {
                            edge += (lum(x + 1, y) - lum(x, y)).powi(2);
                        }
                        if y + 1 < c.h {
                            edge_y += (lum(x, y + 1) - lum(x, y)).powi(2);
                        }
                    }
                }
                (ink, edge, edge_y)
            };
            // Rotated grid: four distinct x and y positions.
            let rgss = [
                (-0.125, -0.375),
                (0.375, -0.125),
                (0.125, 0.375),
                (-0.375, 0.125),
            ];
            // 8 rooks: one tap per 1/8 column and row.
            let rooks: Vec<(f64, f64)> = [0, 5, 2, 7, 4, 1, 6, 3]
                .iter()
                .enumerate()
                .map(|(i, &j)| {
                    (
                        (i as f64 + 0.5) / 8.0 - 0.5,
                        (f64::from(j) + 0.5) / 8.0 - 0.5,
                    )
                })
                .collect();
            const NAMES: [&str; 7] = [
                "old hinted 4-phase",
                "exact unhinted",
                "sdf 1 tap",
                "sdf rgss ramp x2",
                "sdf 8 rooks ramp x4",
                "sdf 4x4 grid ramp x4",
                "sdf 4x4 supersample",
            ];
            let mut rows: [Vec<(f64, f64, f64)>; 7] = Default::default();
            for i in 0..32 {
                let phi = f64::from(i) / 32.0;
                let x = 8.0 + phi;
                let fresh = || {
                    let mut c = Canvas::new(w, h);
                    c.rgb.fill(40);
                    c
                };
                let mut c = fresh();
                put_old(&mut c, &o, x, 4.0);
                rows[0].push(metrics(&c));
                let r = reference_at(&exact_layout, &p, &cfg, k_t, phi);
                let mut c = fresh();
                c.over(
                    &r.data,
                    4 * r.w,
                    r.w,
                    r.h,
                    8 + (o.box_x as i64 - r.box_x.floor() as i64),
                    0,
                );
                rows[1].push(metrics(&c));
                for (slot, taps, ramp) in [
                    (2, &[][..], 1.0),
                    (3, &rgss[..], 2.0),
                    (4, &rooks[..], 4.0),
                    (5, &TAPS[..], TAP_RAMP),
                ] {
                    let mut c = fresh();
                    put_new_with(&mut c, &e, &p, &cfg, k_t, x, 4.0, taps, ramp);
                    rows[slot].push(metrics(&c));
                }
                let mut c = fresh();
                put_new_ss(&mut c, &e, &p, &cfg, k_t, x, 4.0, 4);
                rows[6].push(metrics(&c));
            }
            println!("{text} k_t {k_t:.3}:");
            for (name, v) in NAMES.iter().zip(&rows) {
                let range = |f: &dyn Fn(&(f64, f64, f64)) -> f64| {
                    let vals: Vec<f64> = v.iter().map(f).collect();
                    let mean = vals.iter().sum::<f64>() / vals.len() as f64;
                    let (lo, hi) = vals
                        .iter()
                        .fold((f64::MAX, f64::MIN), |(a, b), &x| (a.min(x), b.max(x)));
                    // Mean |change| between neighbouring phases (1/32 px).
                    let step = vals.windows(2).map(|p| (p[1] - p[0]).abs()).sum::<f64>()
                        / (vals.len() - 1) as f64;
                    (100.0 * (hi - lo) / mean, 100.0 * step / mean, mean)
                };
                let (ir, _, im) = range(&|m| m.0);
                let (er, es, em) = range(&|m| m.1);
                let (_, _, ym) = range(&|m| m.2);
                println!(
                    "  {name:>20}: ink range {ir:5.2}% (mean {im:.0}) | edge energy range {er:5.1}% (mean {em:.0}), per-1/32px step {es:.2}% | vertical edge energy mean {ym:.0}"
                );
            }
        }
    }

    #[test]
    fn sdf_renders_inline_and_big_emotes_without_outline_and_flags_misses() {
        use danmaku::DanmakuEmote;
        use std::sync::Arc;

        let bank = DmEmoteBank::new();
        let url_inline = "https://i0.hdslb.com/bfs/emote/test_inline.png";
        let url_big = "https://i0.hdslb.com/bfs/live/test_big.png";
        let green = DmEmoteImage {
            bgra: Arc::from([0, 255, 0, 255].repeat(16 * 16)),
            width: 16,
            height: 16,
        };
        let cfg = cfg_with(BorderStyle::Outline, 1.0);
        let mut generator = SdfGen::new().expect("gen");

        // Big emote miss -> fallback text SDF with missing_emote = true.
        let p_big = Placed {
            width: 64.8,
            rich: Some(Arc::new(DanmakuRich::Big {
                emote: DanmakuEmote {
                    url: url_big.into(),
                    width: Some(162),
                    height: Some(162),
                },
                fallback: "[big]".into(),
            })),
            ..comment("[big]", 0xffffff)
        };
        let (_, miss) = generator
            .generate_with_emotes(&p_big, &cfg, K_S, Some(&bank))
            .expect("big miss");
        assert!(miss, "uncached big emote must report missing");

        // Big emote hit -> pure RGBA layer and all-zero SDF (encode(+spread, spread) == 0).
        bank.insert_for_test(url_big, green.clone());
        let (big_entry, miss) = generator
            .generate_with_emotes(&p_big, &cfg, K_S, Some(&bank))
            .expect("big hit");
        assert!(!miss);
        assert!(big_entry.emoji.is_some());
        assert!(big_entry.sdf.iter().all(|&b| b == 0), "big sdf must be 0");

        // Inline emote hit -> RGBA layer populated, SDF has zero coverage at center of emote box.
        bank.insert_for_test(url_inline, green);
        let p_inline = Placed {
            rich: Some(Arc::new(DanmakuRich::Inline(vec![
                DanmakuSegment::Emote {
                    text: "[e]".into(),
                    emote: DanmakuEmote {
                        url: url_inline.into(),
                        width: Some(40),
                        height: Some(40),
                    },
                },
                DanmakuSegment::Text("hi".into()),
            ]))),
            ..comment("[e]hi", 0xffffff)
        };
        let (inline_entry, miss) = generator
            .generate_with_emotes(&p_inline, &cfg, K_S, Some(&bank))
            .expect("inline hit");
        assert!(!miss);
        let layer = inline_entry.emoji.expect("inline rgba layer");
        assert!(
            layer
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[1] > 200 && px[3] > 200)
        );
        // Leftmost emote pixel (well inside the emote box) must have SDF outside (== 0).
        let ex = (inline_entry.box_x + 12.0) as usize;
        let ey = (inline_entry.box_y + inline_entry.box_h * 0.5) as usize;
        assert_eq!(inline_entry.sdf[ey * inline_entry.w as usize + ex], 0);
    }
}
