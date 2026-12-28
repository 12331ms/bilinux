//! GL side of the app's `dm-compose` thread (the danmaku subsurface of the
//! default `--video-path surface`). Draws comments from cached
//! single-channel signed distance fields as textured quads into a small
//! pool of transparent, premultiplied RGBA dmabufs that the app attaches to
//! its own `wl_subsurface`.
//!
//! The context is created and made current on the calling thread; every
//! method must be called on that thread (the type is `!Send`). Fields are
//! uploaded once ([`DmCompositor::upload_r8`]) into R8 atlas pages, colour
//! layers (emoji) into RGBA8 pages ([`DmCompositor::upload`]). A quad
//! ([`DmQuad`]) draws one field at a scale `f` (device px per texel, at
//! most 1) with a threshold shader: fill, outline or shadow, the comment
//! colour, the colour layer over the fill and the frame's opacity,
//! premultiplied (blended "over", as GSK composites). Both kinds are
//! sampled linearly; samples are clamped half a texel inside the entry's
//! rectangle, so the filter never reads an atlas neighbour (the same
//! clamp-to-edge as the app's CPU reference).
//!
//! Atlas: [`ATLAS_PAGE`]² pages (immutable storage) per format, shelf
//! packed with a [`ATLAS_GAP`] px gap, at most [`ATLAS_MAX_PAGES`] pages of
//! each format. Space is not reclaimed inside a page: a page is reset when
//! its last entry is deleted (comments come and go roughly in time order,
//! so pages empty as a whole). An entry larger than a page gets a page of
//! its own size, deleted when it empties. Consecutive quads on the same
//! field page (and colour page, for those that have a layer) are one draw
//! call; stacking order is the quad order.
//!
//! Solid rectangles (the frame around the viewer's own comments) are quads
//! of a [`SOLID`]² entry that is inside everywhere, reserved lazily on each
//! R8 page ([`DmCompositor::solid_for`]) and drawn at an explicit size
//! ([`DmQuad::size`]): the same shader (fill 1, the quad's colour) and the
//! same page as the comment they frame, so they join its draw call.
//!
//! GPU completion: [`DmCompositor::fence`] returns a sync_file fd
//! (`EGL_ANDROID_native_fence_sync`) to poll before the commit, or waits on
//! the CPU when the extension is missing or fails.

use std::ffi::{CStr, c_void};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::Arc;

use crate::dmabuf::{
    DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, DmabufSlot,
};
use crate::egl::EglContext;
use crate::gl::{self, Gl};
use crate::{Error, Result};

/// A render target as the consumer needs it to create a `wl_buffer`.
pub struct DmTarget {
    pub width: u32,
    pub height: u32,
    /// DRM fourcc with alpha (`AB24` on NVIDIA).
    pub fourcc: u32,
    pub modifier: u64,
    pub stride: u32,
    pub offset: u32,
    /// Unique per allocation (changes when the slot is reallocated).
    pub id: u64,
    fd: Arc<OwnedFd>,
}

impl DmTarget {
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// Atlas page edge (texels).
pub const ATLAS_PAGE: i32 = 2048;
/// Pages alive at once per format (normal and oversized); uploads fail
/// beyond.
pub const ATLAS_MAX_PAGES: usize = 8;
/// Empty texels between entries (right and below each one). Sampling is
/// clamped inside each entry; the gap keeps a rounding slip from reading a
/// neighbour.
pub const ATLAS_GAP: i32 = 1;
/// Edge (texels) of a page's solid entry: all 255 (inside), so sampling
/// anywhere inside it after the half-texel clamp reads exactly 255.
pub const SOLID: i32 = 2;

/// Texel format of an atlas page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PageFormat {
    /// Distance fields, one byte per texel.
    R8,
    /// Premultiplied colour layers, BGRA bytes (cairo ARGB32).
    Rgba,
}

/// An uploaded entry: its rectangle on an atlas page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DmTexture {
    page: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl DmTexture {
    /// Size in texels.
    pub fn size(&self) -> (i32, i32) {
        (self.w, self.h)
    }
}

/// One comment: its distance field (and colour layer of the same size)
/// with the texture's top-left corner at `(x, y)` (device pixels, buffer
/// coordinates, top left origin, fractional) and drawn `f` device pixels
/// per texel.
///
/// The shader, per pixel (`d` the field's signed distance in texels,
/// positive outside, decoded from R8 over `±spread`):
///
/// ```text
/// dp    = d * f
/// r     = 0.5 / clamp(spread * f - outline_px, 0.001, 0.5)
/// fill  = clamp(0.5 - dp * r)
/// under = outline_px > 0 ? clamp(0.5 - (dp - outline_px) * r)
///       : shadow_tex > 0 ? clamp(0.5 - d(uv - shadow_tex) * f * r)
///       : 0
/// cov   = fill + (1 - fill) * under
/// near an edge (|dp|, |dp - outline_px| or the shadow's |dp| < 0.75 + 0.125 / r):
///   (fill, cov) = mean over a 4 x 4 grid of taps (±1/8, ±3/8 px) of
///                 the same with ramp 4r
/// (E, e) = colour layer (premultiplied rgb, alpha), 0 without one
/// text  = max(fill - e, 0)
/// a     = max(cov, e) * opacity
/// rgb   = (color * text + E) * opacity
/// ```
///
/// `r` is 1 while the encoded range reaches past the outer anti-aliasing
/// ramp; for very small `f` it steepens the ramp so a saturated field does
/// not show as a halo. One bilinear sample of the field loses the peak of
/// thin strokes between texels, so a scrolling comment's ink pulses once
/// per texel; the taps average that out (and stay within the band, so
/// pixels outside it are unchanged).
#[derive(Debug, Clone, Copy)]
pub struct DmQuad {
    pub sdf: DmTexture,
    /// Colour layer (same size as `sdf`).
    pub emoji: Option<DmTexture>,
    pub x: f64,
    pub y: f64,
    /// Device pixels per texel.
    pub f: f64,
    /// Distance range of the R8 encoding (texels).
    pub spread: f32,
    /// Outline width in device pixels (0: none).
    pub outline_px: f32,
    /// Shadow offset on both axes in texels (0: none).
    pub shadow_tex: f32,
    /// Fill colour `0xRRGGBB`.
    pub color: u32,
    /// Drawn size in device pixels (the entry is stretched over it);
    /// `None`: the entry's size times `f`. Only for solid rectangles.
    pub size: Option<(f64, f64)>,
}

impl DmQuad {
    /// An opaque `color` rectangle of `w`×`h` device pixels at `(x, y)`
    /// from a solid entry ([`DmCompositor::solid_for`]). With the field
    /// inside everywhere (`d = -spread`), `f = spread = 1` and no outline
    /// or shadow, the shader's fill is 1 at every pixel and no edge taps
    /// run: the pixels whose centres the quad covers get `color` times the
    /// frame opacity.
    pub fn solid(solid: DmTexture, x: f64, y: f64, w: f64, h: f64, color: u32) -> Self {
        Self {
            sdf: solid,
            emoji: None,
            x,
            y,
            f: 1.0,
            spread: 1.0,
            outline_px: 0.0,
            shadow_tex: 0.0,
            color,
            size: Some((w, h)),
        }
    }

    /// The four sides of a frame `t` device pixels thick just outside the
    /// box `(x, y, w, h)`: top and bottom span the outer width, left and
    /// right the box height, so the corners are covered once.
    pub fn frame(
        solid: DmTexture,
        (x, y, w, h): (f64, f64, f64, f64),
        t: f64,
        color: u32,
    ) -> [Self; 4] {
        let s = |x, y, w, h| Self::solid(solid, x, y, w, h, color);
        [
            s(x - t, y - t, w + 2.0 * t, t),
            s(x - t, y + h, w + 2.0 * t, t),
            s(x - t, y, t, h),
            s(x + w, y, t, h),
        ]
    }
}

type Enum = u32;
const COLOR_BUFFER_BIT: u32 = 0x4000;
const BLEND: Enum = 0x0BE2;
const ONE: Enum = 1;
const ONE_MINUS_SRC_ALPHA: Enum = 0x0303;
const TRIANGLES: Enum = 0x0004;
const FLOAT: Enum = 0x1406;
const ARRAY_BUFFER: Enum = 0x8892;
const STREAM_DRAW: Enum = 0x88E0;
const VERTEX_SHADER: Enum = 0x8B31;
const FRAGMENT_SHADER: Enum = 0x8B30;
const COMPILE_STATUS: Enum = 0x8B81;
const LINK_STATUS: Enum = 0x8B82;
const INFO_LOG_LENGTH: Enum = 0x8B84;
const TEXTURE0: Enum = 0x84C0;
const TEXTURE1: Enum = 0x84C1;
const TEXTURE_MIN_FILTER: Enum = 0x2801;
const TEXTURE_MAG_FILTER: Enum = 0x2800;
const TEXTURE_WRAP_S: Enum = 0x2802;
const TEXTURE_WRAP_T: Enum = 0x2803;
const LINEAR: i32 = 0x2601;
const CLAMP_TO_EDGE: i32 = 0x812F;
const UNPACK_ROW_LENGTH: Enum = 0x0CF2;
const UNPACK_ALIGNMENT: Enum = 0x0CF5;
const RGBA: Enum = 0x1908;
const RED: Enum = 0x1903;
const R8: Enum = 0x8229;
const MAX_TEXTURE_SIZE: Enum = 0x0D33;
const UNSIGNED_BYTE: Enum = 0x1401;

macro_rules! draw_gl {
    ($($field:ident: $name:literal => fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        struct DrawGl {
            $($field: unsafe extern "system" fn($($arg),*) $(-> $ret)?,)*
        }

        impl DrawGl {
            fn load() -> Result<Self> {
                Ok(Self {
                    $($field: {
                        let name: &CStr = $name;
                        let p = crate::egl::get_proc_address(name);
                        if p.is_null() {
                            return Err(Error::Gl {
                                op: "load",
                                detail: format!("{} not found", name.to_string_lossy()),
                            });
                        }
                        // SAFETY: address returned by eglGetProcAddress for
                        // this entry point; the target type is its prototype.
                        unsafe {
                            std::mem::transmute::<
                                *mut c_void,
                                unsafe extern "system" fn($($arg),*) $(-> $ret)?,
                            >(p)
                        }
                    },)*
                })
            }
        }
    };
}

draw_gl! {
    viewport: c"glViewport" => fn(i32, i32, i32, i32);
    clear_color: c"glClearColor" => fn(f32, f32, f32, f32);
    clear: c"glClear" => fn(u32);
    enable: c"glEnable" => fn(Enum);
    blend_func: c"glBlendFunc" => fn(Enum, Enum);
    create_shader: c"glCreateShader" => fn(Enum) -> u32;
    shader_source: c"glShaderSource" => fn(u32, i32, *const *const i8, *const i32);
    compile_shader: c"glCompileShader" => fn(u32);
    get_shader_iv: c"glGetShaderiv" => fn(u32, Enum, *mut i32);
    get_shader_info_log: c"glGetShaderInfoLog" => fn(u32, i32, *mut i32, *mut i8);
    delete_shader: c"glDeleteShader" => fn(u32);
    create_program: c"glCreateProgram" => fn() -> u32;
    attach_shader: c"glAttachShader" => fn(u32, u32);
    link_program: c"glLinkProgram" => fn(u32);
    get_program_iv: c"glGetProgramiv" => fn(u32, Enum, *mut i32);
    use_program: c"glUseProgram" => fn(u32);
    delete_program: c"glDeleteProgram" => fn(u32);
    get_uniform_location: c"glGetUniformLocation" => fn(u32, *const i8) -> i32;
    uniform1i: c"glUniform1i" => fn(i32, i32);
    uniform1f: c"glUniform1f" => fn(i32, f32);
    gen_buffers: c"glGenBuffers" => fn(i32, *mut u32);
    delete_buffers: c"glDeleteBuffers" => fn(i32, *const u32);
    bind_buffer: c"glBindBuffer" => fn(Enum, u32);
    buffer_data: c"glBufferData" => fn(Enum, isize, *const c_void, Enum);
    vertex_attrib_pointer: c"glVertexAttribPointer" => fn(u32, i32, Enum, u8, i32, *const c_void);
    enable_vertex_attrib_array: c"glEnableVertexAttribArray" => fn(u32);
    draw_arrays: c"glDrawArrays" => fn(Enum, i32, i32);
    active_texture: c"glActiveTexture" => fn(Enum);
    tex_parameteri: c"glTexParameteri" => fn(Enum, Enum, i32);
    tex_sub_image_2d: c"glTexSubImage2D" => fn(Enum, i32, i32, i32, i32, i32, Enum, Enum, *const c_void);
    get_integerv: c"glGetIntegerv" => fn(Enum, *mut i32);
    flush: c"glFlush" => fn();
    pixel_storei: c"glPixelStorei" => fn(Enum, i32);
    read_pixels: c"glReadPixels" => fn(i32, i32, i32, i32, Enum, Enum, *mut c_void);
}

/// Per-quad data goes in vertex attributes (the same on all six vertices,
/// `flat` in the fragment shader).
const VS: &CStr = c"#version 300 es
layout(location = 0) in vec2 pos;
layout(location = 1) in vec2 local;
layout(location = 2) in vec4 sdf_rect;
layout(location = 3) in vec4 emoji_rect;
layout(location = 4) in vec4 par;
layout(location = 5) in vec3 color;
out highp vec2 v_local;
flat out highp vec4 v_sdf;
flat out highp vec4 v_emoji;
flat out highp vec4 v_par;
flat out highp vec3 v_color;
void main() {
    v_local = local;
    v_sdf = sdf_rect;
    v_emoji = emoji_rect;
    v_par = par;
    v_color = color;
    gl_Position = vec4(pos, 0.0, 1.0);
}
";

/// The distance-field shader ([`DmQuad`]). `v_local`: texel coordinates
/// inside the entry; `v_sdf` / `v_emoji`: the entry's rectangle on its page
/// (x, y, w, h texels; emoji w = 0: no layer); `v_par`: f, spread,
/// outline_px, shadow_tex. Colour layers are uploaded as RGBA from BGRA
/// bytes; `.bgra` puts the channels back.
const FS: &CStr = c"#version 300 es
precision highp float;
uniform sampler2D sdf_tex;
uniform sampler2D emoji_tex;
uniform float opacity;
in highp vec2 v_local;
flat in highp vec4 v_sdf;
flat in highp vec4 v_emoji;
flat in highp vec4 v_par;
flat in highp vec3 v_color;
out vec4 o;
// 1 / the field page's size, set once per fragment in main.
vec2 sdf_inv;
float dist(vec2 l) {
    vec2 c = clamp(l, vec2(0.5), v_sdf.zw - vec2(0.5));
    vec2 uv = (v_sdf.xy + c) * sdf_inv;
    return (0.5 - texture(sdf_tex, uv).r) * 2.0 * v_par.y;
}
// (fill, fill over under, distance in px to the nearest of their edges)
// at texel coordinates l with ramp r.
vec3 cover(vec2 l, float r) {
    float dp = dist(l) * v_par.x;
    float fill = clamp(0.5 - dp * r, 0.0, 1.0);
    float under = 0.0;
    float edge = abs(dp);
    if (v_par.z > 0.0) {
        float du = dp - v_par.z;
        under = clamp(0.5 - du * r, 0.0, 1.0);
        edge = min(edge, abs(du));
    } else if (v_par.w > 0.0) {
        float ds = dist(l - vec2(v_par.w)) * v_par.x;
        under = clamp(0.5 - ds * r, 0.0, 1.0);
        edge = min(edge, abs(ds));
    }
    return vec3(fill, fill + (1.0 - fill) * under, edge);
}
void main() {
    float f = v_par.x;
    sdf_inv = 1.0 / vec2(textureSize(sdf_tex, 0));
    float r = 0.5 / clamp(v_par.y * f - v_par.z, 0.001, 0.5);
    vec3 c0 = cover(v_local, r);
    vec2 fc = c0.xy;
    if (c0.z < 0.75 + 0.125 / r) {
        fc = vec2(0.0);
        // Tap spacing (1/4 px) in texels.
        float dt = 0.25 / f;
        float rt = 4.0 * r;
        for (int j = 0; j < 4; j++) {
            for (int i = 0; i < 4; i++) {
                vec2 off = (vec2(float(i), float(j)) - 1.5) * dt;
                fc += cover(v_local + off, rt).xy;
            }
        }
        fc *= 0.0625;
    }
    float fill = fc.x;
    vec4 e = vec4(0.0);
    if (v_emoji.z > 0.0) {
        vec2 c = clamp(v_local, vec2(0.5), v_emoji.zw - vec2(0.5));
        e = texture(emoji_tex, (v_emoji.xy + c) / vec2(textureSize(emoji_tex, 0))).bgra;
    }
    float text = max(fill - e.a, 0.0);
    float a = max(fc.y, e.a) * opacity;
    o = vec4((v_color * text + e.rgb) * opacity, a);
}
";

/// Floats per vertex: pos (2, NDC), local (2), sdf rect (4), emoji rect
/// (4), params (4), colour (3).
const VERTEX_FLOATS: usize = 19;
/// `(location, components)` of the vertex attributes, in order.
const ATTRIBS: [(u32, i32); 6] = [(0, 2), (1, 2), (2, 4), (3, 4), (4, 4), (5, 3)];

/// The opaque variant `DmabufSlot` reports, mapped back to the format with
/// alpha (same memory layout).
fn alpha_fourcc(fourcc: u32) -> u32 {
    match fourcc {
        DRM_FORMAT_XBGR8888 => DRM_FORMAT_ABGR8888,
        DRM_FORMAT_XRGB8888 => DRM_FORMAT_ARGB8888,
        other => other,
    }
}

/// One shelf: a row of entries at `y`, `h` tall, filled up to `x`.
#[derive(Debug, Clone, Copy)]
struct Shelf {
    y: i32,
    h: i32,
    x: i32,
}

/// Shelf packer of one atlas page (no GL).
#[derive(Debug, Clone)]
pub(crate) struct Shelves {
    w: i32,
    h: i32,
    shelves: Vec<Shelf>,
    next_y: i32,
}

impl Shelves {
    pub(crate) fn new(w: i32, h: i32) -> Self {
        Self {
            w,
            h,
            shelves: Vec::new(),
            next_y: 0,
        }
    }

    /// Top-left of a free `w`×`h` rectangle. Best fit among the shelves
    /// with room; a new shelf instead when the best one is over 1.5× as
    /// tall as needed and the page has room (comments of one font size share
    /// shelves, a smaller one does not waste a tall row).
    pub(crate) fn alloc(&mut self, w: i32, h: i32) -> Option<(i32, i32)> {
        if w <= 0 || h <= 0 || w > self.w || h > self.h {
            return None;
        }
        let best = self
            .shelves
            .iter()
            .enumerate()
            .filter(|(_, s)| s.h >= h && s.x + w <= self.w)
            .min_by_key(|(_, s)| s.h)
            .map(|(i, _)| i);
        let can_open = self.next_y + h <= self.h;
        let i = match best {
            Some(i) if !(can_open && self.shelves[i].h * 2 > h * 3) => i,
            _ if can_open => {
                self.shelves.push(Shelf {
                    y: self.next_y,
                    h,
                    x: 0,
                });
                self.next_y += h + ATLAS_GAP;
                self.shelves.len() - 1
            }
            Some(i) => i,
            None => return None,
        };
        let s = &mut self.shelves[i];
        let at = (s.x, s.y);
        s.x += w + ATLAS_GAP;
        Some(at)
    }

    /// Forgets every allocation.
    pub(crate) fn reset(&mut self) {
        self.shelves.clear();
        self.next_y = 0;
    }
}

/// One atlas page: texture, format, packer and the number of live entries.
struct Page {
    tex: u32,
    format: PageFormat,
    w: i32,
    h: i32,
    shelves: Shelves,
    live: u32,
    /// Top-left of the [`SOLID`] entry once reserved (R8 pages only; not
    /// counted in `live`, forgotten on reset).
    solid: Option<(i32, i32)>,
}

impl Page {
    fn oversized(&self) -> bool {
        self.w > ATLAS_PAGE || self.h > ATLAS_PAGE
    }
}

/// Appends two triangles per quad. Buffer row 0 (displayed top) is NDC
/// y = −1 (the buffer is shown without a flip), and entry row 0 is texture
/// row 0, so neither axis flips. Atlas coordinates stay in texels (the
/// shader divides by the page size).
pub(crate) fn quad_vertices(out: &mut Vec<f32>, quads: &[DmQuad], w: f64, h: f64) {
    out.clear();
    let nx = |x: f64| (x / w * 2.0 - 1.0) as f32;
    let ny = |y: f64| (y / h * 2.0 - 1.0) as f32;
    for q in quads {
        let t = q.sdf;
        let (tw, th) = (f64::from(t.w), f64::from(t.h));
        let (ax, ay) = (nx(q.x), ny(q.y));
        let (sw, sh) = q.size.unwrap_or((tw * q.f, th * q.f));
        let (bx, by) = (nx(q.x + sw), ny(q.y + sh));
        let rect = |t: &DmTexture| [t.x as f32, t.y as f32, t.w as f32, t.h as f32];
        let sdf = rect(&t);
        let emoji = q.emoji.as_ref().map_or([0.0; 4], rect);
        let par = [q.f as f32, q.spread, q.outline_px, q.shadow_tex];
        let c = |shift: u32| ((q.color >> shift) & 0xff) as f32 / 255.0;
        let color = [c(16), c(8), c(0)];
        let (lw, lh) = (t.w as f32, t.h as f32);
        for (x, y, u, v) in [
            (ax, ay, 0.0, 0.0),
            (bx, ay, lw, 0.0),
            (bx, by, lw, lh),
            (ax, ay, 0.0, 0.0),
            (bx, by, lw, lh),
            (ax, by, 0.0, lh),
        ] {
            out.extend_from_slice(&[x, y, u, v]);
            out.extend_from_slice(&sdf);
            out.extend_from_slice(&emoji);
            out.extend_from_slice(&par);
            out.extend_from_slice(&color);
        }
    }
}

/// The compositor: EGL context, program and target pool of one thread.
pub struct DmCompositor {
    egl: EglContext,
    gl: Gl,
    d: DrawGl,
    program: u32,
    opacity_loc: i32,
    vbo: u32,
    slots: Vec<Option<DmabufSlot>>,
    /// Atlas pages by [`DmTexture::page`]; `None` once an oversized page
    /// was deleted (indices stay stable).
    pages: Vec<Option<Page>>,
    max_texture: i32,
    /// Native fence fds in use (cleared after a failure: CPU wait).
    native_fence: bool,
    verts: Vec<f32>,
    /// Keeps the type `!Send` (the context is current on one thread).
    _not_send: std::marker::PhantomData<*const ()>,
}

impl DmCompositor {
    /// Creates the EGL context (default device selection) current on this
    /// thread, with `slots` empty targets.
    pub fn new(slots: usize) -> Result<Self> {
        Self::new_with_device(slots, None)
    }

    /// Creates the EGL context preferring `preferred_render_node` (matching
    /// the compositor's dmabuf main device when available) current on this
    /// thread, with `slots` empty targets.
    pub fn new_with_device(slots: usize, preferred_render_node: Option<&str>) -> Result<Self> {
        let egl = EglContext::new(preferred_render_node)?;
        let gl = Gl::load()?;
        let d = DrawGl::load()?;
        let program = link(&d)?;
        let mut vbo = 0u32;
        let mut max_texture = 0i32;
        // SAFETY: context current on this thread; out pointers are locals;
        // the uniform names are NUL-terminated.
        let opacity_loc = unsafe {
            (d.get_integerv)(MAX_TEXTURE_SIZE, &mut max_texture);
            (d.gen_buffers)(1, &mut vbo);
            (d.use_program)(program);
            let sdf = (d.get_uniform_location)(program, c"sdf_tex".as_ptr());
            (d.uniform1i)(sdf, 0);
            let emoji = (d.get_uniform_location)(program, c"emoji_tex".as_ptr());
            (d.uniform1i)(emoji, 1);
            let opacity = (d.get_uniform_location)(program, c"opacity".as_ptr());
            (d.uniform1f)(opacity, 1.0);
            (d.enable)(BLEND);
            (d.blend_func)(ONE, ONE_MINUS_SRC_ALPHA);
            opacity
        };
        let native_fence = egl.has_native_fence();
        if !native_fence {
            tracing::info!(
                "dm compose: no EGL_ANDROID_native_fence_sync; waiting for the GPU on the CPU"
            );
        }
        Ok(Self {
            egl,
            gl,
            d,
            program,
            opacity_loc,
            vbo,
            slots: (0..slots).map(|_| None).collect(),
            pages: Vec::new(),
            max_texture,
            native_fence,
            verts: Vec::new(),
            _not_send: std::marker::PhantomData,
        })
    }

    pub fn description(&self) -> &str {
        self.egl.description()
    }

    pub fn slots(&self) -> usize {
        self.slots.len()
    }

    /// Allocates and immediately destroys a 2×2 probe target to report the
    /// alpha-bearing `(fourcc, modifier)` this compositor exports.
    pub fn probe_format(&mut self) -> Result<(u32, u64)> {
        let s = DmabufSlot::new(&self.egl, &self.gl, 2, 2)?;
        let format = (alpha_fourcc(s.fourcc), s.modifier);
        s.destroy(&self.egl, &self.gl);
        Ok(format)
    }

    /// Target `idx` at `width`×`height`, (re)allocated when its size
    /// differs. The caller must not reallocate a slot the compositor still
    /// holds.
    pub fn target(&mut self, idx: usize, width: u32, height: u32) -> Result<DmTarget> {
        let slot = self.slots.get_mut(idx).ok_or(Error::Gl {
            op: "slot",
            detail: format!("index {idx}"),
        })?;
        if slot
            .as_ref()
            .is_some_and(|s| (s.width, s.height) != (width, height))
            && let Some(old) = slot.take()
        {
            old.destroy(&self.egl, &self.gl);
        }
        if slot.is_none() {
            let s = DmabufSlot::new(&self.egl, &self.gl, width, height)?;
            tracing::debug!(
                slot = idx,
                width,
                height,
                fourcc = format_args!("{:#x}", alpha_fourcc(s.fourcc)),
                modifier = format_args!("{:#x}", s.modifier),
                "dm compose target created"
            );
            *slot = Some(s);
        }
        let Some(s) = slot.as_ref() else {
            return Err(Error::Gl {
                op: "slot",
                detail: "missing".to_owned(),
            });
        };
        Ok(DmTarget {
            width: s.width,
            height: s.height,
            fourcc: alpha_fourcc(s.fourcc),
            modifier: s.modifier,
            stride: s.stride,
            offset: s.offset,
            id: s.id,
            fd: Arc::clone(&s.fd),
        })
    }

    /// Uploads a premultiplied BGRA colour layer (`stride` bytes per row,
    /// a multiple of 4) into an RGBA8 page. Fails when every page of that
    /// format is full and [`ATLAS_MAX_PAGES`] are alive, or the layer
    /// exceeds the GL limit.
    pub fn upload(
        &mut self,
        width: i32,
        height: i32,
        stride: usize,
        data: &[u8],
    ) -> Result<DmTexture> {
        self.upload_as(PageFormat::Rgba, width, height, stride, data)
    }

    /// Uploads an R8 distance field (`stride` bytes per row, any value
    /// `>= width`) into an R8 page; failures as for [`Self::upload`].
    pub fn upload_r8(
        &mut self,
        width: i32,
        height: i32,
        stride: usize,
        data: &[u8],
    ) -> Result<DmTexture> {
        self.upload_as(PageFormat::R8, width, height, stride, data)
    }

    fn upload_as(
        &mut self,
        format: PageFormat,
        width: i32,
        height: i32,
        stride: usize,
        data: &[u8],
    ) -> Result<DmTexture> {
        let bpp = match format {
            PageFormat::R8 => 1,
            PageFormat::Rgba => 4,
        };
        let row_px = stride / bpp;
        let needed = stride.saturating_mul(usize::try_from(height.max(0)).unwrap_or(0));
        if width <= 0
            || height <= 0
            || !stride.is_multiple_of(bpp)
            || row_px < usize::try_from(width).unwrap_or(usize::MAX)
            || data.len() < needed
        {
            return Err(Error::Gl {
                op: "upload",
                detail: format!("{width}x{height} stride {stride} len {}", data.len()),
            });
        }
        let (page, x, y) = self.alloc(format, width, height)?;
        let Some(Some(p)) = self.pages.get_mut(page) else {
            return Err(Error::Gl {
                op: "upload",
                detail: format!("page {page} missing"),
            });
        };
        p.live += 1;
        let (fmt, align) = match format {
            PageFormat::R8 => (RED, 1),
            PageFormat::Rgba => (RGBA, 4),
        };
        // SAFETY: context current; `data` covers `height` rows of `stride`
        // bytes (checked above) and the rectangle lies inside the page's
        // storage; GL copies the data during the call.
        unsafe {
            (self.gl.bind_texture)(gl::TEXTURE_2D, p.tex);
            (self.d.pixel_storei)(UNPACK_ALIGNMENT, align);
            (self.d.pixel_storei)(UNPACK_ROW_LENGTH, row_px as i32);
            (self.d.tex_sub_image_2d)(
                gl::TEXTURE_2D,
                0,
                x,
                y,
                width,
                height,
                fmt,
                UNSIGNED_BYTE,
                data.as_ptr().cast(),
            );
            (self.d.pixel_storei)(UNPACK_ROW_LENGTH, 0);
            (self.d.pixel_storei)(UNPACK_ALIGNMENT, 4);
            (self.gl.bind_texture)(gl::TEXTURE_2D, 0);
        }
        Ok(DmTexture {
            page: page as u32,
            x,
            y,
            w: width,
            h: height,
        })
    }

    /// A free rectangle: first fit over the pages of `format`, else a new
    /// page (normal, or sized to fit an oversized entry).
    fn alloc(&mut self, format: PageFormat, w: i32, h: i32) -> Result<(usize, i32, i32)> {
        for (i, p) in self.pages.iter_mut().enumerate() {
            if let Some(p) = p
                && p.format == format
                && let Some((x, y)) = p.shelves.alloc(w, h)
            {
                return Ok((i, x, y));
            }
        }
        let alive = self
            .pages
            .iter()
            .flatten()
            .filter(|p| p.format == format)
            .count();
        let (pw, ph) = (w.max(ATLAS_PAGE), h.max(ATLAS_PAGE));
        if alive >= ATLAS_MAX_PAGES || pw > self.max_texture || ph > self.max_texture {
            return Err(Error::Gl {
                op: "upload",
                detail: format!(
                    "atlas full ({alive} {format:?} pages) or {w}x{h} over the {} limit",
                    self.max_texture
                ),
            });
        }
        let internal = match format {
            PageFormat::R8 => R8,
            PageFormat::Rgba => gl::RGBA8,
        };
        let mut tex = 0u32;
        // SAFETY: context current; out pointer is a local; immutable storage
        // of the checked size.
        unsafe {
            (self.gl.gen_textures)(1, &mut tex);
            (self.gl.bind_texture)(gl::TEXTURE_2D, tex);
            (self.gl.tex_storage_2d)(gl::TEXTURE_2D, 1, internal, pw, ph);
            (self.d.tex_parameteri)(gl::TEXTURE_2D, TEXTURE_MIN_FILTER, LINEAR);
            (self.d.tex_parameteri)(gl::TEXTURE_2D, TEXTURE_MAG_FILTER, LINEAR);
            (self.d.tex_parameteri)(gl::TEXTURE_2D, TEXTURE_WRAP_S, CLAMP_TO_EDGE);
            (self.d.tex_parameteri)(gl::TEXTURE_2D, TEXTURE_WRAP_T, CLAMP_TO_EDGE);
            (self.gl.bind_texture)(gl::TEXTURE_2D, 0);
        }
        let mut page = Page {
            tex,
            format,
            w: pw,
            h: ph,
            shelves: Shelves::new(pw, ph),
            live: 0,
            solid: None,
        };
        let Some((x, y)) = page.shelves.alloc(w, h) else {
            // SAFETY: context current; the name was created above.
            unsafe { (self.gl.delete_textures)(1, &tex) };
            return Err(Error::Gl {
                op: "upload",
                detail: format!("{w}x{h} does not fit a {pw}x{ph} page"),
            });
        };
        tracing::debug!(
            width = pw,
            height = ph,
            format = ?format,
            alive = alive + 1,
            "dm compose atlas page created"
        );
        let idx = match self.pages.iter().position(Option::is_none) {
            Some(i) => {
                self.pages[i] = Some(page);
                i
            }
            None => {
                self.pages.push(Some(page));
                self.pages.len() - 1
            }
        };
        Ok((idx, x, y))
    }

    /// Frees an uploaded entry (once per upload). Its page is reset when
    /// this was its last entry (oversized pages are deleted).
    pub fn delete(&mut self, texture: DmTexture) {
        let i = texture.page as usize;
        let Some(slot) = self.pages.get_mut(i) else {
            return;
        };
        let Some(p) = slot.as_mut() else {
            return;
        };
        debug_assert!(p.live > 0, "atlas page {i} freed more than allocated");
        p.live = p.live.saturating_sub(1);
        if p.live > 0 {
            return;
        }
        if p.oversized() {
            // SAFETY: context current; the name was created by `alloc`.
            unsafe { (self.gl.delete_textures)(1, &p.tex) };
            *slot = None;
        } else {
            p.shelves.reset();
            p.solid = None;
        }
    }

    /// A solid entry ([`SOLID`]², inside everywhere) for drawing rectangles
    /// with [`DmQuad::solid`], preferably on the page of `near` (so the
    /// rectangles join its draw call). Reserved on first use per page (one
    /// 4-byte upload, not counted as a live entry, gone when the page
    /// resets); falls back to another R8 page when `near`'s page has no
    /// room, `None` when no R8 page has. Handles are valid until the next
    /// [`Self::delete`].
    pub fn solid_for(&mut self, near: DmTexture) -> Option<DmTexture> {
        let want = near.page as usize;
        if let Some(t) = self.solid_on(want) {
            return Some(t);
        }
        (0..self.pages.len()).find_map(|i| if i == want { None } else { self.solid_on(i) })
    }

    fn solid_on(&mut self, i: usize) -> Option<DmTexture> {
        let Some(Some(p)) = self.pages.get_mut(i) else {
            return None;
        };
        if p.format != PageFormat::R8 {
            return None;
        }
        let (x, y) = match p.solid {
            Some(at) => at,
            None => {
                let (x, y) = p.shelves.alloc(SOLID, SOLID)?;
                let data = [255u8; (SOLID * SOLID) as usize];
                // SAFETY: context current; `data` holds SOLID² tightly
                // packed R8 texels (alignment 1, row length 0 = width) and
                // the rectangle was just allocated inside the page.
                unsafe {
                    (self.gl.bind_texture)(gl::TEXTURE_2D, p.tex);
                    (self.d.pixel_storei)(UNPACK_ALIGNMENT, 1);
                    (self.d.tex_sub_image_2d)(
                        gl::TEXTURE_2D,
                        0,
                        x,
                        y,
                        SOLID,
                        SOLID,
                        RED,
                        UNSIGNED_BYTE,
                        data.as_ptr().cast(),
                    );
                    (self.d.pixel_storei)(UNPACK_ALIGNMENT, 4);
                    (self.gl.bind_texture)(gl::TEXTURE_2D, 0);
                }
                p.solid = Some((x, y));
                (x, y)
            }
        };
        Some(DmTexture {
            page: i as u32,
            x,
            y,
            w: SOLID,
            h: SOLID,
        })
    }

    /// Atlas pages alive (both formats, normal and oversized).
    pub fn atlas_pages(&self) -> usize {
        self.pages.iter().flatten().count()
    }

    /// Clears target `idx` to transparent, draws `quads` in order with
    /// `opacity` and waits (EGL fence) until the GPU is done, so the buffer
    /// can be committed.
    pub fn draw(&mut self, idx: usize, quads: &[DmQuad], opacity: f32) -> Result<()> {
        self.record(idx, quads, opacity)?;
        self.wait_gpu()
    }

    /// The first half of a frame: records the clear and the quads without
    /// waiting. Follow with [`Self::fence`] (or [`Self::wait_gpu`]).
    pub fn record(&mut self, idx: usize, quads: &[DmQuad], opacity: f32) -> Result<()> {
        self.encode(idx, quads, opacity)
    }

    /// The blocking second half of [`Self::draw`]: EGL fence wait.
    pub fn wait_gpu(&self) -> Result<()> {
        self.egl.fence_wait()
    }

    /// The second half of a frame without blocking: a sync_file fd that
    /// becomes readable once the GPU finished what was recorded, or `None`
    /// after waiting on the CPU (no native fences, or they failed: logged
    /// once, then always the CPU wait).
    pub fn fence(&mut self) -> Result<Option<OwnedFd>> {
        if self.native_fence {
            match self.native_fence_fd() {
                Ok(fd) => return Ok(Some(fd)),
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "dm compose: native fence fd failed; waiting for the GPU on the CPU"
                    );
                    self.native_fence = false;
                }
            }
        }
        self.egl.fence_wait()?;
        Ok(None)
    }

    fn native_fence_fd(&self) -> Result<OwnedFd> {
        let sync = self.egl.create_native_fence()?;
        // SAFETY: context current; the fd exists once the fence is flushed.
        unsafe { (self.d.flush)() };
        self.egl.native_fence_fd(sync)
    }

    /// Reads target `idx` back as RGBA8 bytes, row 0 = buffer top. Blocks
    /// until the GPU is done; tests and diagnostics only, never in the
    /// frame path.
    pub fn read_back(&self, idx: usize) -> Result<Vec<u8>> {
        let Some(Some(slot)) = self.slots.get(idx) else {
            return Err(Error::Gl {
                op: "read",
                detail: format!("no target {idx}"),
            });
        };
        let (w, h) = (slot.width as i32, slot.height as i32);
        let mut out = vec![0u8; (slot.width as usize) * (slot.height as usize) * 4];
        // SAFETY: context current; the FBO is `w`×`h` RGBA8 and `out` holds
        // exactly that many tightly packed pixels (pack alignment 4 divides
        // the 4-byte rows).
        unsafe {
            (self.gl.bind_framebuffer)(gl::FRAMEBUFFER, slot.fbo);
            (self.d.read_pixels)(0, 0, w, h, RGBA, UNSIGNED_BYTE, out.as_mut_ptr().cast());
            (self.gl.bind_framebuffer)(gl::FRAMEBUFFER, 0);
        }
        Ok(out)
    }

    /// Records the clear and the quads, one draw call per [`page_runs`].
    fn encode(&mut self, idx: usize, quads: &[DmQuad], opacity: f32) -> Result<()> {
        let Some(Some(slot)) = self.slots.get(idx) else {
            return Err(Error::Gl {
                op: "draw",
                detail: format!("no target {idx}"),
            });
        };
        let (w, h) = (slot.width, slot.height);
        quad_vertices(&mut self.verts, quads, f64::from(w), f64::from(h));
        let pages = &self.pages;
        let (gl, d) = (&self.gl, &self.d);
        let stride = (VERTEX_FLOATS * size_of::<f32>()) as i32;
        // SAFETY: context current; FBO / program / buffer / textures are
        // ours; GL copies the vertex data during glBufferData; every draw
        // range lies inside the uploaded vertices; attribute offsets lie
        // inside one vertex.
        unsafe {
            (gl.bind_framebuffer)(gl::FRAMEBUFFER, slot.fbo);
            (d.viewport)(0, 0, w as i32, h as i32);
            (d.clear_color)(0.0, 0.0, 0.0, 0.0);
            (d.clear)(COLOR_BUFFER_BIT);
            if !quads.is_empty() {
                (d.use_program)(self.program);
                (d.uniform1f)(self.opacity_loc, opacity.clamp(0.0, 1.0));
                (d.bind_buffer)(ARRAY_BUFFER, self.vbo);
                (d.buffer_data)(
                    ARRAY_BUFFER,
                    (self.verts.len() * size_of::<f32>()) as isize,
                    self.verts.as_ptr().cast(),
                    STREAM_DRAW,
                );
                let mut offset = 0usize;
                for (loc, n) in ATTRIBS {
                    (d.vertex_attrib_pointer)(
                        loc,
                        n,
                        FLOAT,
                        0,
                        stride,
                        (offset * size_of::<f32>()) as *const c_void,
                    );
                    (d.enable_vertex_attrib_array)(loc);
                    offset += n as usize;
                }
                for (first, count, sdf_page, emoji_page) in page_runs(quads) {
                    // A deleted page (stale handle) is skipped, not drawn
                    // with whatever texture is bound.
                    let Some(Some(p)) = pages.get(sdf_page as usize) else {
                        continue;
                    };
                    let emoji_tex = match emoji_page {
                        Some(e) => match pages.get(e as usize) {
                            Some(Some(p)) => p.tex,
                            _ => continue,
                        },
                        None => 0,
                    };
                    (d.active_texture)(TEXTURE1);
                    (gl.bind_texture)(gl::TEXTURE_2D, emoji_tex);
                    (d.active_texture)(TEXTURE0);
                    (gl.bind_texture)(gl::TEXTURE_2D, p.tex);
                    (d.draw_arrays)(TRIANGLES, (first * 6) as i32, (count * 6) as i32);
                }
                (d.active_texture)(TEXTURE1);
                (gl.bind_texture)(gl::TEXTURE_2D, 0);
                (d.active_texture)(TEXTURE0);
                (gl.bind_texture)(gl::TEXTURE_2D, 0);
            }
            (gl.bind_framebuffer)(gl::FRAMEBUFFER, 0);
        }
        Ok(())
    }
}

/// `(first, count, sdf page, emoji page)` per run of consecutive quads on
/// one field page whose colour layers (if any) are all on one page.
fn page_runs(quads: &[DmQuad]) -> impl Iterator<Item = (usize, usize, u32, Option<u32>)> + '_ {
    let mut i = 0;
    std::iter::from_fn(move || {
        let q0 = quads.get(i)?;
        let page = q0.sdf.page;
        let mut emoji: Option<u32> = None;
        let first = i;
        while let Some(q) = quads.get(i) {
            if q.sdf.page != page {
                break;
            }
            if let Some(e) = q.emoji {
                match emoji {
                    Some(cur) if cur != e.page => break,
                    _ => emoji = Some(e.page),
                }
            }
            i += 1;
        }
        Some((first, i - first, page, emoji))
    })
}

impl Drop for DmCompositor {
    fn drop(&mut self) {
        for slot in self.slots.drain(..).flatten() {
            slot.destroy(&self.egl, &self.gl);
        }
        // SAFETY: names owned here; the context is still current on this
        // thread (`!Send`).
        unsafe {
            for p in self.pages.drain(..).flatten() {
                (self.gl.delete_textures)(1, &p.tex);
            }
            (self.d.delete_buffers)(1, &self.vbo);
            (self.d.delete_program)(self.program);
        }
    }
}

fn compile(d: &DrawGl, kind: Enum, src: &CStr) -> Result<u32> {
    // SAFETY: context current; `src` is NUL-terminated (length NULL); the
    // log buffer holds `len` bytes.
    unsafe {
        let s = (d.create_shader)(kind);
        let p = src.as_ptr();
        (d.shader_source)(s, 1, &p, std::ptr::null());
        (d.compile_shader)(s);
        let mut ok = 0;
        (d.get_shader_iv)(s, COMPILE_STATUS, &mut ok);
        if ok == 0 {
            let mut len = 0;
            (d.get_shader_iv)(s, INFO_LOG_LENGTH, &mut len);
            let mut log = vec![0u8; len.max(1) as usize];
            let mut written = 0;
            (d.get_shader_info_log)(s, len.max(1), &mut written, log.as_mut_ptr().cast());
            log.truncate(written.max(0) as usize);
            (d.delete_shader)(s);
            return Err(Error::Gl {
                op: "compile",
                detail: format!("shader {kind:#x}: {}", String::from_utf8_lossy(&log).trim()),
            });
        }
        Ok(s)
    }
}

fn link(d: &DrawGl) -> Result<u32> {
    let vs = compile(d, VERTEX_SHADER, VS)?;
    let fs = match compile(d, FRAGMENT_SHADER, FS) {
        Ok(fs) => fs,
        Err(e) => {
            // SAFETY: context current; `vs` was created above.
            unsafe { (d.delete_shader)(vs) };
            return Err(e);
        }
    };
    // SAFETY: context current; shader names valid.
    unsafe {
        let p = (d.create_program)();
        (d.attach_shader)(p, vs);
        (d.attach_shader)(p, fs);
        (d.link_program)(p);
        (d.delete_shader)(vs);
        (d.delete_shader)(fs);
        let mut ok = 0;
        (d.get_program_iv)(p, LINK_STATUS, &mut ok);
        if ok == 0 {
            (d.delete_program)(p);
            return Err(Error::Gl {
                op: "link",
                detail: "program".to_owned(),
            });
        }
        Ok(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tex(page: u32, x: i32, y: i32, w: i32, h: i32) -> DmTexture {
        DmTexture { page, x, y, w, h }
    }

    /// A quad of `sdf` at `(x, y)`, 1:1, white, no outline / shadow.
    fn quad(sdf: DmTexture, x: f64, y: f64) -> DmQuad {
        DmQuad {
            sdf,
            emoji: None,
            x,
            y,
            f: 1.0,
            spread: 4.0,
            outline_px: 0.0,
            shadow_tex: 0.0,
            color: 0xffffff,
            size: None,
        }
    }

    #[test]
    fn quads_map_buffer_pixels_to_ndc_and_texel_coordinates_without_flip() {
        let mut v = Vec::new();
        let q = DmQuad {
            f: 0.5,
            color: 0xff8000,
            outline_px: 1.5,
            ..quad(tex(0, 10, 20, 50, 30), 0.0, 25.0)
        };
        quad_vertices(&mut v, &[q], 100.0, 100.0);
        assert_eq!(v.len(), 6 * VERTEX_FLOATS);
        // Top-left: buffer (0, 25) is NDC (−1, −0.5) at texel (0, 0) of the
        // entry, whose rectangle is (10, 20, 50, 30) on its page.
        assert_eq!(&v[0..8], &[-1.0, -0.5, 0.0, 0.0, 10.0, 20.0, 50.0, 30.0]);
        // No colour layer; params f, spread, outline, shadow; colour.
        assert_eq!(&v[8..12], &[0.0; 4]);
        assert_eq!(&v[12..16], &[0.5, 4.0, 1.5, 0.0]);
        assert_eq!(&v[16..19], &[1.0, 128.0 / 255.0, 0.0]);
        // Bottom-right: 50×30 texels at f = 0.5 end at buffer (25, 40).
        let br = &v[2 * VERTEX_FLOATS..];
        assert_eq!(&br[0..4], &[-0.5, -0.2, 50.0, 30.0]);
    }

    #[test]
    fn solid_quads_use_their_size_and_frames_surround_the_box() {
        let solid = tex(2, 40, 7, SOLID, SOLID);
        let mut v = Vec::new();
        quad_vertices(
            &mut v,
            &[DmQuad::solid(solid, 16.0, 32.0, 64.0, 1.0, 0x66ccff)],
            128.0,
            128.0,
        );
        // Top-left (16, 32), bottom-right (80, 33): the size, not 2 texels × f.
        assert_eq!(&v[0..2], &[-0.75, -0.5]);
        let br = &v[2 * VERTEX_FLOATS..];
        assert_eq!(&br[0..4], &[0.25, -0.484375, 2.0, 2.0]);
        // The solid entry, f = spread = 1, no outline / shadow, the colour.
        assert_eq!(&v[4..8], &[40.0, 7.0, 2.0, 2.0]);
        assert_eq!(&v[12..16], &[1.0, 1.0, 0.0, 0.0]);

        let sides = DmQuad::frame(solid, (10.5, 20.0, 30.0, 12.0), 1.0, 0x66ccff);
        let rects: Vec<_> = sides
            .iter()
            .map(|q| (q.x, q.y, q.size.unwrap(), q.sdf, q.emoji.is_none()))
            .collect();
        assert_eq!(
            rects,
            [
                (9.5, 19.0, (32.0, 1.0), solid, true),
                (9.5, 32.0, (32.0, 1.0), solid, true),
                (9.5, 20.0, (1.0, 12.0), solid, true),
                (40.5, 20.0, (1.0, 12.0), solid, true),
            ]
        );
    }

    /// A comment followed by its frame on the same page stays one draw call
    /// even when the comment has a colour layer.
    #[test]
    fn frame_quads_join_the_comment_run() {
        let text = DmQuad {
            emoji: Some(tex(5, 0, 0, 8, 8)),
            ..quad(tex(0, 0, 0, 8, 8), 0.0, 0.0)
        };
        let solid = tex(0, 9, 0, SOLID, SOLID);
        let mut quads = vec![quad(tex(0, 0, 9, 8, 8), 0.0, 0.0), text];
        quads.extend(DmQuad::frame(solid, (0.0, 0.0, 8.0, 8.0), 1.0, 0));
        quads.push(quad(tex(0, 0, 18, 8, 8), 0.0, 0.0));
        let runs: Vec<_> = page_runs(&quads).collect();
        assert_eq!(runs, vec![(0, 7, 0, Some(5))]);
    }

    #[test]
    fn shelves_pack_rows_with_a_gap_and_reset() {
        let mut s = Shelves::new(100, 50);
        assert_eq!(s.alloc(40, 10), Some((0, 0)));
        assert_eq!(s.alloc(40, 10), Some((41, 0)));
        // Row full (82 + 40 > 100): a new shelf below the gap.
        assert_eq!(s.alloc(40, 10), Some((0, 11)));
        // Shorter entries reuse a shelf up to 1.5× their height (first of
        // the equally tall ones) ...
        assert_eq!(s.alloc(10, 8), Some((82, 0)));
        // ... a much shorter one opens its own shelf while there is room.
        assert_eq!(s.alloc(10, 4), Some((0, 22)));
        assert_eq!(s.alloc(10, 4), Some((11, 22)));
        // Taller than any shelf, and no room left below (27 + 30 > 50).
        assert_eq!(s.alloc(10, 30), None);
        // The last rows of the page.
        assert_eq!(s.alloc(10, 23), Some((0, 27)));
        // Page full: a short one takes a tall shelf with room after all
        // (shelf 0 is full at x = 93).
        assert_eq!(s.alloc(10, 5), Some((41, 11)));
        assert_eq!(s.alloc(101, 1), None, "wider than the page");
        assert_eq!(s.alloc(0, 1), None);
        s.reset();
        assert_eq!(s.alloc(100, 50), Some((0, 0)), "whole page after reset");
    }

    #[test]
    fn page_runs_merge_consecutive_quads_with_compatible_layers() {
        let q = |page| quad(tex(page, 0, 0, 1, 1), 0.0, 0.0);
        let em = |page, epage| DmQuad {
            emoji: Some(tex(epage, 0, 0, 1, 1)),
            ..q(page)
        };
        let quads = [q(0), em(0, 5), q(0), em(0, 5), em(0, 6), q(1), q(0), q(0)];
        let runs: Vec<_> = page_runs(&quads).collect();
        assert_eq!(
            runs,
            vec![
                (0, 4, 0, Some(5)),
                (4, 1, 0, Some(6)),
                (5, 1, 1, None),
                (6, 2, 0, None),
            ]
        );
        assert_eq!(page_runs(&[]).count(), 0);
    }

    fn thread_cpu_us() -> f64 {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: valid out pointer.
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
        t.tv_sec as f64 * 1e6 + t.tv_nsec as f64 / 1e3
    }

    /// Blocks until `fd` (a sync_file) is readable.
    fn poll_readable(fd: &OwnedFd) {
        use std::os::fd::AsRawFd;
        let mut p = libc::pollfd {
            fd: fd.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd on the stack.
        let n = unsafe { libc::poll(&mut p, 1, 5000) };
        assert_eq!(n, 1, "fence fd not signalled");
    }

    /// Waits for the frame through the fence fd (or the CPU fallback).
    fn finish_frame(c: &mut DmCompositor) {
        match c.fence().expect("fence") {
            Some(fd) => poll_readable(&fd),
            None => println!("no native fence fd: waited on the CPU"),
        }
    }

    /// R8 field of a `w`×`h` entry: the signed distance (texels, + outside)
    /// to a disc of radius `r` at the centre, encoded over `±spread`.
    fn disc(w: i32, h: i32, r: f32, spread: f32) -> Vec<u8> {
        let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
        (0..h)
            .flat_map(|y| {
                (0..w).map(move |x| {
                    let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
                    let d = (dx * dx + dy * dy).sqrt() - r;
                    ((0.5 - d / (2.0 * spread)) * 255.0)
                        .round()
                        .clamp(0.0, 255.0) as u8
                })
            })
            .collect()
    }

    /// Bench: `cargo test --release -p player --lib -- --ignored
    /// --nocapture bench_draw`. Per-frame thread CPU / wall of the draw
    /// variants (86 distance-field quads of 360×64 texels at f = 0.75 from
    /// one atlas page, outlined).
    #[test]
    #[ignore = "needs an EGL device (GPU)"]
    fn bench_draw() {
        type Flush = unsafe extern "system" fn();
        let mut c = DmCompositor::new(4).expect("EGL");
        // SAFETY: prototype of glFinish.
        let finish: Flush =
            unsafe { std::mem::transmute(crate::egl::get_proc_address(c"glFinish")) };
        let (bw, bh) = (360, 64);
        let field = disc(bw, bh, 20.0, 6.0);
        let texs: Vec<_> = (0..120)
            .map(|_| c.upload_r8(bw, bh, bw as usize, &field).unwrap())
            .collect();
        println!("atlas pages for 120 fields: {}", c.atlas_pages());
        for i in 0..4 {
            c.target(i, 2561, 1601).unwrap();
        }
        let quads = |f: usize| -> Vec<DmQuad> {
            (0..86)
                .map(|k| DmQuad {
                    f: 0.75,
                    outline_px: 1.9,
                    ..quad(
                        texs[(k + f / 60) % texs.len()],
                        2561.0 - ((f * 4 + k * 97) % 2900) as f64 + 0.3,
                        f64::from((k % 30) as i32 * 52),
                    )
                })
                .collect()
        };
        let n = 1200;
        for (name, mode) in [
            ("atlas+fence_wait", 0),
            ("atlas+fence_fd", 1),
            ("atlas+fence_fd+poll", 2),
            ("clear-only+fence_wait", 3),
            ("clear-only+fence_fd", 4),
        ] {
            let (mut fd_cpu, mut poll_cpu) = (0.0, 0.0);
            let (c0, w0) = (thread_cpu_us(), std::time::Instant::now());
            for f in 0..n {
                let q = if mode >= 3 { Vec::new() } else { quads(f) };
                let idx = f % 4;
                c.record(idx, &q, 0.75).unwrap();
                if mode == 0 || mode == 3 {
                    c.wait_gpu().unwrap();
                    continue;
                }
                let t = thread_cpu_us();
                let fd = c.fence().unwrap().expect("native fence fd");
                let t2 = thread_cpu_us();
                fd_cpu += t2 - t;
                if mode == 2 {
                    poll_readable(&fd);
                    poll_cpu += thread_cpu_us() - t2;
                }
            }
            // SAFETY: context current on this thread.
            unsafe { finish() };
            let (dc, dw) = (thread_cpu_us() - c0, w0.elapsed().as_secs_f64() * 1e6);
            println!(
                "{name:22} cpu {:6.1} us/frame  wall {:6.1} us/frame  (fence fd {:5.1}, poll {:5.1})",
                dc / n as f64,
                dw / n as f64,
                fd_cpu / n as f64,
                poll_cpu / n as f64,
            );
        }
        for t in texs {
            c.delete(t);
        }
        assert_eq!(c.atlas_pages(), 1, "emptied page kept for reuse");
    }

    /// Needs a GPU with EGL device support: `cargo test -p player --lib --
    /// --ignored dm_compose`. A field that is inside everywhere fills with
    /// the colour times the opacity (premultiplied, channel order, no flip:
    /// rows of the readback are buffer rows), at a fractional x.
    #[test]
    #[ignore = "needs an EGL device (GPU)"]
    fn dm_compose_fills_inside_with_colour_and_opacity() {
        let mut c = DmCompositor::new(1).expect("EGL");
        // A neighbour on the same page first, so the entry is not at (0, 0);
        // odd widths exercise the R8 unpack alignment.
        let filler = vec![0u8; 3 * 3];
        let f0 = c.upload_r8(3, 3, 3, &filler).expect("upload filler");
        let inside = vec![255u8; 5 * 3];
        let t = c.upload_r8(5, 3, 5, &inside).expect("upload");
        assert_eq!((t.page, t.x, t.y), (f0.page, 3 + ATLAS_GAP, 0));
        c.target(0, 8, 6).expect("target");
        let q = DmQuad {
            color: 0xff0000,
            ..quad(t, 1.0, 2.0)
        };
        c.record(0, &[q], 0.5).expect("record");
        finish_frame(&mut c);
        let out = c.read_back(0).expect("read");
        let px = |x: usize, y: usize| &out[(y * 8 + x) * 4..(y * 8 + x) * 4 + 4];
        for (x, y) in [(1, 2), (5, 4)] {
            let p = px(x, y);
            assert!(p[0].abs_diff(128) <= 1 && p[3].abs_diff(128) <= 1, "{p:?}");
            assert_eq!((p[1], p[2]), (0, 0), "{p:?}");
        }
        assert_eq!(px(0, 0), &[0, 0, 0, 0], "cleared transparent");
        assert_eq!(px(6, 2), &[0, 0, 0, 0], "right of the quad");
        assert_eq!(px(1, 5), &[0, 0, 0, 0], "below the quad");
        c.delete(t);
        c.delete(f0);
    }

    /// Solid entries: reserved once per page next to the comment, a frame
    /// drawn from it is exactly one opaque pixel wide in the colour times
    /// the opacity (fractional x: the covered pixel centres), and an
    /// emptied page forgets it.
    #[test]
    #[ignore = "needs an EGL device (GPU)"]
    fn dm_compose_solid_frame() {
        let mut c = DmCompositor::new(1).expect("EGL");
        let t = c.upload_r8(4, 4, 4, &[0u8; 16]).expect("upload");
        let s = c.solid_for(t).expect("solid");
        assert_eq!((s.page, s.size()), (t.page, (SOLID, SOLID)));
        assert_eq!(c.solid_for(t), Some(s), "reserved once");
        c.target(0, 12, 8).expect("target");
        let quads = DmQuad::frame(s, (2.3, 2.0, 6.0, 4.0), 1.0, 0x0066ccff);
        c.record(0, &quads, 1.0).expect("record");
        finish_frame(&mut c);
        let out = c.read_back(0).expect("read");
        let px = |x: usize, y: usize| &out[(y * 12 + x) * 4..(y * 12 + x) * 4 + 4];
        let blue = [0x66, 0xcc, 0xff, 0xff];
        // Outer rectangle x 1.3..9.3, y 1..7: pixel centres in columns
        // 1..=8, rows 1..=6; the sides are columns 1 and 8.
        for x in 1..=8 {
            assert_eq!(px(x, 1), &blue, "top {x}");
            assert_eq!(px(x, 6), &blue, "bottom {x}");
        }
        for y in 2..=5 {
            assert_eq!(px(1, y), &blue, "left {y}");
            assert_eq!(px(8, y), &blue, "right {y}");
            for x in 2..=7 {
                assert_eq!(px(x, y), &[0, 0, 0, 0], "inside {x},{y}");
            }
        }
        assert_eq!(px(0, 3), &[0, 0, 0, 0]);
        assert_eq!(px(9, 3), &[0, 0, 0, 0]);
        assert_eq!(px(5, 0), &[0, 0, 0, 0]);
        assert_eq!(px(5, 7), &[0, 0, 0, 0]);
        c.delete(t);
        let again = c.upload_r8(4, 4, 4, &[0u8; 16]).expect("upload");
        assert_eq!((again.x, again.y), (0, 0), "page reset");
        let s2 = c.solid_for(again).expect("solid");
        assert_ne!((s2.x, s2.y), (0, 0), "reserved again after the reset");
        c.delete(again);
    }

    /// Outline and shadow of a disc (radius 6 texels) at f = 1: the outline
    /// ring is black and opaque outside the fill, the shadow lies towards
    /// the bottom right only; the colour layer replaces the fill colour.
    #[test]
    #[ignore = "needs an EGL device (GPU)"]
    fn dm_compose_outline_shadow_and_colour_layer() {
        let mut c = DmCompositor::new(1).expect("EGL");
        let (w, h) = (24, 24);
        let field = disc(w, h, 6.0, 8.0);
        let t = c.upload_r8(w, h, w as usize, &field).expect("upload");
        c.target(0, 3 * w as u32, h as u32).expect("target");
        // Colour layer: opaque blue (BGRA) inside radius 4.
        let layer: Vec<u8> = (0..h)
            .flat_map(|y| {
                (0..w).flat_map(move |x| {
                    let (dx, dy) = (x as f32 + 0.5 - 12.0, y as f32 + 0.5 - 12.0);
                    if dx * dx + dy * dy < 16.0 {
                        [255, 0, 0, 255]
                    } else {
                        [0, 0, 0, 0]
                    }
                })
            })
            .collect();
        let e = c
            .upload(w, h, 4 * w as usize, &layer)
            .expect("upload layer");
        let at = |x: i32| DmQuad {
            spread: 8.0,
            ..quad(t, f64::from(x), 0.0)
        };
        let quads = [
            DmQuad {
                outline_px: 3.0,
                ..at(0)
            },
            DmQuad {
                shadow_tex: 3.0,
                ..at(w)
            },
            DmQuad {
                emoji: Some(e),
                ..at(2 * w)
            },
        ];
        c.record(0, &quads, 1.0).expect("record");
        finish_frame(&mut c);
        let out = c.read_back(0).expect("read");
        let bw = 3 * w as usize;
        let px = |x: usize, y: usize| &out[(y * bw + x) * 4..(y * bw + x) * 4 + 4];
        // Outline: centre white, 7.5 texels out (inside the 3 px ring)
        // opaque black, 11 out transparent.
        assert_eq!(px(12, 12), &[255, 255, 255, 255]);
        assert_eq!(px(12 + 7, 12), &[0, 0, 0, 255]);
        assert_eq!(px(12 - 8, 12), &[0, 0, 0, 255]);
        assert_eq!(px(12 + 11, 12)[3], 0);
        // Shadow: offset (3, 3), so black below right, nothing above left.
        let s = w as usize;
        assert_eq!(px(s + 12 + 5, 12 + 5), &[0, 0, 0, 255]);
        assert_eq!(px(s + 12 - 7, 12 - 7)[3], 0);
        // Colour layer over the fill: blue inside, white ring around it.
        let e0 = 2 * w as usize;
        assert_eq!(px(e0 + 12, 12), &[0, 0, 255, 255]);
        assert_eq!(px(e0 + 12 + 4, 12), &[255, 255, 255, 255]);
        c.delete(t);
        c.delete(e);
    }

    /// Fills pages, draws across them in an interleaved order (stacking
    /// must follow quad order across runs), resets an emptied page for
    /// reuse, gives an oversized entry its own page and keeps the two
    /// formats on separate pages.
    #[test]
    #[ignore = "needs an EGL device (GPU)"]
    fn dm_compose_atlas_pages_cross_page_and_reuse() {
        let mut c = DmCompositor::new(1).expect("EGL");
        let inside = vec![255u8; 1023 * 1023];
        // 1023 + gap = half a page: four per page.
        let big = |c: &mut DmCompositor| c.upload_r8(1023, 1023, 1023, &inside);
        let page0: Vec<_> = (0..4).map(|_| big(&mut c).unwrap()).collect();
        assert!(page0.iter().all(|t| t.page == 0));
        let g = big(&mut c).unwrap();
        assert_eq!(g.page, 1, "page 0 full: a second page");
        assert_eq!(c.atlas_pages(), 2);
        let rgba = c.upload(2, 2, 8, &[255u8; 16]).unwrap();
        assert_eq!(rgba.page, 2, "colour layers get their own page");

        // Red (page 0), green (page 1) over it, blue (page 0) on top: three
        // runs, the last one wins where all overlap. Quads draw the
        // top-left 4×4 texels of the entries (a shrunk handle).
        c.target(0, 8, 4).expect("target");
        let small = |t: DmTexture, w| DmTexture { w, h: 4, ..t };
        let quads = [
            DmQuad {
                color: 0xff0000,
                ..quad(small(page0[0], 4), 0.0, 0.0)
            },
            DmQuad {
                color: 0x00ff00,
                ..quad(small(g, 4), 2.0, 0.0)
            },
            DmQuad {
                color: 0x0000ff,
                ..quad(small(page0[1], 1), 3.0, 0.0)
            },
        ];
        c.draw(0, &quads, 1.0).expect("draw");
        let out = c.read_back(0).expect("read");
        let px = |x: usize| &out[x * 4..x * 4 + 4];
        assert_eq!(px(1), &[255, 0, 0, 255], "page 0 run");
        assert_eq!(px(2), &[0, 255, 0, 255], "page 1 run over it");
        assert_eq!(px(3), &[0, 0, 255, 255], "page 0 again on top");
        assert_eq!(px(5), &[0, 255, 0, 255]);
        assert_eq!(px(6), &[0, 0, 0, 0]);

        // Emptying page 0 resets it: the next upload lands at its origin.
        for t in page0 {
            c.delete(t);
        }
        let b = c.upload_r8(4, 4, 4, &[255u8; 16]).unwrap();
        assert_eq!((b.page, b.x, b.y), (0, 0, 0), "reused page 0");

        // Wider than a page: its own page, deleted when it empties.
        let wide = ATLAS_PAGE + 10;
        let o = c
            .upload_r8(wide, 2, wide as usize, &vec![0u8; 2 * wide as usize])
            .unwrap();
        assert_eq!(o.page, 3);
        assert_eq!(c.atlas_pages(), 4);
        c.delete(o);
        assert_eq!(c.atlas_pages(), 3, "oversized page dropped");
        c.delete(b);
        c.delete(g);
        c.delete(rgba);
        assert_eq!(c.atlas_pages(), 3, "normal pages kept for reuse");
    }
}
