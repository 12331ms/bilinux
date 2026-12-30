//! `VideoArea`: a `GtkGLArea` that shows mpv's video output.
//!
//! Frame-driving chain (rendering-pipeline.md, hard rule 1):
//!
//! ```text
//! mpv thread   update callback ─► Wakeup::notify: if the `pending` flag was
//!              clear, set it and queue one idle source on the main context
//! main thread  Wakeup::dispatch: clear `pending`, then needs_frame()
//!              ─► true:  queue_render()   (next frame clock cycle renders)
//!              └► false: nothing
//! frame clock  GLArea::render ─► mpv renders into the GLArea's FBO
//! ```
//!
//! A [`VideoArea::connect_next_frame`] callback runs once from `render`
//! (main thread) when that render drew a new mpv frame.
//!
//! [`VideoArea::picture_rect`] is where mpv puts the picture inside the
//! framebuffer (keepaspect letterbox / panscan / stretch,
//! [`mpv_dst_rect_for_mode`]). It is recomputed only on `video-reconfig`
//! ([`VideoArea::on_video_reconfig`]), a framebuffer resize and
//! [`VideoArea::set_aspect_state`]; reading it never queries mpv. Each
//! recompute runs the [`VideoArea::connect_picture_changed`] callback (the
//! danmaku overlay redraws itself; the video is not re-rendered for it).
//!
//! `auto_render` is off, so GTK itself never re-renders the video: other
//! widgets changing (the pause label) only re-composite the existing texture.
//! The only other render trigger is an actual size change of the widget.
//! No tick callback, timer or animation is involved anywhere.

use std::cell::{Cell, OnceCell, RefCell};
use std::ffi::{CStr, c_char, c_void};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use gtk4::{gdk, glib, graphene, prelude::*, subclass::prelude::*};
use player::{Player, VideoRenderer};

use crate::next_frame::NextFrame;
use crate::stats::Stats;

/// mpv's `FLIP_Y` for GLArea framebuffers.
///
/// mpv renders into an FBO top row first in memory (row 0 = image top), which
/// is the convention of textures meant for sampling; on the default
/// framebuffer of a window it must flip, because GL presents row 0 at the
/// bottom. GtkGLArea keeps GL's bottom-up convention for its FBO: when it
/// snapshots, it appends the texture with a vertical flip
/// (`translate(0, height)` + `scale(1, -1)`), exactly like a window's default
/// framebuffer. So mpv has to flip as well (Celluloid passes 1 for the same
/// reason). Verified visually by the user in on-screen check A7.
const FLIP_Y: bool = true;

glib::wrapper! {
    pub struct VideoArea(ObjectSubclass<imp::VideoArea>)
        @extends gtk4::GLArea, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl VideoArea {
    /// A video area that starts playing `uri` once its GL context exists when
    /// `uri` is `Some` and non-empty (VOD / Live pass `None` and load their
    /// stream from `connect_realize`).
    pub fn new(player: &Arc<Player>, uri: Option<&str>, hwdec: &str, stats: &Arc<Stats>) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        // Freshly constructed object: the cells are empty, `set` cannot fail.
        let _ = imp.player.set(Arc::clone(player));
        if let Some(uri) = crate::widgets::video_offload::normalize_initial_uri(uri) {
            let _ = imp.uri.set(uri.to_owned());
        }
        let _ = imp.hwdec.set(hwdec.to_owned());
        let _ = imp.stats.set(Arc::clone(stats));
        obj
    }

    /// Runs `f` once, on the main thread, when the next `render` draws a
    /// new mpv frame (size-change re-renders do not count). Registering
    /// again replaces a callback that has not run.
    pub fn connect_next_frame(&self, f: impl FnOnce() + 'static) {
        self.imp().next_frame.set(f);
    }

    /// Main thread, on `PlayerEvent::VideoReconfig`: re-reads mpv's
    /// `video-out-params` (the only mpv read for the picture rectangle).
    pub fn on_video_reconfig(&self) {
        let imp = self.imp();
        let out = imp.player.get().and_then(|p| VideoOut::read(p));
        if imp.video_out.replace(out) != out {
            tracing::debug!(?out, "GLArea video-out-params");
            imp.update_picture(true);
        }
    }

    /// Runs `f` on the main thread after every recompute of
    /// [`Self::picture_rect`] (video-reconfig with new output parameters,
    /// framebuffer resize, panscan toggle), with whether the change is
    /// discrete rather than a resize. A framebuffer resize may run it
    /// from inside this widget's snapshot. Replaces the previous callback.
    pub fn connect_picture_changed(&self, f: impl Fn(bool) + 'static) {
        *self.imp().picture_changed.borrow_mut() = Some(Rc::new(f));
    }

    pub(crate) fn set_cell_resize_hook(&self, hook: Option<OnCellResized>) {
        *self.imp().cell_resized.borrow_mut() = hook;
    }

    pub fn clear_picture_changed(&self) {
        self.imp().picture_changed.borrow_mut().take();
    }

    /// Updates aspect override, `keepaspect` and `panscan=1` (set by the page
    /// together with mpv properties) and re-renders even while paused.
    pub fn set_aspect_state(&self, override_dar: Option<f64>, keepaspect: bool, fill_crop: bool) {
        let imp = self.imp();
        let stretch = !keepaspect;
        let dar_changed = imp.override_dar.replace(override_dar) != override_dar;
        let stretch_changed = imp.stretch.replace(stretch) != stretch;
        let fill_changed = imp.fill_crop.replace(fill_crop) != fill_crop;
        if dar_changed || stretch_changed || fill_changed {
            imp.update_picture(true);
            if imp.state.borrow().is_some() {
                self.queue_render();
            }
        }
    }

    /// Marks a synchronous layout-tree reparent so `realize` queues an
    /// immediate redraw for the restored GL context even while paused.
    pub(crate) fn set_reparenting(&self, on: bool) {
        self.imp().reparenting.set(on);
    }

    /// Picture rectangle mpv draws, in this widget's logical coordinates
    /// (GtkGLArea stretches its framebuffer over the widget). `None`
    /// without video output parameters or before the first framebuffer
    /// exists: the danmaku overlay then draws nothing. Cached; no mpv read.
    pub fn picture_rect(&self) -> Option<graphene::Rect> {
        let imp = self.imp();
        let px = imp.picture.get()?;
        let (fw, fh) = imp.fb_size.get()?;
        let obj = self.upcast_ref::<gtk4::Widget>();
        Some(to_logical(px, (fw, fh), (obj.width(), obj.height())))
    }

    /// The whole widget, only once a valid video picture is available.
    pub fn cell_rect(&self) -> Option<graphene::Rect> {
        let (width, height) = (self.width(), self.height());
        cell_rect_for(self.picture_rect(), width, height)
    }
}

fn cell_rect_for(
    picture: Option<graphene::Rect>,
    width: i32,
    height: i32,
) -> Option<graphene::Rect> {
    picture?;
    (width > 0 && height > 0).then(|| graphene::Rect::new(0.0, 0.0, width as f32, height as f32))
}
/// mpv `video-out-params` as the VO sees them: `w`/`h` the source size,
/// `dw`/`dh` the display size (pixel aspect applied), both already swapped
/// for a 90° / 270° `rotate` (mpv's `aspect.c` swaps them when the VO
/// rotates; with a rotate filter the params arrive swapped and `rotate` 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VideoOut {
    pub w: i32,
    pub h: i32,
    pub dw: i32,
    pub dh: i32,
}

type OnPictureChanged = Rc<dyn Fn(bool)>;
type OnCellResized = Rc<dyn Fn(bool)>;

impl VideoOut {
    /// `None` when there is no video output (no video, between files).
    /// Reads `video-dec-params` first so an active `video-aspect-override`
    /// does not corrupt the natural dimensions when switching modes while paused.
    fn read(player: &Player) -> Option<Self> {
        Self::read_prefix(player, "video-dec-params")
            .or_else(|| Self::read_prefix(player, "video-out-params"))
    }

    fn read_prefix(player: &Player, prefix: &str) -> Option<Self> {
        let int = |name: &str| {
            player
                .get::<i64>(&format!("{prefix}/{name}"))
                .ok()
                .and_then(|v| i32::try_from(v).ok())
        };
        let (w, h, dw, dh) = (int("w")?, int("h")?, int("dw")?, int("dh")?);
        let rotate = int("rotate").unwrap_or(0);
        Self::new(w, h, dw, dh, rotate)
    }

    pub(crate) fn new(w: i32, h: i32, dw: i32, dh: i32, rotate: i32) -> Option<Self> {
        if w <= 0 || h <= 0 || dw <= 0 || dh <= 0 {
            return None;
        }
        Some(if rotate.rem_euclid(180) == 90 {
            Self {
                w: h,
                h: w,
                dw: dh,
                dh: dw,
            }
        } else {
            Self { w, h, dw, dh }
        })
    }
}

/// Destination rectangle `(x, y, w, h)` in framebuffer pixels where mpv
/// draws `video` into a `window`-sized target, with the options the app
/// uses (`keepaspect=yes`, `panscan` 0 or 1, no zoom / pan / align /
/// unscaled, `monitorpixelaspect=1`, no margins). Mirrors mpv's
/// `video/out/aspect.c` integer behaviour: `aspect_calc_panscan` computes
/// the scaled size in `float` and truncates, `src_dst_split_scaling`
/// centres with `(window − size) × 0.5` truncated (the odd pixel goes
/// right / below) and clamps a cropped (`panscan`) picture to the window.
/// `None` for an empty window.
pub(crate) fn mpv_dst_rect(
    video: VideoOut,
    window: (i32, i32),
    panscan: f32,
) -> Option<(i32, i32, i32, i32)> {
    let (ww, wh) = window;
    if ww <= 0 || wh <= 0 {
        return None;
    }
    let (sw, sh) = scaled_size(video, window, panscan);
    let (x0, x1) = split_scaling(ww, sw);
    let (y0, y1) = split_scaling(wh, sh);
    Some((x0, y0, x1 - x0, y1 - y0))
}

/// Destination rectangle for any of the 5 aspect / scaling modes:
/// - `!keepaspect` (stretch) fills the entire framebuffer;
/// - `override_dar = Some(dar)` overrides display size `dw` to `round(h * dar)`
///   matching mpv's `video-aspect-override`;
/// - otherwise mirrors [`mpv_dst_rect`] with the natural `video` dimensions.
pub(crate) fn mpv_dst_rect_for_mode(
    video: VideoOut,
    window: (i32, i32),
    override_dar: Option<f64>,
    keepaspect: bool,
    panscan: f32,
) -> Option<(i32, i32, i32, i32)> {
    let (ww, wh) = window;
    if ww <= 0 || wh <= 0 {
        return None;
    }
    if !keepaspect {
        return Some((0, 0, ww, wh));
    }
    let effective = match override_dar.filter(|d| d.is_finite() && *d > 0.0) {
        Some(dar) => {
            let dh = video.h.max(1);
            let dw = (f64::from(dh) * dar).round().max(1.0) as i32;
            VideoOut {
                w: video.w,
                h: video.h,
                dw,
                dh,
            }
        }
        None => video,
    };
    mpv_dst_rect(effective, window, panscan)
}

/// mpv `aspect_calc_panscan` (`unscaled` off, monitor PAR 1). The `as i32`
/// casts are C's float → int truncation; the `fheight < h` test is mpv's.
fn scaled_size(v: VideoOut, (ww, wh): (i32, i32), panscan: f32) -> (i32, i32) {
    let mut fwidth = ww;
    let mut fheight = (ww as f32 / v.dw as f32 * v.dh as f32) as i32;
    if fheight > wh || fheight < v.h {
        let tmpw = (wh as f32 / v.dh as f32 * v.dw as f32) as i32;
        if tmpw <= ww {
            fheight = wh;
            fwidth = tmpw;
        }
    }
    let mut area = wh - fheight;
    let mut f_w = f64::from(fwidth) / f64::from(fheight.max(1));
    let mut f_h = 1.0;
    if area == 0 {
        area = ww - fwidth;
        f_w = 1.0;
        f_h = f64::from(fheight) / f64::from(fwidth.max(1));
    }
    let extra = f64::from(area as f32 * panscan);
    (
        (f64::from(fwidth) + extra * f_w) as i32,
        (f64::from(fheight) + extra * f_h) as i32,
    )
}

/// mpv `src_dst_split_scaling` on one axis (zoom 0, scale 1, align 0,
/// pan 0): `(start, end)` clamped to `0..dst`.
fn split_scaling(dst: i32, scaled: i32) -> (i32, i32) {
    let scaled = scaled.max(1);
    let start = ((dst - scaled) as f32 * 0.5) as i32;
    let end = start + scaled;
    (start.max(0), end.min(dst))
}

/// Framebuffer-pixel rectangle → widget logical coordinates, per axis by
/// `widget / framebuffer` (the GLArea texture is stretched over the
/// widget, whatever scale GTK allocated the framebuffer at).
fn to_logical(px: (i32, i32, i32, i32), fb: (i32, i32), widget: (i32, i32)) -> graphene::Rect {
    let sx = f64::from(widget.0) / f64::from(fb.0.max(1));
    let sy = f64::from(widget.1) / f64::from(fb.1.max(1));
    graphene::Rect::new(
        (f64::from(px.0) * sx) as f32,
        (f64::from(px.1) * sy) as f32,
        (f64::from(px.2) * sx) as f32,
        (f64::from(px.3) * sy) as f32,
    )
}

/// State shared between mpv's update callback and the main thread.
struct Wakeup {
    /// Set while an idle dispatch is queued but has not run yet; further mpv
    /// callbacks in that window are coalesced into it.
    pending: AtomicBool,
    /// Created on the main thread; only upgraded there.
    area: glib::SendWeakRef<VideoArea>,
}

impl Wakeup {
    /// Runs on an mpv thread. Only hands off to the main thread; calling mpv
    /// from here is forbidden.
    fn notify(self: &Arc<Self>) {
        if self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let this = Arc::clone(self);
        // An idle source (not MainContext::invoke): mpv calls the callback
        // once synchronously from set_update_callback on the main thread
        // while holding its lock, and invoke would run the handler inline.
        // DEFAULT priority runs before GTK's layout/paint phase, so a
        // queue_render issued here lands in the next frame.
        glib::idle_add_full(glib::Priority::DEFAULT, move || {
            this.dispatch();
            glib::ControlFlow::Break
        });
    }

    /// Runs on the main thread.
    fn dispatch(&self) {
        // Clear first: a callback arriving while we query mpv queues a new
        // dispatch instead of being lost.
        self.pending.store(false, Ordering::Release);
        if let Some(area) = self.area.upgrade() {
            area.imp().on_mpv_update();
        }
    }
}

/// GL entry points, resolved through `eglGetProcAddress` of the system
/// libEGL (GDK uses EGL on Wayland; the same resolver is handed to mpv).
mod gl {
    use super::*;

    pub type GetIntegerv = unsafe extern "system" fn(pname: u32, data: *mut i32);
    type GetString = unsafe extern "system" fn(name: u32) -> *const u8;
    type RawGetProc = unsafe extern "system" fn(name: *const c_char) -> *mut c_void;

    pub const FRAMEBUFFER_BINDING: u32 = 0x8CA6;
    const VENDOR: u32 = 0x1F00;
    const RENDERER: u32 = 0x1F01;
    const VERSION: u32 = 0x1F02;

    struct Egl {
        /// Keeps libEGL loaded so `get_proc` stays valid.
        _lib: libloading::Library,
        get_proc: RawGetProc,
    }

    static EGL: OnceLock<Result<Egl, String>> = OnceLock::new();

    /// Loads libEGL once per process.
    pub fn load() -> Result<(), String> {
        EGL.get_or_init(|| {
            // SAFETY: dlopen of the system libEGL (GDK has loaded it already);
            // eglGetProcAddress has exactly the RawGetProc prototype.
            unsafe {
                let lib = libloading::Library::new("libEGL.so.1")
                    .map_err(|e| format!("load libEGL.so.1: {e}"))?;
                let get_proc = *lib
                    .get::<RawGetProc>(b"eglGetProcAddress\0")
                    .map_err(|e| format!("eglGetProcAddress: {e}"))?;
                Ok(Egl {
                    _lib: lib,
                    get_proc,
                })
            }
        })
        .as_ref()
        .map(|_| ())
        .map_err(Clone::clone)
    }

    /// Resolver handed to mpv. NULL if libEGL is not loaded or the name is
    /// unknown.
    pub fn get_proc_address(name: &CStr) -> *mut c_void {
        match EGL.get() {
            // SAFETY: eglGetProcAddress accepts any NUL-terminated name.
            Some(Ok(egl)) => unsafe { (egl.get_proc)(name.as_ptr()) },
            _ => std::ptr::null_mut(),
        }
    }

    pub fn get_integerv() -> Result<GetIntegerv, String> {
        let p = get_proc_address(c"glGetIntegerv");
        if p.is_null() {
            return Err("glGetIntegerv not found".to_owned());
        }
        // SAFETY: the address of glGetIntegerv, cast to its C prototype.
        Ok(unsafe { std::mem::transmute::<*mut c_void, GetIntegerv>(p) })
    }

    /// `GL_VENDOR / GL_RENDERER / GL_VERSION` of the current context.
    pub fn describe_context() -> String {
        let p = get_proc_address(c"glGetString");
        if p.is_null() {
            return "?".to_owned();
        }
        // SAFETY: the address of glGetString, cast to its C prototype.
        let get_string = unsafe { std::mem::transmute::<*mut c_void, GetString>(p) };
        let s = |name| {
            // SAFETY: a context is current; returns NULL or a static string.
            let p = unsafe { get_string(name) };
            if p.is_null() {
                "?".to_owned()
            } else {
                // SAFETY: non-null and NUL-terminated per the GL spec.
                unsafe { CStr::from_ptr(p.cast()) }
                    .to_string_lossy()
                    .into_owned()
            }
        };
        format!(
            "vendor={:?} renderer={:?} version={:?}",
            s(VENDOR),
            s(RENDERER),
            s(VERSION)
        )
    }
}

/// Everything that only exists while the GL context does.
struct RenderState {
    renderer: VideoRenderer,
    get_integerv: gl::GetIntegerv,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct VideoArea {
        pub(super) player: OnceCell<Arc<Player>>,
        pub(super) uri: OnceCell<String>,
        pub(super) hwdec: OnceCell<String>,
        pub(super) stats: OnceCell<Arc<Stats>>,
        pub(super) state: RefCell<Option<RenderState>>,
        /// Framebuffer size in pixels as reported by GtkGLArea::resize.
        pub(super) fb_size: Cell<Option<(i32, i32)>>,
        /// Last allocation (width, height, scale) seen by size_allocate.
        allocation: Cell<(i32, i32, i32)>,
        pub(super) cell_resized: RefCell<Option<OnCellResized>>,
        loaded: Cell<bool>,
        hwdec_logged: Cell<bool>,
        /// mpv reported a new frame that no `render` has drawn yet.
        frame_due: Cell<bool>,
        /// [`super::VideoArea::connect_next_frame`].
        pub(super) next_frame: NextFrame,
        /// Last `video-out-params` read on `video-reconfig`.
        pub(super) video_out: Cell<Option<VideoOut>>,
        /// Explicit aspect override (16:9 / 4:3) from [`super::VideoArea::set_aspect_state`].
        pub(super) override_dar: Cell<Option<f64>>,
        /// `keepaspect=no` (stretch) from [`super::VideoArea::set_aspect_state`].
        pub(super) stretch: Cell<bool>,
        /// `panscan=1` ([`super::VideoArea::set_aspect_state`]).
        pub(super) fill_crop: Cell<bool>,
        /// True during a synchronous layout-tree reparent.
        pub(super) reparenting: Cell<bool>,
        /// [`mpv_dst_rect_for_mode`] for `video_out` in `fb_size`, framebuffer pixels.
        pub(super) picture: Cell<Option<(i32, i32, i32, i32)>>,
        /// [`super::VideoArea::connect_picture_changed`].
        pub(super) picture_changed: RefCell<Option<OnPictureChanged>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for VideoArea {
        const NAME: &'static str = "BilinuxVideoArea";
        type Type = super::VideoArea;
        type ParentType = gtk4::GLArea;
    }

    impl ObjectImpl for VideoArea {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            // Only queue_render() (driven by mpv) may trigger a render.
            obj.set_auto_render(false);
            // The GLArea context must share with GDK's display context, whose
            // API GDK picks: GTK 4.24 on NVIDIA makes it GLES 3.2, so requiring
            // desktop GL fails. mpv's nvdec interop works on both (verified
            // with headless_probe --gles); the API in use is logged on realize.
            obj.set_allowed_apis(gdk::GLAPI::GL | gdk::GLAPI::GLES);
            obj.set_has_depth_buffer(false);
            obj.set_has_stencil_buffer(false);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }
    }

    impl WidgetImpl for VideoArea {
        fn realize(&self) {
            self.parent_realize();
            let obj = self.obj();
            obj.make_current();
            if let Some(err) = obj.error() {
                tracing::error!(error = %err, "GLArea has no GL context; video disabled");
                return;
            }
            match self.create_state() {
                Ok(state) => {
                    // After create_state: it loads libEGL, which glGetString
                    // is resolved through.
                    tracing::info!(gl = %gl::describe_context(), "GLArea context");
                    self.state.replace(Some(state));
                    let was_loaded = self.loaded.get();
                    if was_loaded
                        && let Some(player) = self.player.get()
                        && player.get::<String>("vid").ok().as_deref() == Some("no")
                        && let Err(e) = player.command("set", &["vid", "auto"])
                    {
                        tracing::debug!(error = %e, "cannot restore video track after reparent");
                    }
                    self.load_once();
                    if self.reparenting.get() || was_loaded {
                        obj.queue_render();
                    }
                }
                Err(e) => tracing::error!(error = %e, "cannot create mpv renderer"),
            }
        }

        fn unrealize(&self) {
            if let Some(state) = self.state.take() {
                // The render context must be freed with its GL context current.
                self.obj().make_current();
                drop(state);
            }
            self.parent_unrealize();
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            // With auto_render off, a new size alone would only stretch the
            // last texture (visible while paused). Re-render once per actual
            // size change; unchanged re-allocations do nothing, so this never
            // follows the display refresh.
            let key = (width, height, self.obj().scale_factor());
            let previous = self.allocation.replace(key);
            if (previous.0, previous.1) != (width, height)
                && let Some(hook) = self.cell_resized.borrow().clone()
            {
                hook(previous.1 != height);
            }
            if previous != key && self.state.borrow().is_some() {
                self.obj().queue_render();
            }
        }
    }

    impl GLAreaImpl for VideoArea {
        fn resize(&self, width: i32, height: i32) {
            self.parent_resize(width, height);
            tracing::debug!(width, height, "GLArea framebuffer resized");
            if self.fb_size.replace(Some((width, height))) != Some((width, height)) {
                self.update_picture(false);
            }
        }

        fn render(&self, _context: &gdk::GLContext) -> glib::Propagation {
            let guard = self.state.borrow();
            let Some(state) = guard.as_ref() else {
                return glib::Propagation::Stop;
            };
            let (width, height) = self.fb_size.get().unwrap_or_else(|| {
                let obj = self.obj();
                let scale = obj.scale_factor();
                (obj.width() * scale, obj.height() * scale)
            });
            let mut fbo = 0;
            // SAFETY: GtkGLArea made its context current and bound its FBO
            // before emitting `render`; `fbo` is a valid out pointer.
            unsafe { (state.get_integerv)(gl::FRAMEBUFFER_BINDING, &mut fbo) };
            // Never block the GTK main thread until the frame's target time:
            // when to draw is decided by mpv's update callback alone.
            let new_frame = self.frame_due.replace(false);
            let rendered = match state.renderer.render(fbo, width, height, FLIP_Y, false) {
                Ok(()) => {
                    if let Some(stats) = self.stats.get() {
                        stats.count_render(width, height);
                    }
                    true
                }
                Err(e) => {
                    tracing::warn!(error = %e, "mpv render failed");
                    false
                }
            };
            drop(guard);
            if rendered && new_frame {
                self.next_frame.fire();
            }
            glib::Propagation::Stop
        }
    }

    impl VideoArea {
        /// Recomputes the cached picture rectangle (reconfig, framebuffer
        /// resize, aspect/panscan/stretch change).
        pub(super) fn update_picture(&self, discrete: bool) {
            let panscan = if self.fill_crop.get() { 1.0 } else { 0.0 };
            let picture = self
                .video_out
                .get()
                .zip(self.fb_size.get())
                .and_then(|(out, fb)| {
                    mpv_dst_rect_for_mode(
                        out,
                        fb,
                        self.override_dar.get(),
                        !self.stretch.get(),
                        panscan,
                    )
                });
            self.picture.set(picture);
            // Cloned out first: the callback may re-enter this widget.
            let changed = self.picture_changed.borrow().clone();
            if let Some(f) = changed {
                f(discrete);
            }
        }

        fn create_state(&self) -> Result<RenderState, String> {
            let obj = self.obj();
            let player = self.player.get().ok_or("VideoArea::new not used")?;
            gl::load()?;
            let get_integerv = gl::get_integerv()?;

            let hwdec = self.hwdec.get().map_or("", String::as_str);
            let wl_display = if hwdec != "no" && hwdec != "nvdec" {
                let display = obj.display();
                let raw = display
                    .downcast_ref::<gdk4_wayland::WaylandDisplay>()
                    .and_then(|d| d.wl_display_raw());
                if raw.is_none() && hwdec.starts_with("vaapi") {
                    tracing::warn!("hwdec=vaapi but GDK is not on Wayland; mpv gets no VA display");
                }
                raw
            } else {
                None
            };

            // SAFETY: make_current() was called in realize and the context
            // is made current again before every render (GtkGLArea) and
            // before the renderer is dropped (unrealize). The wl_display
            // belongs to the GdkDisplay, which outlives every widget.
            let mut renderer =
                unsafe { VideoRenderer::new(player, gl::get_proc_address, wl_display) }
                    .map_err(|e| e.to_string())?;

            let wakeup = Arc::new(Wakeup {
                pending: AtomicBool::new(false),
                area: obj.downgrade().into(),
            });
            renderer.set_update_callback(move || wakeup.notify());
            Ok(RenderState {
                renderer,
                get_integerv,
            })
        }

        fn load_once(&self) {
            if self.loaded.replace(true) {
                return;
            }
            let (Some(player), Some(uri)) = (self.player.get(), self.uri.get()) else {
                return;
            };
            if uri.is_empty() {
                return;
            }
            if let Err(e) = player.load(uri) {
                tracing::error!(error = %e, "cannot start playback");
            }
        }

        /// Main thread, after mpv's update callback fired.
        pub(super) fn on_mpv_update(&self) {
            let obj = self.obj();
            if self.state.borrow().is_none() {
                return;
            }
            obj.make_current();
            if obj.error().is_some() {
                return;
            }
            let new_frame = self
                .state
                .borrow()
                .as_ref()
                .is_some_and(|s| s.renderer.needs_frame());
            if !new_frame {
                return;
            }
            if let Some(stats) = self.stats.get() {
                stats.count_mpv_update();
            }
            self.frame_due.set(true);
            obj.queue_render();
            if !self.hwdec_logged.replace(true) {
                self.log_hwdec();
            }
        }

        fn log_hwdec(&self) {
            let Some(player) = self.player.get() else {
                return;
            };
            let current = player
                .get::<String>("hwdec-current")
                .unwrap_or_else(|_| "unavailable".to_owned());
            if current.ends_with("-copy") || current == "no" {
                tracing::warn!(hwdec_current = %current, "video frames are not zero-copy");
            } else {
                tracing::info!(hwdec_current = %current, "first video frame");
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn load_once_skips_none_or_empty_uri() {
            crate::pin_c_numeric_locale();
            let player = Player::new(&player::PlayerOptions {
                hwdec: "no".into(),
                extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
                ..Default::default()
            })
            .expect("headless player");

            let area_none = VideoArea::default();
            let _ = area_none.player.set(Arc::clone(&player));
            area_none.load_once();
            assert_eq!(player.get::<i64>("playlist-count").unwrap_or(-1), 0);

            let area_empty = VideoArea::default();
            let _ = area_empty.player.set(Arc::clone(&player));
            let _ = area_empty.uri.set(String::new());
            area_empty.load_once();
            assert_eq!(player.get::<i64>("playlist-count").unwrap_or(-1), 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{VideoOut, cell_rect_for, mpv_dst_rect, mpv_dst_rect_for_mode, to_logical};

    #[test]
    fn mode_rect_handles_override_ratios_stretch_and_fill_crop() {
        let hd = out(1920, 1080, 1920, 1080);
        // Forced 4:3 on a 16:9 video in a 1920x1080 window -> pillarboxed 1440x1080.
        assert_eq!(
            mpv_dst_rect_for_mode(hd, (1920, 1080), Some(4.0 / 3.0), true, 0.0),
            Some((240, 0, 1440, 1080))
        );
        // Forced 16:9 on a 4:3 video in a 1920x1080 window -> fills 1920x1080.
        let sd = out(640, 480, 640, 480);
        assert_eq!(
            mpv_dst_rect_for_mode(sd, (1920, 1080), Some(16.0 / 9.0), true, 0.0),
            Some((0, 0, 1920, 1080))
        );
        // Stretch (`keepaspect = false`) fills any non-matching window without cropping.
        assert_eq!(
            mpv_dst_rect_for_mode(hd, (1000, 1000), None, false, 0.0),
            Some((0, 0, 1000, 1000))
        );
        // FillCrop (`panscan = 1.0`) also fills the window.
        assert_eq!(
            mpv_dst_rect_for_mode(hd, (1000, 1000), None, true, 1.0),
            Some((0, 0, 1000, 1000))
        );
        // Auto (`override = None, keepaspect = true, panscan = 0.0`) letterboxes.
        assert_eq!(
            mpv_dst_rect_for_mode(hd, (1000, 1000), None, true, 0.0),
            Some((0, 219, 1000, 562))
        );
        // Degenerate window returns None even for Stretch.
        assert_eq!(mpv_dst_rect_for_mode(hd, (0, 1000), None, false, 0.0), None);
    }

    #[test]
    fn full_cell_requires_a_picture_and_positive_allocation() {
        let picture = gtk4::graphene::Rect::new(100.0, 0.0, 600.0, 1000.0);
        let cell = cell_rect_for(Some(picture), 1600, 1000).unwrap();
        assert_eq!(
            (cell.x(), cell.y(), cell.width(), cell.height()),
            (0.0, 0.0, 1600.0, 1000.0)
        );
        assert!(cell_rect_for(None, 1600, 1000).is_none());
        for (w, h) in [(0, 1000), (1600, 0), (-1, 1000), (1600, -1)] {
            assert!(cell_rect_for(Some(picture), w, h).is_none());
        }
    }

    fn out(w: i32, h: i32, dw: i32, dh: i32) -> VideoOut {
        VideoOut::new(w, h, dw, dh, 0).expect("video")
    }

    fn hd() -> VideoOut {
        out(1920, 1080, 1920, 1080)
    }

    #[test]
    fn widescreen_letterbox_and_pillarbox() {
        // Wider window: pillarbox, 1000 / 1080 × 1920 = 1777.8 truncated,
        // (2000 − 1777) / 2 = 111.5 truncated.
        assert_eq!(
            mpv_dst_rect(hd(), (2000, 1000), 0.0),
            Some((111, 0, 1777, 1000))
        );
        // Taller window: letterbox, 562.5 → 562, (1000 − 562) / 2 = 219.
        assert_eq!(
            mpv_dst_rect(hd(), (1000, 1000), 0.0),
            Some((0, 219, 1000, 562))
        );
        // Exact fit.
        assert_eq!(
            mpv_dst_rect(hd(), (1920, 1080), 0.0),
            Some((0, 0, 1920, 1080))
        );
    }

    #[test]
    fn four_by_three_pillarbox() {
        let v = out(640, 480, 640, 480);
        assert_eq!(
            mpv_dst_rect(v, (1920, 1080), 0.0),
            Some((240, 0, 1440, 1080))
        );
    }

    #[test]
    fn anamorphic_uses_display_size() {
        // 720×576 stored, 16:9 displayed: fills a 16:9 window.
        let pal = out(720, 576, 1024, 576);
        assert_eq!(
            mpv_dst_rect(pal, (1920, 1080), 0.0),
            Some((0, 0, 1920, 1080))
        );
        // 320×240 with SAR 4:3 (mpv reports dw 426): 1000 / 426 × 240 = 563.4.
        let sar = out(320, 240, 426, 240);
        assert_eq!(
            mpv_dst_rect(sar, (1000, 1000), 0.0),
            Some((0, 218, 1000, 563))
        );
    }

    #[test]
    fn odd_sizes_truncate_like_mpv() {
        // 1001 / 1920 × 1080 = 563.06 → 563 is below the source height, so
        // mpv tries the height fit: 563 / 1080 × 1920 = 1000.9 → 1000 fits.
        // The spare pixel goes right ((1001 − 1000) × 0.5 truncates to 0).
        assert_eq!(
            mpv_dst_rect(hd(), (1001, 563), 0.0),
            Some((0, 0, 1000, 563))
        );
        // 500 / 1080 × 1920 = 888.9 → 888; (1281 − 888) × 0.5 = 196.5 → 196.
        assert_eq!(
            mpv_dst_rect(hd(), (1281, 500), 0.0),
            Some((196, 0, 888, 500))
        );
        // One-pixel window still gives a non-empty rectangle.
        assert_eq!(mpv_dst_rect(hd(), (1, 1), 0.0), Some((0, 0, 1, 1)));
    }

    #[test]
    fn zero_sizes_have_no_picture() {
        assert_eq!(mpv_dst_rect(hd(), (0, 500), 0.0), None);
        assert_eq!(mpv_dst_rect(hd(), (500, 0), 0.0), None);
        assert_eq!(mpv_dst_rect(hd(), (-1, 500), 0.0), None);
        assert_eq!(VideoOut::new(0, 1080, 1920, 1080, 0), None);
        assert_eq!(VideoOut::new(1920, 1080, 1920, 0, 0), None);
    }

    #[test]
    fn rotation_swaps_axes() {
        let swapped = Some(out(240, 320, 240, 426));
        assert_eq!(VideoOut::new(320, 240, 426, 240, 90), swapped);
        assert_eq!(VideoOut::new(320, 240, 426, 240, 270), swapped);
        assert_eq!(VideoOut::new(320, 240, 426, 240, -90), swapped);
        assert_eq!(
            VideoOut::new(320, 240, 426, 240, 180),
            Some(out(320, 240, 426, 240))
        );
        let portrait = VideoOut::new(1920, 1080, 1920, 1080, 90).expect("video");
        assert_eq!(
            mpv_dst_rect(portrait, (1920, 1080), 0.0),
            Some((656, 0, 607, 1080))
        );
    }

    #[test]
    fn panscan_crops_to_the_window() {
        // Cropped to fill: the picture overhangs and is clamped to the window.
        assert_eq!(
            mpv_dst_rect(hd(), (1000, 1000), 1.0),
            Some((0, 0, 1000, 1000))
        );
        // Detail page lock: cell within a grid step of 16:9.
        assert_eq!(
            mpv_dst_rect(hd(), (1922, 1080), 1.0),
            Some((0, 0, 1922, 1080))
        );
    }

    #[test]
    fn logical_rect_at_fractional_scale() {
        // 1000×600 logical at scale 1.5; the picture is ideally
        // (0, 18.75, 1000, 562.5). Whatever scale GTK sizes the framebuffer
        // at, the logical rectangle is within one device pixel of that.
        let widget = (1000, 600);
        for fb in [(2000, 1200), (1500, 900)] {
            let px = mpv_dst_rect(hd(), fb, 0.0).expect("rect");
            let r = to_logical(px, fb, widget);
            let device = 1.0 / 1.5;
            assert!(r.x().abs() < 1e-6, "{fb:?}");
            assert!((r.width() - 1000.0).abs() < 1e-3, "{fb:?}");
            assert!((r.y() - 18.75).abs() <= device, "{fb:?} y {}", r.y());
            assert!(
                (r.height() - 562.5).abs() <= device,
                "{fb:?} h {}",
                r.height()
            );
        }
        // Integer scale 2: exact halves of mpv's pixels.
        let r = to_logical((0, 37, 2000, 1125), (2000, 1200), widget);
        assert_eq!(
            (r.x(), r.y(), r.width(), r.height()),
            (0.0, 18.5, 1000.0, 562.5)
        );
    }
}
