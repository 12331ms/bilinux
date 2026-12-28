//! `VideoView`: shows frames from `player::RenderThread` as dmabuf textures,
//! meant to sit inside a `GtkGraphicsOffload` so GTK hands the buffer to the
//! compositor as a Wayland subsurface (video path 2).
//!
//! Frame-driving chain (rendering-pipeline.md, hard rule 1):
//!
//! ```text
//! mpv thread     update callback ─► wakes the render thread
//! render thread  needs_frame() ─► render into a free dmabuf slot ─► EGL fence
//!                ─► OffloadSink::deliver: store the frame in the mailbox; if no
//!                   dispatch is queued, queue one idle source on the main context
//! main thread    Mailbox::dispatch ─► GdkDmabufTexture (XB24, opaque) whose
//!                release returns the slot ─► queue_draw() on this widget only
//! ```
//!
//! A [`VideoView::connect_next_frame`] callback runs once from that dispatch,
//! on the main thread, when a new frame is attached.
//!
//! No tick callback, timer or animation is involved. When offload succeeds,
//! the subsurface node produces no damage, so GSK only commits the parent
//! surface instead of re-rendering the window.
//!
//! Offload conditions this widget takes care of (research/path2-dmabuf-offload.md §4):
//! - the snapshot is exactly one texture node;
//! - its rectangle is integral in both logical and device pixels for the
//!   surface's fractional scale (see [`align`]); the buffer is allocated at
//!   exactly that device size, so the compositor never rescales it;
//! - the texture format is opaque (`XB24`), so the subsurface may go below the
//!   window when widgets (the pause label) are drawn on top. No black
//!   background: niri has no single-pixel-buffer support.
//!
//! The GTK buffer normally covers the picture only (see [`picture_area`]);
//! full-cell danmaku with own subsurfaces also uses a full-cell GTK buffer,
//! so the offload hole exposes danmaku in the bars. The parent
//! `GraphicsOffload` supplies the remaining CSS background. Every
//! frame stays offloadable, including stale ones mid-drag: GSK 4.24 skips
//! damage for a subsurface node whose subsurface holds a texture, so a
//! composited frame followed by an offloaded one left old pixels behind.
//!
//! Own presentation (default `--video-path surface`): while no GTK content
//! covers the video, frames bypass GTK and go to the view's own subsurface
//! ([`crate::widgets::video_surface`]) instead, using the exact same aligned
//! buffer geometry as GTK offload so switching never shifts the picture or
//! reallocates dmabuf slots. [`VideoView::set_own`] switches between the two
//! (driven by `crate::presentation`); a switch re-renders the current frame
//! once and completes when that frame arrives:
//! - to own: the frame is committed to the own subsurface (above GTK's
//!   surface) first, then the GTK texture is dropped;
//! - to GTK: the frame becomes the GTK texture, and the own subsurface is
//!   unmapped after the GTK frame that shows it (`after-paint`, with a bounded
//!   one-shot fallback if the occluded toplevel's frame clock is stalled).
//!
//! Either way the hooks set with [`VideoView::set_presentation_hooks`] hear
//! about it. A failure of the own subsurface (dmabuf rejected, protocol
//! error) switches this view to GTK presentation for good.

use std::cell::{Cell, OnceCell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gtk4::gdk::prelude::*;
use gtk4::glib::translate::{FromGlibPtrFull, ToGlibPtr};
use gtk4::{gdk, glib, graphene, prelude::*, subclass::prelude::*};
use player::{Frame, FrameRelease, FrameSink, Player, RenderThread, RenderThreadOptions};

use crate::next_frame::NextFrame;
use crate::stats::Stats;
use crate::widgets::dm_surface::DmGeom;
use crate::widgets::video_surface::{self, AttachOutcome, Placement, Rect, VideoSurface};
use wayland_client::protocol::wl_surface::WlSurface;

/// Normalize an optional startup URI: `None` and empty strings mean the
/// caller (VOD / Live) loads its stream explicitly on `connect_realize`.
pub(crate) fn normalize_initial_uri(uri: Option<&str>) -> Option<&str> {
    uri.filter(|u| !u.is_empty())
}

glib::wrapper! {
    pub struct VideoView(ObjectSubclass<imp::VideoView>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl VideoView {
    /// A video view that starts playing `uri` once it is realized when `uri`
    /// is `Some` and non-empty (VOD / Live pass `None` and load their stream
    /// from `connect_realize`). `own`: the own-subsurface presentation may be
    /// used ([`Self::set_own`]).
    ///
    /// The render thread is started here, before the widget is put into a
    /// window, so that a failure (no suitable EGL device, no dmabuf export,
    /// a buffer format GDK cannot import) can still be answered by choosing
    /// another video path instead of showing a black window.
    pub fn new(
        player: &Arc<Player>,
        uri: Option<&str>,
        hwdec: &str,
        stats: &Arc<Stats>,
        own: bool,
    ) -> Result<Self, String> {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        // Freshly constructed object: the cells are empty, `set` cannot fail.
        let _ = imp.player.set(Arc::clone(player));
        if let Some(uri) = normalize_initial_uri(uri) {
            let _ = imp.uri.set(uri.to_owned());
        }
        let _ = imp.hwdec.set(hwdec.to_owned());
        let _ = imp.stats.set(Arc::clone(stats));
        imp.own_supported.set(own);
        // Closed until [`begin_presentation`] (VOD / Live) or `kick_vo_present`
        // on FileLoaded (CLI). Must be set before [`start`]: the render thread
        // can deliver a frame before `PlayerPage` calls [`hold_frames`].
        imp.present.set(false);
        imp.start()?;
        Ok(obj)
    }

    /// Drop frames until [`begin_presentation`]: VOD / Live reload or startup
    /// frames must not flash before the active stream reaches playback-restart.
    pub fn hold_frames(&self) {
        let imp = self.imp();
        imp.present.set(false);
        imp.published.set(false);
        imp.clear_pending_presentation();
        imp.reset_texture_state();
        if let Some(own) = imp.own.borrow().as_ref() {
            own.clear();
        }
        // Nothing is on screen on either side now: a pending switch is done
        // (this also completes a switch to GTK that waited for a paint, so
        // the release is not cancelled before).
        imp.settle_presentation();
    }

    /// Push VO size after `loadfile` / `Reloaded`; does **not** show frames
    /// (VOD keeps [`hold_frames`] until [`begin_presentation`]).
    pub fn reconfigure_vo(&self) {
        let imp = self.imp();
        imp.clear_logged_geometry();
        imp.apply_vo_and_redraw(self);
    }

    /// VOD: called on `playback-restart`; waits until the view is mapped with
    /// a non-zero allocation (detail re-entry often fires mpv events first).
    pub fn schedule_presentation(&self) {
        self.imp().schedule_presentation(self);
    }

    /// After the view is mapped and sized, allow frames and refresh the VO.
    pub fn begin_presentation(&self) {
        let imp = self.imp();
        imp.clear_pending_presentation();
        imp.present.set(true);
        tracing::info!(
            width = self.width(),
            height = self.height(),
            "video presentation begun (playback-restart)"
        );
        self.reconfigure_vo();
    }

    /// Updates the effective picture DAR and whether the picture fills the
    /// aligned cell (crop-to-fill or stretch). `force_redraw` asks the render
    /// thread to re-render the current frame even when geometry is unchanged
    /// (for example switching between crop-to-fill and stretch while paused).
    pub fn set_aspect_state(&self, dar: Option<f64>, fills_cell: bool, force_redraw: bool) {
        let imp = self.imp();
        let dar_changed = imp.picture_aspect.replace(dar) != dar;
        let fill_changed = imp.fill_crop.replace(fills_cell) != fills_cell;
        if dar_changed || fill_changed || force_redraw {
            imp.apply_vo_size(true);
            imp.notify_geometry(true);
            imp.own_sync();
            self.queue_draw();
        }
    }

    /// Guards a synchronous reparent into a rebuilt layout tree so `unrealize`
    /// keeps the render thread, mailbox and loaded playback state alive.
    pub(crate) fn set_reparenting(&self, on: bool) {
        self.imp().reparenting.set(on);
    }

    /// Temporarily defer `RenderThread::resize` during a smooth external layout
    /// transition (such as `VerticalTabBar` expand/collapse) so Wayland
    /// `wp_viewport` / stale-buffer scaling handles intermediate frames without
    /// reallocating dmabuf slots at display refresh rate. Releasing deferral
    /// (`true -> false`) synchronizes the render thread buffer size once.
    pub fn set_resize_deferred(&self, deferred: bool) {
        let imp = self.imp();
        if imp.resize_deferred.replace(deferred) == deferred {
            return;
        }
        if !deferred {
            imp.apply_vo_size(false);
            imp.own_sync();
            if imp.has_texture() {
                self.queue_draw();
            }
        }
    }

    /// Runs `f` once, on the main thread, when the next new video frame is
    /// attached (from the mailbox dispatch; held frames do not count).
    /// Registering again replaces a callback that has not run.
    pub fn connect_next_frame(&self, f: impl FnOnce() + 'static) {
        self.imp().next_frame.set(f);
    }

    /// Fired from `size_allocate` when the allocated size changes, with
    /// whether the height changed. The callback must not write paned
    /// positions (that runs from a HIGH_IDLE on the page).
    pub fn set_on_cell_resized(&self, f: Rc<dyn Fn(bool)>) {
        *self.imp().on_cell_resized.borrow_mut() = Some(f);
    }

    pub fn clear_on_cell_resized(&self) {
        *self.imp().on_cell_resized.borrow_mut() = None;
        *self.imp().on_next_allocate.borrow_mut() = None;
    }

    /// One-shot: fired from the next `size_allocate` (any size), then
    /// dropped. Lets the page wait for a relayout it caused (fullscreen
    /// exit restores siblings; an idle queued right away would still see
    /// the fullscreen allocation). Same rule as `set_on_cell_resized`:
    /// the callback must not write paned positions.
    pub fn set_on_next_allocate(&self, f: Rc<dyn Fn()>) {
        *self.imp().on_next_allocate.borrow_mut() = Some(f);
    }

    pub fn clear_on_next_allocate(&self) {
        *self.imp().on_next_allocate.borrow_mut() = None;
    }

    /// The own-subsurface presentation is available (requested at
    /// construction and not failed).
    pub(crate) fn own_supported(&self) -> bool {
        self.imp().own_active()
    }

    /// Switches between own (`true`) and GTK presentation; see the module
    /// docs. No-op when unsupported or already targeted.
    pub(crate) fn set_own(&self, on: bool) {
        self.imp().set_own(on);
    }

    /// Gives up the own presentation for this view's life (e.g. the danmaku
    /// subsurface failed): GTK presentation at once.
    pub(crate) fn fail_own(&self, reason: &str) {
        self.imp().fail_own(reason);
    }

    /// `on_presented(own)` runs when a switch completed; `on_failed` when
    /// the own presentation failed for good (not after [`Self::fail_own`]).
    pub(crate) fn set_presentation_hooks(
        &self,
        on_presented: Rc<dyn Fn(bool)>,
        on_failed: Rc<dyn Fn()>,
    ) {
        let imp = self.imp();
        *imp.on_presented.borrow_mut() = Some(on_presented);
        *imp.on_failed.borrow_mut() = Some(on_failed);
    }

    /// Called once on the GTK thread when even GTK dmabuf presentation fails.
    pub fn set_on_fatal_error(&self, f: Option<Rc<dyn Fn(String)>>) {
        *self.imp().on_fatal_error.borrow_mut() = f;
    }

    pub(crate) fn teardown(&self) {
        self.imp().torn_down.set(true);
        self.set_on_fatal_error(None);
    }

    pub(crate) fn clear_presentation_hooks(&self) {
        let imp = self.imp();
        imp.on_presented.borrow_mut().take();
        imp.on_failed.borrow_mut().take();
    }

    /// The last new frame went to the own subsurface (not through a GTK
    /// paint).
    pub(crate) fn last_frame_own(&self) -> bool {
        self.imp().last_frame_own.get()
    }

    /// The own video subsurface's `wl_surface` while it exists (created at
    /// map, unmapped until it gets a frame), for the danmaku subsurface to
    /// stack above.
    pub(crate) fn own_video_surface(&self) -> Option<WlSurface> {
        self.imp().own.borrow().as_ref().map(|s| s.wl_surface())
    }

    /// Display aspect of the picture when it fills an output (keep-aspect
    /// fit), `None` when it covers the whole view (unknown DAR, or cropped
    /// to fill).
    pub(crate) fn fullscreen_aspect(&self) -> Option<f64> {
        let imp = self.imp();
        imp.picture_aspect.get().filter(|_| !imp.fill_crop.get())
    }

    /// [`Self::picture_rect`] in toplevel surface coordinates (logical px)
    /// with the surface scale.
    pub(crate) fn own_picture(&self) -> Option<DmGeom> {
        let imp = self.imp();
        let g = imp.picture_geometry()?;
        Some(g.dm_geom())
    }

    /// The aligned cell in toplevel surface coordinates, independent of
    /// the picture DAR and the current presentation.
    pub(crate) fn own_cell(&self) -> Option<DmGeom> {
        Some(self.imp().cell_geometry()?.dm_geom())
    }

    /// Keep GTK's offload hole over the full cell when own subsurfaces
    /// are available. Danmaku visibility never changes this setting.
    pub(crate) fn set_offload_full_cell(&self, on: bool) {
        let imp = self.imp();
        if imp.offload_full_cell.replace(on) == on {
            return;
        }
        imp.apply_vo_size(false);
        imp.own_sync();
        if imp.has_texture() {
            self.queue_draw();
        }
    }

    /// Geometry changes in every presentation, including GTK-only paths.
    /// Callbacks stored on the view must capture weak references.
    pub(crate) fn set_geometry_listener(&self, f: Option<Rc<dyn Fn(bool)>>) {
        *self.imp().geometry_listener.borrow_mut() = f;
    }

    /// `f` runs after the own subsurface is created or moved / resized (or
    /// the picture inside it changed), and just before it is removed.
    pub(crate) fn set_own_listener(&self, f: Option<Rc<dyn Fn()>>) {
        *self.imp().own_listener.borrow_mut() = f;
    }

    /// Picture rectangle in this widget's logical coordinates, regardless
    /// of the buffer size used for GTK offload.
    pub fn picture_rect(&self) -> Option<graphene::Rect> {
        Some(self.imp().picture_geometry()?.rect())
    }

    /// The aligned full cell in this widget's logical coordinates.
    pub fn cell_rect(&self) -> Option<graphene::Rect> {
        Some(self.imp().cell_geometry()?.rect())
    }
}

impl Geometry {
    fn dm_geom(self) -> DmGeom {
        let g = self;
        let a = g.aligned;
        DmGeom {
            x: g.origin.0 + a.x,
            y: g.origin.1 + a.y,
            w: a.width,
            h: a.height,
            scale: g.scale,
        }
    }

    fn rect(self) -> graphene::Rect {
        let a = self.aligned;
        graphene::Rect::new(a.x as f32, a.y as f32, a.width as f32, a.height as f32)
    }
}

fn offload_uses_cell(full_cell: bool, own_active: bool) -> bool {
    full_cell && own_active
}

/// Whether `apply_vo_size` should skip `RenderThread::resize` during an active
/// external layout transition. Always allows the very first buffer allocation
/// (`current_buffer.is_none()`) so a newly mounted tab can still produce its
/// initial frame, while suppressing intermediate reallocations until release.
fn should_defer_resize(
    resize_deferred: bool,
    current_buffer: Option<(u32, u32)>,
    next_buffer: (u32, u32),
) -> bool {
    resize_deferred && current_buffer.is_some_and(|cur| cur != next_buffer)
}

/// Whether the widget's surface-space origin moved relative to the last
/// observed position. Non-finite coordinates never trigger an update.
fn origin_changed(prev: Option<(f64, f64)>, current: (f64, f64)) -> bool {
    if !current.0.is_finite() || !current.1.is_finite() {
        return false;
    }
    match prev {
        None => true,
        Some((px, py)) => (px - current.0).abs() > 1e-6 || (py - current.1).abs() > 1e-6,
    }
}

/// Action taken in `GdkFrameClock::layout` when a sibling layout change moves
/// the widget without invoking `size_allocate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LayoutOriginAction {
    origin_updated: bool,
    notify_geometry: bool,
    queue_draw: bool,
}

fn plan_layout_origin_update(
    prev: Option<(f64, f64)>,
    current: Option<(f64, f64)>,
    has_texture: bool,
) -> LayoutOriginAction {
    let Some(origin) = current else {
        return LayoutOriginAction {
            origin_updated: false,
            notify_geometry: false,
            queue_draw: false,
        };
    };
    if !origin_changed(prev, origin) {
        return LayoutOriginAction {
            origin_updated: false,
            notify_geometry: false,
            queue_draw: false,
        };
    }
    LayoutOriginAction {
        origin_updated: true,
        notify_geometry: true,
        queue_draw: has_texture,
    }
}

/// DAR passed into `Placement` for stale-buffer scaling on the own video
/// subsurface: `None` when the picture already fills the cell (crop-to-fill or
/// stretch), so stale frames are not mistakenly cropped as letterboxed.
fn placement_dar(picture_aspect: Option<f64>, fills_cell: bool) -> Option<f64> {
    picture_aspect.filter(|_| !fills_cell)
}

/// Computes the aligned buffer geometry shared by GTK offload and own
/// subsurface presentation so switching never moves or rescales the picture
/// and never reallocates render-thread dmabuf slots.
fn compute_offload_geometry(
    origin: (f64, f64),
    size: (f64, f64),
    scale: f64,
    picture_aspect: Option<f64>,
    fills_cell: bool,
    full_cell: bool,
    own_active: bool,
) -> Option<Geometry> {
    let aligned = if offload_uses_cell(full_cell, own_active) {
        align(origin, size, scale)?
    } else {
        picture_area(
            origin,
            size,
            scale,
            placement_dar(picture_aspect, fills_cell),
        )?
    };
    Some(Geometry {
        aligned,
        origin,
        scale,
    })
}

/// Builds the own video subsurface [`Placement`] directly from the unified
/// [`Geometry`] used by GTK offload.
fn placement_for(
    geometry: Geometry,
    picture_aspect: Option<f64>,
    fills_cell: bool,
    uses_cell: bool,
) -> Placement {
    let a = geometry.aligned;
    Placement {
        rect: Rect {
            x: (geometry.origin.0 + a.x).round() as i32,
            y: (geometry.origin.1 + a.y).round() as i32,
            width: a.width.round() as i32,
            height: a.height.round() as i32,
        },
        buffer: a.buffer,
        dar: uses_cell
            .then(|| placement_dar(picture_aspect, fills_cell))
            .flatten(),
    }
}

/// Bounded one-shot fallback timeout for `own -> GTK` handoff when the
/// compositor throttles `wl_surface.frame` on an occluded fullscreen toplevel.
const OWN_RELEASE_FALLBACK: Duration = Duration::from_millis(50);

/// Threshold above which a completed `own -> GTK` handoff logs at `warn`.
const SLOW_SWITCH_WARN: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReleaseReason {
    AfterPaint,
    FallbackTimeout,
    NoFrameClock,
}

fn switch_is_slow(reason: ReleaseReason, elapsed: Option<Duration>) -> bool {
    reason == ReleaseReason::FallbackTimeout || elapsed.is_some_and(|d| d > SLOW_SWITCH_WARN)
}

/// Pure presentation-handoff state shared by [`imp::VideoView`] and unit tests.
///
/// `own_presented` remains `true` throughout `own -> GTK` until the own
/// subsurface is actually cleared, so a mid-handoff reversal back to `own`
/// cancels the pending release and keeps the attached subsurface without
/// clearing or flickering.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct HandoffState {
    own_target: bool,
    own_presented: bool,
    release_armed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HandoffRequest {
    cancel_release: bool,
    already_presented: bool,
}

impl HandoffState {
    /// Requests switching to `own` (`true`) or GTK (`false`). Returns `None`
    /// when `own_target` already equals `on`.
    fn request(&mut self, on: bool) -> Option<HandoffRequest> {
        if self.own_target == on {
            return None;
        }
        self.own_target = on;
        let cancel_release = on && std::mem::replace(&mut self.release_armed, false);
        Some(HandoffRequest {
            cancel_release,
            already_presented: self.own_presented == on,
        })
    }

    /// A frame arrived on the GTK path while `own_target == false`. Returns
    /// `true` iff the caller must arm `release_own_after_paint` now; later
    /// frames arriving before release finishes return `false` so the one-shot
    /// fallback timer is never reset.
    fn on_gtk_frame(&mut self) -> bool {
        if self.own_presented && !self.release_armed {
            self.release_armed = true;
            true
        } else {
            false
        }
    }

    /// Completes an `own -> GTK` release. Returns `Some(nudge_redraw)` if a
    /// release was pending (or `own_presented` was true); `None` if already
    /// finished.
    fn finish_release(&mut self, reason: ReleaseReason) -> Option<bool> {
        if !self.own_presented && !self.release_armed {
            return None;
        }
        self.release_armed = false;
        self.own_presented = false;
        Some(reason == ReleaseReason::FallbackTimeout)
    }

    /// A frame was attached to the own subsurface. Returns `true` iff this
    /// completed a `GTK -> own` switch.
    fn on_own_frame(&mut self) -> bool {
        if !self.own_presented {
            self.own_presented = true;
            self.release_armed = false;
            true
        } else {
            false
        }
    }

    /// The own subsurface was torn down (unmap / unrealize). Returns `true`
    /// iff a pending `own -> GTK` release should now report `presented(false)`.
    fn on_drop_own(&mut self) -> bool {
        if std::mem::replace(&mut self.release_armed, false) {
            self.own_presented = false;
            true
        } else {
            false
        }
    }

    /// Completes any pending switch immediately without waiting for a frame.
    fn settle(&mut self, own_active: bool) -> Option<bool> {
        let target = self.own_target && own_active;
        if self.own_presented == target && !self.release_armed {
            return None;
        }
        self.release_armed = false;
        self.own_presented = target;
        Some(target)
    }

    /// Own presentation failed permanently.
    fn fail(&mut self) {
        self.own_target = false;
        self.own_presented = false;
        self.release_armed = false;
    }
}

struct OwnRelease {
    clock: gdk::FrameClock,
    after_paint: glib::SignalHandlerId,
    fallback: Option<glib::SourceId>,
}

type OnFatalError = Rc<dyn Fn(String)>;

/// [`VideoView::set_presentation_hooks`]: `f(own)` after a switch.
type OnPresented = Rc<dyn Fn(bool)>;

/// [`VideoView::set_on_cell_resized`]: `f(height_changed)`.
type OnCellResized = Rc<dyn Fn(bool)>;
type OnGeometryChanged = Rc<dyn Fn(bool)>;
type OwnGeometry = (Placement, Option<DmGeom>, Option<DmGeom>);

/// Where the video texture ends up, for the offload sanity log.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Geometry {
    pub aligned: Aligned,
    /// Widget origin in surface coordinates.
    pub origin: (f64, f64),
    pub scale: f64,
}

/// Texture rectangle and buffer size for one allocation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Aligned {
    /// Rectangle in widget coordinates.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Buffer size in device pixels (= width/height × scale, exact).
    pub buffer: (u32, u32),
}

/// Shrinks the widget's area to the largest rectangle whose edges, in
/// surface coordinates, are integers both in logical pixels and after
/// multiplying by `scale`.
///
/// `origin` is the widget's top-left corner in surface coordinates. Wayland
/// fractional scales are multiples of 1/120, so `p × scale` is an integer for
/// integer `p` iff `p` is a multiple of `q = 120 / gcd(scale × 120, 120)`
/// (q = 2 for 1.5, 4 for 1.25, 1 for integer scales). Edges are rounded
/// inwards to multiples of `q`.
pub(crate) fn align(origin: (f64, f64), size: (f64, f64), scale: f64) -> Option<Aligned> {
    if !(scale.is_finite() && scale > 0.0) {
        return None;
    }
    let k = (scale * 120.0).round() as u64;
    if k == 0 {
        return None;
    }
    let q = (120 / gcd(k, 120)) as f64;
    let inward = |start: f64, len: f64| {
        let lo = (start / q).ceil() * q;
        let hi = ((start + len) / q).floor() * q;
        (hi > lo).then_some((lo, hi))
    };
    let (left, right) = inward(origin.0, size.0)?;
    let (top, bottom) = inward(origin.1, size.1)?;
    let (width, height) = (right - left, bottom - top);
    Some(Aligned {
        x: left - origin.0,
        y: top - origin.1,
        width,
        height,
        buffer: (
            (width * scale).round() as u32,
            (height * scale).round() as u32,
        ),
    })
}

/// Largest rectangle with the aspect of a `tex` buffer that fits in the
/// geometry's aligned area, centred, then shrunk onto the same grid as
/// [`align`] (widget coordinates). Fractional edges make GTK refuse
/// offload for that frame ("Non-integral coordinates"), and alternating
/// between offload and compositing during a drag flickers at the edges.
/// The aspect error of the inward rounding is below one grid step.
/// `None` for an empty texture or a rectangle that rounds away.
pub(crate) fn fit_centered(tex: (u32, u32), geometry: Geometry) -> Option<graphene::Rect> {
    let a = geometry.aligned;
    if tex.0 == 0 || tex.1 == 0 || a.width <= 0.0 || a.height <= 0.0 {
        return None;
    }
    let s = (a.width / f64::from(tex.0)).min(a.height / f64::from(tex.1));
    let (w, h) = (f64::from(tex.0) * s, f64::from(tex.1) * s);
    let (x, y) = (a.x + (a.width - w) / 2.0, a.y + (a.height - h) / 2.0);
    let (ox, oy) = geometry.origin;
    let snapped = align((ox + x, oy + y), (w, h), geometry.scale)?;
    Some(graphene::Rect::new(
        (x + snapped.x) as f32,
        (y + snapped.y) as f32,
        snapped.width as f32,
        snapped.height as f32,
    ))
}

/// A stale `tex` buffer may be stretched into a `size` area: aspects agree
/// within 1% (invisible; the same threshold as a DAR refit). Larger
/// differences are shown at the buffer's own aspect instead.
pub(crate) fn same_aspect(tex: (u32, u32), size: (f64, f64)) -> bool {
    if tex.0 == 0 || tex.1 == 0 || size.0 <= 0.0 || size.1 <= 0.0 {
        return false;
    }
    let ratio = (f64::from(tex.0) / f64::from(tex.1)) / (size.0 / size.1);
    (ratio - 1.0).abs() <= 0.01
}

/// Where mpv puts a `dar` picture inside a `size` area (centred, no
/// zoom): letterboxed, or with `cover` (`panscan=1`) cropped to fill.
/// `(x, y, w, h)` relative to the area. Production placement uses
/// [`letterbox_on_grid`] (size from the constrained axis, then translate).
#[cfg(test)]
pub(crate) fn picture_in(size: (f64, f64), dar: f64, cover: bool) -> (f64, f64, f64, f64) {
    let (w, h) = if (size.0 / size.1 > dar) != cover {
        (size.1 * dar, size.1)
    } else {
        (size.0, size.0 / dar)
    };
    ((size.0 - w) / 2.0, (size.1 - h) / 2.0, w, h)
}

/// The part of a `size` widget at `origin` the video buffer covers: the
/// `dar` picture, letterboxed / pillarboxed onto the [`align`] grid, or the
/// whole widget when the DAR is unknown or the picture is cropped to fill.
/// Rectangle in widget coordinates.
///
/// With a known DAR, size comes from the constrained axis of the aligned
/// cell (full extent) and the free axis rounded once to `q`; the rectangle
/// is then translated onto the grid. Inward-rounding both centred edges is
/// forbidden: that made width oscillate by `q` while dragging a pillarbox
/// cell, so mpv kept redrawing 1–2 px letterbox bars (K5). Aspect error
/// stays within one grid step.
pub(crate) fn picture_area(
    origin: (f64, f64),
    size: (f64, f64),
    scale: f64,
    dar: Option<f64>,
) -> Option<Aligned> {
    match dar {
        Some(dar) if dar.is_finite() && dar > 0.0 && size.0 > 0.0 && size.1 > 0.0 => {
            letterbox_on_grid(origin, size, scale, dar)
        }
        _ => align(origin, size, scale),
    }
}

fn scale_quantum(scale: f64) -> Option<f64> {
    if !(scale.is_finite() && scale > 0.0) {
        return None;
    }
    let k = (scale * 120.0).round() as u64;
    if k == 0 {
        return None;
    }
    Some((120 / gcd(k, 120)) as f64)
}

fn round_to_q(value: f64, q: f64) -> f64 {
    (value / q).round() * q
}

fn floor_to_q(value: f64, q: f64) -> f64 {
    (value / q).floor() * q
}

/// Letterbox / pillarbox inside the aligned cell: fixed picture size for a
/// given constrained extent, position snapped to `q` (not dual inward shrink).
fn letterbox_on_grid(
    origin: (f64, f64),
    size: (f64, f64),
    scale: f64,
    dar: f64,
) -> Option<Aligned> {
    let cell = align(origin, size, scale)?;
    let q = scale_quantum(scale)?;
    let (cw, ch) = (cell.width, cell.height);
    if cw < q || ch < q {
        return None;
    }
    let (pw, ph) = if cw / ch > dar {
        let ph = ch;
        let mut pw = round_to_q(ph * dar, q);
        if pw > cw {
            pw = floor_to_q(cw, q);
        }
        (pw, ph)
    } else {
        let pw = cw;
        let mut ph = round_to_q(pw / dar, q);
        if ph > ch {
            ph = floor_to_q(ch, q);
        }
        (pw, ph)
    };
    if pw < q || ph < q {
        return None;
    }
    let ideal_x = cell.x + (cw - pw) / 2.0;
    let ideal_y = cell.y + (ch - ph) / 2.0;
    let left = origin.0 + cell.x;
    let top = origin.1 + cell.y;
    let right = left + cw;
    let bottom = top + ch;
    let mut sx = round_to_q(origin.0 + ideal_x, q);
    let mut sy = round_to_q(origin.1 + ideal_y, q);
    if sx + pw > right {
        sx = right - pw;
    }
    if sx < left {
        sx = left;
    }
    if sy + ph > bottom {
        sy = bottom - ph;
    }
    if sy < top {
        sy = top;
    }
    Some(Aligned {
        x: sx - origin.0,
        y: sy - origin.1,
        width: pw,
        height: ph,
        buffer: ((pw * scale).round() as u32, (ph * scale).round() as u32),
    })
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

/// Newest frame from the render thread, handed to the main thread.
struct Mailbox {
    latest: Mutex<Option<Frame>>,
    /// Set while an idle dispatch is queued but has not run yet; frames
    /// arriving in that window replace the stored one instead of queueing
    /// another dispatch.
    pending: AtomicBool,
    /// Created on the main thread; only upgraded there.
    view: glib::SendWeakRef<VideoView>,
}

impl Mailbox {
    /// Render thread.
    fn post(self: &Arc<Self>, frame: Frame) {
        let old = self
            .latest
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .replace(frame);
        if old.is_some() {
            // The main thread did not pick up the previous frame in time; it
            // is released (never shown) when `old` drops here.
            tracing::trace!("video frame superseded before display");
        }
        drop(old);
        if self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let this = Arc::clone(self);
        // DEFAULT priority runs before GTK's layout/paint phase, so the
        // queue_draw issued here lands in the next frame.
        glib::idle_add_full(glib::Priority::DEFAULT, move || {
            this.dispatch();
            glib::ControlFlow::Break
        });
    }

    /// Main thread.
    fn dispatch(&self) {
        // Clear first: a frame posted while we work queues a new dispatch.
        self.pending.store(false, Ordering::Release);
        let frame = self.latest.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let (Some(frame), Some(view)) = (frame, self.view.upgrade()) {
            view.imp().show_frame(frame);
        }
    }

    fn clear(&self) {
        let frame = self.latest.lock().unwrap_or_else(|p| p.into_inner()).take();
        drop(frame);
    }
}

/// Runs on the render thread.
struct OffloadSink {
    mailbox: Arc<Mailbox>,
    stats: Arc<Stats>,
}

impl FrameSink for OffloadSink {
    fn new_frame(&mut self) {
        self.stats.count_mpv_update();
    }

    fn slot_error(&self, err: String) {
        let mailbox = Arc::clone(&self.mailbox);
        glib::idle_add_once(move || {
            if let Some(view) = mailbox.view.upgrade()
                && view.imp().current_mailbox(&mailbox)
            {
                view.imp().fail_dmabuf(&err);
            }
        });
    }

    fn deliver(&mut self, frame: Frame) {
        self.stats.count_render(
            i32::try_from(frame.width).unwrap_or(0),
            i32::try_from(frame.height).unwrap_or(0),
        );
        self.mailbox.post(frame);
    }
}

/// Wraps `frame` in a `GdkDmabufTexture` whose release returns the slot.
///
/// Uses the C builder directly: GTK does not call the destroy notify when
/// building fails, and gtk4-rs' `build_with_release_func` then leaks the
/// closure (and here: the slot). On failure the release is dropped here.
fn build_texture(display: &gdk::Display, frame: Frame) -> Result<gdk::Texture, glib::Error> {
    let builder = gdk::DmabufTextureBuilder::new()
        .set_display(display)
        .set_width(frame.width)
        .set_height(frame.height)
        .set_fourcc(frame.fourcc)
        .set_modifier(frame.modifier)
        .set_n_planes(1)
        .set_stride(0, frame.stride)
        .set_offset(0, frame.offset);
    let release = frame.into_release();
    let fd = std::os::fd::AsRawFd::as_raw_fd(&release.fd());
    // SAFETY: the fd stays open until the texture releases it: `release`
    // (which owns a reference to it) is dropped only by the destroy notify.
    let builder = unsafe { builder.set_fd(0, fd) };

    unsafe extern "C" fn destroy(data: glib::ffi::gpointer) {
        // SAFETY: `data` is the Box<FrameRelease> leaked below; GTK calls
        // this exactly once, when the texture is finalized.
        let release = unsafe { Box::from_raw(data.cast::<FrameRelease>()) };
        // Never unwind into GTK.
        let _ = catch_unwind(AssertUnwindSafe(move || drop(release)));
    }

    let data = Box::into_raw(Box::new(release));
    let mut error = std::ptr::null_mut();
    // SAFETY: valid builder; `data` is non-null as GTK requires when a
    // destroy notify is given; `error` is a valid out pointer.
    let texture = unsafe {
        gdk::ffi::gdk_dmabuf_texture_builder_build(
            builder.to_glib_none().0,
            Some(destroy),
            data.cast(),
            &mut error,
        )
    };
    if texture.is_null() {
        // SAFETY: GTK did not take `data` (no texture, so the destroy notify
        // will never run); reclaiming returns the slot.
        drop(unsafe { Box::from_raw(data) });
        return Err(if error.is_null() {
            glib::Error::new(
                gdk::DmabufError::UnsupportedFormat,
                "dmabuf texture build failed",
            )
        } else {
            // SAFETY: a GError we own.
            unsafe { glib::Error::from_glib_full(error) }
        });
    }
    // SAFETY: a new, owned GdkTexture.
    Ok(unsafe { gdk::Texture::from_glib_full(texture) })
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct VideoView {
        pub(super) player: OnceCell<Arc<Player>>,
        pub(super) uri: OnceCell<String>,
        pub(super) hwdec: OnceCell<String>,
        pub(super) stats: OnceCell<Arc<Stats>>,
        render: RefCell<Option<RenderThread>>,
        mailbox: RefCell<Option<Arc<Mailbox>>>,
        texture: RefCell<Option<gdk::Texture>>,
        /// Buffer size last requested from the render thread.
        buffer_size: Cell<Option<(u32, u32)>>,
        /// Geometry last reported by the offload sanity log.
        logged_geometry: Cell<Option<Geometry>>,
        /// `notify::scale` of the native surface (fractional scale changes
        /// do not necessarily re-snapshot this widget on their own).
        scale_handler: RefCell<Option<(gdk::Surface, glib::SignalHandlerId)>>,
        loaded: Cell<bool>,
        hwdec_logged: Cell<bool>,
        pub(super) torn_down: Cell<bool>,
        fatal_error_fired: Cell<bool>,
        pub(super) on_fatal_error: RefCell<Option<OnFatalError>>,
        snapshot_skip_unmapped: Cell<bool>,
        snapshot_skip_buffer: Cell<bool>,
        /// Picture DAR and `panscan=1`: which part of the widget the
        /// buffer covers.
        pub(super) picture_aspect: Cell<Option<f64>>,
        pub(super) fill_crop: Cell<bool>,
        pub(super) offload_full_cell: Cell<bool>,
        pub(super) geometry_listener: RefCell<Option<OnGeometryChanged>>,
        snapshot_with_texture_logged: Cell<bool>,
        pending_presentation: Cell<bool>,
        /// False while frames are held (startup / restream / reload until
        /// `begin_presentation`). Offload attaches the first snapshotted
        /// texture as a subsurface and then skips later `queue_draw`; holding
        /// prevents publishing a stale or premature frame before playback-restart.
        pub(super) present: Cell<bool>,
        pub(super) published: Cell<bool>,
        pub(super) on_cell_resized: RefCell<Option<super::OnCellResized>>,
        pub(super) on_next_allocate: RefCell<Option<Rc<dyn Fn()>>>,
        /// [`super::VideoView::connect_next_frame`].
        pub(super) next_frame: NextFrame,
        last_alloc: Cell<(i32, i32)>,
        last_surface_origin: Cell<Option<(f64, f64)>>,
        last_off_grid: Cell<Option<(u64, u64, u64, u64)>>,
        /// Own presentation: requested at construction, failed for good
        /// (sticky), and current handoff state (`own_target`, `own_presented`,
        /// `release_armed`).
        pub(super) own_supported: Cell<bool>,
        own_failed: Cell<bool>,
        handoff: Cell<HandoffState>,
        /// Timestamp when an `own -> GTK` switch started (diagnostic logging).
        switch_started: Cell<Option<Instant>>,
        /// The own subsurface: exists while mapped (and supported).
        pub(super) own: RefCell<Option<VideoSurface>>,
        /// Placement, picture and aligned cell last applied / announced.
        own_geom: Cell<Option<OwnGeometry>>,
        /// [`super::VideoView::set_own_listener`].
        pub(super) own_listener: RefCell<Option<Rc<dyn Fn()>>>,
        pub(super) on_presented: RefCell<Option<super::OnPresented>>,
        pub(super) on_failed: RefCell<Option<Rc<dyn Fn()>>>,
        /// Switch to GTK: unmaps the own subsurface after the GTK paint (or
        /// after `OWN_RELEASE_FALLBACK` if the frame clock is stalled).
        own_release: RefCell<Option<OwnRelease>>,
        /// Frame clock `layout` (connected while mapped, for both own and GTK
        /// presentation): follows pure translations where `size_allocate` does
        /// not run.
        layout_hook: RefCell<Option<(gdk::FrameClock, glib::SignalHandlerId)>>,
        pub(super) last_frame_own: Cell<bool>,
        /// True during a synchronous layout-tree reparent so `unrealize` does
        /// not tear down the render thread or playback state.
        pub(super) reparenting: Cell<bool>,
        /// True while an external layout transition (e.g. vertical tab bar
        /// animation) is in flight; defers `RenderThread::resize` until release.
        pub(super) resize_deferred: Cell<bool>,
        /// Forces one `request_redraw` on the next `apply_vo_size` after a
        /// guarded reparent so a paused stream redraws even if the rebuilt
        /// cell lands on the exact pixel size `RenderThread` already holds.
        redraw_pending: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for VideoView {
        const NAME: &'static str = "BilinuxVideoView";
        type Type = super::VideoView;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for VideoView {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }
    }

    impl Drop for VideoView {
        fn drop(&mut self) {
            // Lifecycle anchor: this widget holds the render thread and the
            // player `Arc`, so a missing line here means the page subtree was
            // kept alive (leaked) after the page was popped.
            tracing::info!("video view finalized");
        }
    }

    impl WidgetImpl for VideoView {
        fn realize(&self) {
            self.parent_realize();
            // Started in `new`; only a re-realize (after unrealize) needs a
            // new thread.
            if self.render.borrow().is_none()
                && let Err(e) = self.start()
            {
                self.fail_dmabuf(&e);
                return;
            }
            self.watch_scale();
            self.load_once();
        }

        fn map(&self) {
            self.parent_map();
            crate::open_timing::mark("page mapped");
            // Re-mapped without a new allocation (page shown again):
            // `size_allocate` will not run, so pick up a pending
            // presentation and the buffer size here.
            let obj = self.obj();
            // Track pure widget translations on the frame clock's `layout`
            // signal while mapped (both own and GTK presentation; never wakes
            // an idle frame clock).
            self.ensure_layout_hook();
            // The own subsurface was dropped at unmap; create it again (the
            // danmaku subsurface stacks above it) and re-render the current
            // frame so it comes back while paused too.
            self.ensure_own();
            // Also when a switch to GTK was pending at unmap: the own
            // subsurface (and its picture) is gone, the GTK texture was
            // dropped, so only a new frame shows anything again.
            let h = self.handoff.get();
            self.apply_vo_size(h.own_target || h.own_presented);
            self.try_flush_pending_presentation(&obj);
            if self.has_texture() {
                obj.queue_draw();
            }
        }

        fn unmap(&self) {
            self.drop_layout_hook();
            // Removes the own subsurface (desync, so immediately) and returns
            // every slot the compositor held.
            self.drop_own();
            self.parent_unmap();
        }

        fn unrealize(&self) {
            if let Some((surface, id)) = self.scale_handler.take() {
                surface.disconnect(id);
            }
            self.drop_layout_hook();
            self.drop_own();
            if self.reparenting.get() {
                // Force the next map / size_allocate to render a frame into
                // the recreated own subsurface even while paused and even if
                // the rebuilt cell lands on the exact same pixel size.
                self.buffer_size.set(None);
                self.logged_geometry.set(None);
                self.last_alloc.set((0, 0));
                self.redraw_pending.set(true);
                self.parent_unrealize();
                return;
            }
            self.redraw_pending.set(false);
            self.resize_deferred.set(false);
            // Stops playback and joins the render thread, which frees mpv's
            // render context, the buffers and the EGL context there (in that
            // order). Textures GTK still holds stay valid: they own the
            // dmabuf fds; their late releases only clear a bit.
            let started = std::time::Instant::now();
            let render = self.render.take();
            if render.is_some() {
                drop(render);
                tracing::debug!(
                    ms = started.elapsed().as_secs_f64() * 1e3,
                    "video render thread stopped"
                );
            }
            if let Some(mailbox) = self.mailbox.take() {
                mailbox.clear();
            }
            self.texture.take();
            self.buffer_size.set(None);
            self.logged_geometry.set(None);
            self.published.set(false);
            self.snapshot_skip_unmapped.set(false);
            self.snapshot_skip_buffer.set(false);
            self.snapshot_with_texture_logged.set(false);
            self.pending_presentation.set(false);
            // Playback was stopped with the render thread; a re-realize
            // loads the file again.
            self.loaded.set(false);
            self.parent_unrealize();
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            // GraphicsOffload skips snapshot when there is no GSK damage, so
            // this is the path that gives the render thread a size after a
            // new page maps (and after every real allocation change).
            self.apply_vo_size(false);
            self.own_sync();
            self.notify_geometry(false);
            let obj = self.obj();
            if let Some(origin) = self.surface_origin()
                && origin_changed(self.last_surface_origin.get(), origin)
            {
                self.last_surface_origin.set(Some(origin));
                tracing::debug!(
                    x = origin.0,
                    y = origin.1,
                    width,
                    height,
                    "video size_allocate surface origin"
                );
            }
            if self.texture.borrow().is_some() {
                obj.queue_draw();
            }
            self.try_flush_pending_presentation(&obj);
            let old = self.last_alloc.get();
            if width > 0 && height > 0 && old != (width, height) {
                self.last_alloc.set((width, height));
                let cb = self.on_cell_resized.borrow().clone();
                if let Some(cb) = cb {
                    cb(old.1 != height);
                }
            }
            let next = self.on_next_allocate.borrow_mut().take();
            if let Some(cb) = next {
                cb();
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let Some(texture) = self.texture.borrow().clone() else {
                return;
            };
            let Some(geometry) = self.offload_geometry() else {
                if !self.snapshot_skip_unmapped.replace(true) {
                    tracing::info!("video snapshot waiting for map (offload geometry unavailable)");
                }
                // No redraw from here: size_allocate / map / the next mpv
                // frame queue one (frame-pacing: never per frame-clock tick).
                return;
            };
            self.snapshot_skip_unmapped.set(false);
            self.apply_vo_size(false);
            let tex = (
                u32::try_from(texture.width()).unwrap_or(0),
                u32::try_from(texture.height()).unwrap_or(0),
            );
            let a = geometry.aligned;
            let rect = graphene::Rect::new(a.x as f32, a.y as f32, a.width as f32, a.height as f32);
            self.log_snapshot_off_grid(geometry.origin, &rect, geometry.scale);
            if tex != a.buffer {
                // Mid-resize (handle drag, fullscreen, crop toggle): the
                // frame of the new size is on its way (`apply_vo_size`
                // above asked for it). The texture has square pixels, so
                // its own aspect is the picture's. Same aspect as the new
                // area (within 1%, e.g. a locked drag): stretch it in, no
                // edge flicker; otherwise fit it centred, never squashed.
                // Both rectangles are on the grid and unclipped, so GTK
                // keeps offloading (no composite/offload alternation).
                if !self.snapshot_skip_buffer.replace(true) {
                    tracing::debug!(
                        texture = %format_args!("{}x{}", tex.0, tex.1),
                        want = %format_args!("{}x{}", a.buffer.0, a.buffer.1),
                        "video snapshot scaling stale buffer"
                    );
                }
                if same_aspect(tex, (a.width, a.height)) {
                    snapshot.append_texture(&texture, &rect);
                } else {
                    let fit = fit_centered(tex, geometry).unwrap_or(rect);
                    self.log_snapshot_off_grid(geometry.origin, &fit, geometry.scale);
                    snapshot.append_texture(&texture, &fit);
                }
                return;
            }
            self.snapshot_skip_buffer.set(false);
            self.log_geometry(geometry, &texture);
            snapshot.append_texture(&texture, &rect);
            if !self.snapshot_with_texture_logged.get() {
                self.snapshot_with_texture_logged.set(true);
                tracing::info!("video snapshot appended texture");
            }
        }
    }

    impl VideoView {
        /// Starts the render thread and checks that GDK can import the
        /// buffers it exports.
        pub(super) fn start(&self) -> Result<(), String> {
            let obj = self.obj();
            let player = self.player.get().ok_or("VideoView::new not used")?;
            let stats = self.stats.get().ok_or("VideoView::new not used")?;
            let mailbox = Arc::new(Mailbox {
                latest: Mutex::new(None),
                pending: AtomicBool::new(false),
                view: obj.downgrade().into(),
            });

            let hwdec = self.hwdec.get().map_or("", String::as_str);
            let wl_display = if hwdec != "no" && hwdec != "nvdec" {
                let display = obj.display();
                let raw = display
                    .downcast_ref::<gdk4_wayland::WaylandDisplay>()
                    .and_then(|d| d.wl_display_raw());
                if raw.is_none() && hwdec.starts_with("vaapi") {
                    tracing::warn!("hwdec=vaapi but GDK is not on Wayland; mpv gets no VA display");
                }
                // SAFETY: the wl_display belongs to the GdkDisplay, which
                // outlives every widget and therefore the render thread
                // (joined in unrealize).
                raw.map(|p| unsafe { player::WlDisplay::new(p) })
            } else {
                None
            };
            let preferred_render_node = video_surface::preferred_render_node(&obj.display());

            let render = RenderThread::spawn(
                player,
                RenderThreadOptions {
                    size: self.buffer_size.get(),
                    preferred_render_node,
                    ..Default::default()
                },
                wl_display,
                OffloadSink {
                    mailbox: Arc::clone(&mailbox),
                    stats: Arc::clone(stats),
                },
            )
            .map_err(|e| e.to_string())?;
            let (fourcc, modifier) = render.format();
            if self.own_supported.get()
                && !video_surface::supports_dmabuf(&obj.display(), fourcc, modifier)
            {
                tracing::warn!(
                    fourcc = format_args!("{fourcc:#010x}"),
                    modifier = format_args!("{modifier:#x}"),
                    "compositor does not advertise video dmabuf format/modifier; using offload"
                );
                self.own_supported.set(false);
            }
            if !obj.display().dmabuf_formats().contains(fourcc, modifier) {
                // Dropping `render` stops the thread again.
                return Err(format!(
                    "GDK cannot import the exported dmabuf format (fourcc {:#010x}, modifier {modifier:#x})",
                    fourcc
                ));
            }
            self.render.replace(Some(render));
            self.mailbox.replace(Some(mailbox));
            // `size_allocate` / `map` / the first snapshot send the size.
            obj.queue_draw();
            Ok(())
        }

        /// Redraws once when the surface's (fractional) scale changes, so the
        /// next snapshot re-aligns the rectangle and requests buffers of the
        /// new device size. Scale changes are rare and one-off: no loop.
        fn watch_scale(&self) {
            let obj = self.obj();
            let Some(surface) = obj.native().and_then(|n| n.surface()) else {
                return;
            };
            let weak = obj.downgrade();
            let id = surface.connect_scale_notify(move |surface| {
                tracing::debug!(scale = surface.scale(), "surface scale changed");
                if let Some(view) = weak.upgrade() {
                    let imp = view.imp();
                    // In own presentation no snapshot asks for the new
                    // device size.
                    imp.apply_vo_size(false);
                    imp.own_sync();
                    imp.notify_geometry(false);
                    view.queue_draw();
                }
            });
            if let Some((old, old_id)) = self.scale_handler.replace(Some((surface, id))) {
                old.disconnect(old_id);
            }
        }

        /// Once per settled geometry (first frame, and after every size,
        /// position or scale change once a frame of the new size is shown),
        /// never per frame. GTK has no API that reports whether offload
        /// happened; this states what it was given: if the rectangle is
        /// integral in logical and device pixels and the texture matches the
        /// buffer size, GTK can attach it to the subsurface 1:1
        /// (`GDK_DEBUG=offload` shows the actual decision).
        fn log_geometry(&self, geometry: Geometry, texture: &gdk::Texture) {
            let tex = (
                u32::try_from(texture.width()).unwrap_or(0),
                u32::try_from(texture.height()).unwrap_or(0),
            );
            if tex != geometry.aligned.buffer || self.logged_geometry.get() == Some(geometry) {
                return;
            }
            self.logged_geometry.set(Some(geometry));
            let a = geometry.aligned;
            let (sx, sy) = (geometry.origin.0 + a.x, geometry.origin.1 + a.y);
            tracing::info!(
                rect = %format_args!("{sx}+{sy} {}x{}", a.width, a.height),
                buffer = %format_args!("{}x{}", a.buffer.0, a.buffer.1),
                scale = geometry.scale,
                "video offload geometry (surface coords)"
            );
        }

        pub(super) fn clear_pending_presentation(&self) {
            self.pending_presentation.set(false);
        }

        pub(super) fn schedule_presentation(&self, view: &super::VideoView) {
            if self.paint_ready(view) {
                view.begin_presentation();
                return;
            }
            self.pending_presentation.set(true);
            tracing::info!(
                mapped = view.is_mapped(),
                width = view.width(),
                height = view.height(),
                has_geometry = self.offload_geometry().is_some(),
                "video presentation waiting for allocation"
            );
        }

        pub(super) fn paint_ready(&self, view: &super::VideoView) -> bool {
            if view.width() <= 0 || view.height() <= 0 {
                return false;
            }
            // Do not gate on `is_mapped()`: on the second detail push GTK often
            // allocates the player before the leaf reports mapped, which left
            // `present=false` and dropped every frame (log: mapped=false w/h>0).
            self.offload_geometry().is_some()
        }

        pub(super) fn try_flush_pending_presentation(&self, view: &super::VideoView) {
            if self.pending_presentation.get() && self.paint_ready(view) {
                view.begin_presentation();
            }
        }

        pub(super) fn clear_logged_geometry(&self) {
            self.logged_geometry.set(None);
        }

        /// Re-render at the current size (`loadfile replace` does not change
        /// the allocation). Without a size yet, `size_allocate` / `map`
        /// push it when it arrives.
        pub(super) fn apply_vo_and_redraw(&self, view: &super::VideoView) {
            self.apply_vo_size(true);
            self.own_sync();
            view.queue_draw();
        }

        pub(super) fn has_texture(&self) -> bool {
            self.texture.borrow().is_some()
        }

        pub(super) fn reset_texture_state(&self) {
            self.texture.take();
            self.buffer_size.set(None);
            self.logged_geometry.set(None);
            self.published.set(false);
            self.snapshot_with_texture_logged.set(false);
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

        /// Pushes the aligned buffer size to the render thread. `force_redraw`
        /// re-renders at the current size (needed after `loadfile replace`,
        /// which does not change the allocation). Returns whether a size was
        /// available.
        pub(super) fn apply_vo_size(&self, force_redraw: bool) -> bool {
            let force = force_redraw || self.redraw_pending.get();
            let Some(geometry) = self.vo_geometry() else {
                return false;
            };
            let buf = geometry.aligned.buffer;
            let render = self.render.borrow();
            let Some(render) = render.as_ref() else {
                return false;
            };
            if should_defer_resize(self.resize_deferred.get(), self.buffer_size.get(), buf) {
                if force {
                    render.request_redraw();
                    self.redraw_pending.set(false);
                }
                return true;
            }
            if self.buffer_size.get() != Some(buf) {
                let (w, h) = buf;
                tracing::debug!(
                    width = w,
                    height = h,
                    logical_w = geometry.aligned.width,
                    logical_h = geometry.aligned.height,
                    "video buffer size"
                );
                render.resize(w, h);
                if force {
                    render.request_redraw();
                }
                self.buffer_size.set(Some(buf));
            } else if force {
                render.request_redraw();
            }
            self.redraw_pending.set(false);
            true
        }

        /// The buffer's area ([`picture_area`]) aligned for offload, or
        /// `None` before the widget is mapped into a surface.
        fn surface_origin(&self) -> Option<(f64, f64)> {
            let obj = self.obj();
            let native = obj.native()?;
            let point = obj.compute_point(&native, &graphene::Point::new(0.0, 0.0))?;
            let (sx, sy) = native.surface_transform();
            Some((f64::from(point.x()) + sx, f64::from(point.y()) + sy))
        }

        /// Device coords of the texture node: `(origin + rect) × scale`.
        /// Logs once per distinct off-grid rectangle (K3).
        fn log_snapshot_off_grid(&self, origin: (f64, f64), rect: &graphene::Rect, scale: f64) {
            let dx = (origin.0 + f64::from(rect.x())) * scale;
            let dy = (origin.1 + f64::from(rect.y())) * scale;
            let dw = f64::from(rect.width()) * scale;
            let dh = f64::from(rect.height()) * scale;
            let off_grid = [dx, dy, dw, dh]
                .iter()
                .any(|v| !v.is_finite() || (v - v.round()).abs() > 1e-6);
            if !off_grid {
                self.last_off_grid.set(None);
                return;
            }
            let key = (dx.to_bits(), dy.to_bits(), dw.to_bits(), dh.to_bits());
            if self.last_off_grid.get() == Some(key) {
                return;
            }
            self.last_off_grid.set(Some(key));
            tracing::debug!(
                origin_x = origin.0,
                origin_y = origin.1,
                rect = %format_args!(
                    "{} {} {} {}",
                    rect.x(),
                    rect.y(),
                    rect.width(),
                    rect.height()
                ),
                scale,
                device = %format_args!("{dx} {dy} {dw} {dh}"),
                "video snapshot off-grid"
            );
        }

        pub(super) fn picture_geometry(&self) -> Option<Geometry> {
            let obj = self.obj();
            let native = obj.native()?;
            let scale = native.surface()?.scale();
            let origin = self.surface_origin()?;
            let dar = self.picture_aspect.get().filter(|_| !self.fill_crop.get());
            let aligned = picture_area(
                origin,
                (f64::from(obj.width()), f64::from(obj.height())),
                scale,
                dar,
            )?;
            Some(Geometry {
                aligned,
                origin,
                scale,
            })
        }

        pub(super) fn cell_geometry(&self) -> Option<Geometry> {
            let obj = self.obj();
            let scale = obj.native()?.surface()?.scale();
            let origin = self.surface_origin()?;
            let aligned = align(
                origin,
                (f64::from(obj.width()), f64::from(obj.height())),
                scale,
            )?;
            Some(Geometry {
                aligned,
                origin,
                scale,
            })
        }

        fn offload_geometry(&self) -> Option<Geometry> {
            let obj = self.obj();
            let scale = obj.native()?.surface()?.scale();
            let origin = self.surface_origin()?;
            compute_offload_geometry(
                origin,
                (f64::from(obj.width()), f64::from(obj.height())),
                scale,
                self.picture_aspect.get(),
                self.fill_crop.get(),
                self.offload_full_cell.get(),
                self.own_active(),
            )
        }

        /// Main thread: shows a frame delivered by the render thread.
        pub(super) fn show_frame(&self, frame: Frame) {
            if self.render.borrow().is_none()
                || self.torn_down.get()
                || self.fatal_error_fired.get()
            {
                return; // unrealized or retiring; dropping releases the slot
            }
            if !self.present.get() {
                return; // held frame before presentation begins; dropping releases the slot
            }
            let obj = self.obj();
            if !self.paint_ready(&obj) {
                return; // not sized yet; `size_allocate` / `map` take over
            }
            if !self.apply_vo_size(false) {
                return;
            }
            // Own presentation: the own subsurface instead of a
            // GdkDmabufTexture. No queue_draw per frame: GTK's surface is
            // not touched.
            let frame = match self.own_show(frame) {
                Some(frame) => frame,
                None => {
                    self.next_frame.fire();
                    if !self.hwdec_logged.replace(true) {
                        self.log_hwdec();
                    }
                    return;
                }
            };
            // A frame of the previous size (handle drag) is still shown:
            // dropping it froze the video for the whole drag. `snapshot`
            // puts it on the grid (stretched or fit centred);
            // `apply_vo_size` above already asked for the new size.
            match build_texture(&obj.display(), frame) {
                Ok(texture) => {
                    let first = !self.published.replace(true);
                    self.texture.replace(Some(texture));
                    let mut h = self.handoff.get();
                    if h.own_presented
                        && let Some(surface) = obj.native().and_then(|n| n.surface())
                    {
                        // Ensure GTK 4.18+ commits even if GSK skips damage
                        // while the own subsurface still covers the view.
                        crate::widgets::force_commit::force_next_commit(&surface);
                    }
                    obj.queue_draw();
                    if first {
                        tracing::info!("video texture attached");
                        crate::open_timing::mark_with("first video frame", "presentation=gtk");
                    }
                    self.last_frame_own.set(false);
                    if h.on_gtk_frame() {
                        self.handoff.set(h);
                        if let Some(started) = self.switch_started.get() {
                            tracing::debug!(
                                frame_ms =
                                    format_args!("{:.1}", started.elapsed().as_secs_f64() * 1e3),
                                "own -> gtk first texture ready; awaiting after-paint"
                            );
                        }
                        // Switch to GTK: keep `own_presented` true until
                        // `finish_own_release` clears the own subsurface.
                        self.release_own_after_paint();
                    }
                    self.next_frame.fire();
                }
                // The builder has already returned this frame's slot.
                Err(e) => self.fail_dmabuf(&e.to_string()),
            }
            if !self.hwdec_logged.replace(true) {
                self.log_hwdec();
            }
        }

        /// Own presentation requested and not failed.
        pub(super) fn own_active(&self) -> bool {
            self.own_supported.get() && !self.own_failed.get()
        }

        /// Geometry the render thread renders at: always [`Self::offload_geometry`]
        /// so own subsurface and GTK offload share identical logical rects and
        /// device buffer sizes.
        fn vo_geometry(&self) -> Option<Geometry> {
            self.offload_geometry()
        }

        /// Where the own subsurface goes (toplevel surface coordinates),
        /// the buffer size rendered for it and the picture DAR mpv
        /// letterboxes inside (only when rendering into the full cell).
        fn own_placement(&self) -> Option<Placement> {
            let g = self.offload_geometry()?;
            let uses_cell = offload_uses_cell(self.offload_full_cell.get(), self.own_active());
            Some(placement_for(
                g,
                self.picture_aspect.get(),
                self.fill_crop.get(),
                uses_cell,
            ))
        }

        /// The own subsurface's view changed in a way that needs GTK's
        /// toplevel commit (a position is parent state; a synchronized
        /// view waits for it, see `video_surface::view_change`). GTK may
        /// have nothing to draw in own presentation, so force the commit
        /// when GTK can (4.18+).
        fn commit_own_view(&self) {
            let obj = self.obj();
            if let Some(surface) = obj.native().and_then(|n| n.surface()) {
                crate::widgets::force_commit::force_next_commit(&surface);
            }
            obj.queue_draw();
        }

        /// Connects to the toplevel's `GdkFrameClock::layout` while mapped
        /// (both own and GTK presentation). Never wakes an idle frame clock.
        fn ensure_layout_hook(&self) {
            let obj = self.obj();
            if !obj.is_mapped() {
                return;
            }
            let Some(toplevel) = obj.native().and_then(|n| n.surface()) else {
                return;
            };
            let clock = toplevel.frame_clock();
            if self
                .layout_hook
                .borrow()
                .as_ref()
                .is_some_and(|(existing, _)| existing == &clock)
            {
                return;
            }
            let weak = obj.downgrade();
            // Runs after GtkWindow's layout pass and before paint. Tracks pure
            // translations where `size_allocate` does not run: keeps own
            // subsurface and `dm_surface` aligned, and in GTK presentation
            // queues a same-frame snapshot so widget-local `a.x` / `a.y` stay
            // on the integral device pixel grid.
            let id = clock.connect_layout(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.imp().on_frame_clock_layout();
                }
            });
            if let Some((old, old_id)) = self.layout_hook.replace(Some((clock, id))) {
                old.disconnect(old_id);
            }
        }

        fn drop_layout_hook(&self) {
            if let Some((clock, id)) = self.layout_hook.take() {
                clock.disconnect(id);
            }
            self.last_surface_origin.set(None);
        }

        fn on_frame_clock_layout(&self) {
            self.own_sync();
            let current = self.surface_origin();
            let action = plan_layout_origin_update(
                self.last_surface_origin.get(),
                current,
                self.has_texture(),
            );
            if !action.origin_updated {
                return;
            }
            if let Some(origin) = current {
                self.last_surface_origin.set(Some(origin));
                let obj = self.obj();
                tracing::debug!(
                    x = origin.0,
                    y = origin.1,
                    width = obj.width(),
                    height = obj.height(),
                    "video layout surface origin changed"
                );
                self.apply_vo_size(false);
                if action.notify_geometry {
                    self.notify_geometry(false);
                }
                if action.queue_draw {
                    obj.queue_draw();
                }
            }
        }

        /// Creates the own subsurface while mapped (no buffer yet, so not
        /// on screen), so the danmaku subsurface can stack above it.
        pub(super) fn ensure_own(&self) {
            if !self.own_active() || self.own.borrow().is_some() {
                return;
            }
            let obj = self.obj();
            if !obj.is_mapped() {
                return;
            }
            let Some(toplevel) = obj.native().and_then(|n| n.surface()) else {
                return;
            };
            match VideoSurface::new(&toplevel) {
                Ok(own) => {
                    let weak = obj.downgrade();
                    own.set_on_pending(move |res| {
                        let Some(view) = weak.upgrade() else {
                            return;
                        };
                        match res {
                            Ok(needs_parent_commit) => {
                                view.imp().on_own_attached(needs_parent_commit);
                            }
                            Err(e) => view.imp().fail_own(&e),
                        }
                    });
                    self.own.replace(Some(own));
                    self.own_geom.set(None);
                    self.ensure_layout_hook();
                    self.own_sync();
                }
                Err(e) => self.fail_own(&format!("cannot create the video subsurface: {e}")),
            }
        }

        /// Moves / resizes the own subsurface after a geometry change
        /// (allocation, move, fullscreen, scale, DAR, fill-crop) and tells
        /// the listener (danmaku). Called from every GTK layout phase, but
        /// returns at once unless the geometry changed. A move, or a resize
        /// with a buffer on screen, waits for a commit of GTK's toplevel
        /// (lands with GTK's redraw of the neighbours): one forced commit
        /// + `queue_draw` here.
        pub(super) fn own_sync(&self) {
            if self.own.borrow().is_none() {
                return;
            }
            let Some(placement) = self.own_placement() else {
                return;
            };
            let picture = self.obj().own_picture();
            let cell = self.obj().own_cell();
            let geometry = (placement, picture, cell);
            if self.own_geom.replace(Some(geometry)) == Some(geometry) {
                return;
            }
            let needs_parent_commit = self
                .own
                .borrow()
                .as_ref()
                .is_some_and(|s| s.set_placement(placement));
            if needs_parent_commit {
                self.commit_own_view();
            }
            self.notify_own();
        }

        /// Removes the own subsurface (if any) and tells the listener. A
        /// switch to GTK that waited for a paint is done: nothing of ours
        /// is on screen any more. Note that `layout_hook` remains connected
        /// while mapped (including after `fail_own`) and is disconnected in
        /// `unmap` / `unrealize`.
        fn drop_own(&self) {
            let had_release = self.cancel_own_release();
            let mut h = self.handoff.get();
            let notify_gtk = h.on_drop_own() || had_release;
            self.handoff.set(h);
            let own = self.own.take();
            if own.is_some() {
                // The danmaku subsurface stacks above ours: let it go first.
                self.notify_own();
                drop(own);
                // Reallocate slots before the render thread writes again so a
                // compositor still reading old dmabufs cannot see corruption.
                if let Some(render) = self.render.borrow().as_ref() {
                    render.retire_slots();
                }
            }
            self.own_geom.set(None);
            if notify_gtk {
                self.switch_started.set(None);
                self.fire_presented(false);
            }
        }

        /// Runs the listener (no borrow of `own` held).
        fn notify_own(&self) {
            let listener = self.own_listener.borrow().clone();
            if let Some(f) = listener {
                f();
            }
        }

        pub(super) fn notify_geometry(&self, discrete: bool) {
            let listener = self.geometry_listener.borrow().clone();
            if let Some(f) = listener {
                f(discrete);
            }
        }

        fn fire_presented(&self, own: bool) {
            tracing::info!(
                presentation = if own { "own" } else { "gtk" },
                "video presentation switched"
            );
            let hook = self.on_presented.borrow().clone();
            if let Some(f) = hook {
                f(own);
            }
        }

        /// [`super::VideoView::set_own`].
        pub(super) fn set_own(&self, on: bool) {
            if on && !self.own_active() {
                return;
            }
            let mut h = self.handoff.get();
            let Some(req) = h.request(on) else {
                return;
            };
            self.handoff.set(h);
            tracing::debug!(own = on, "video presentation requested");
            if on {
                self.ensure_own();
                if !self.own_active() {
                    return; // creating the subsurface failed
                }
                self.own_sync();
                // Back to own before a switch to GTK finished: the own
                // subsurface stays (it still shows the picture). Drop any
                // pending GTK texture so its dmabuf slot returns at once.
                if req.cancel_release {
                    self.cancel_own_release();
                    if self.texture.take().is_some() {
                        self.obj().queue_draw();
                    }
                }
            } else {
                self.switch_started.set(Some(Instant::now()));
                // Return any already-released wl_buffer slots before asking
                // the render thread to draw the handoff frame.
                let dispatch_res = self
                    .own
                    .borrow()
                    .as_ref()
                    .map(VideoSurface::prepare_gtk_handoff);
                if let Some(Err(e)) = dispatch_res {
                    self.fail_own(&e);
                    return;
                }
            }
            // One re-render of the current frame (also while paused); the
            // switch completes when it arrives. Without a size or anything on
            // screen, at once.
            let rendering = self.apply_vo_size(true);
            if req.already_presented {
                // Reverted before the previous switch completed.
                self.switch_started.set(None);
                self.fire_presented(on);
                return;
            }
            let on_screen =
                self.has_texture() || self.own.borrow().as_ref().is_some_and(|s| s.is_attached());
            if !rendering || !on_screen {
                self.settle_presentation();
            }
        }

        /// Completes a pending switch without a frame: unmaps the own
        /// subsurface when leaving it, drops the GTK texture when entering.
        pub(super) fn settle_presentation(&self) {
            let mut h = self.handoff.get();
            let Some(target) = h.settle(self.own_active()) else {
                return;
            };
            self.handoff.set(h);
            self.cancel_own_release();
            self.switch_started.set(None);
            if target {
                if self.texture.take().is_some() {
                    self.obj().queue_draw();
                }
            } else if let Some(own) = self.own.borrow().as_ref() {
                own.clear();
            }
            self.fire_presented(target);
        }

        fn on_own_attached(&self, needs_parent_commit: bool) {
            if needs_parent_commit {
                // First frame of a new size moved the stale
                // (centred) view back to the whole rect.
                self.commit_own_view();
            }
            self.last_frame_own.set(true);
            if !self.published.replace(true) {
                tracing::info!("first video frame attached to the own subsurface");
                crate::open_timing::mark_with("first video frame", "presentation=own");
            }
            let mut h = self.handoff.get();
            if h.on_own_frame() {
                self.handoff.set(h);
                // Switch to own: our frame is committed above GTK's
                // surface; now GTK stops showing its texture.
                self.cancel_own_release();
                self.switch_started.set(None);
                if self.texture.take().is_some() {
                    self.obj().queue_draw();
                }
                self.fire_presented(true);
            }
        }

        /// Hands `frame` to the own subsurface when that is the targeted
        /// presentation. Gives it back for the GTK path otherwise.
        fn own_show(&self, frame: Frame) -> Option<Frame> {
            if !self.own_active() || !self.handoff.get().own_target {
                return Some(frame);
            }
            self.ensure_own();
            self.own_sync();
            let result = {
                let own = self.own.borrow();
                // `None`: creation failed (now GTK presentation); the
                // frame is dropped.
                own.as_ref()?.attach(frame)
            };
            match result {
                Ok(AttachOutcome::Attached(needs_parent_commit)) => {
                    self.on_own_attached(needs_parent_commit);
                }
                // No placement yet, or awaiting async `wl_buffer.created`.
                Ok(AttachOutcome::NoPlacement | AttachOutcome::PendingCreate) => {}
                Err(e) => self.fail_own(&e),
            }
            None
        }

        /// Switch to GTK: unmaps the own subsurface after the next GTK paint
        /// (the one that shows the texture just set), with a bounded one-shot
        /// fallback in case an occluded fullscreen toplevel's frame clock is
        /// stalled waiting for a compositor frame callback.
        fn release_own_after_paint(&self) {
            self.cancel_own_release();
            let obj = self.obj();
            let Some(clock) = obj.frame_clock() else {
                self.finish_own_release(ReleaseReason::NoFrameClock);
                return;
            };
            let weak = obj.downgrade();
            let after_paint = clock.connect_after_paint(move |_| {
                if let Some(view) = weak.upgrade() {
                    view.imp().finish_own_release(ReleaseReason::AfterPaint);
                }
            });
            let weak = obj.downgrade();
            let fallback = glib::timeout_add_local_once(OWN_RELEASE_FALLBACK, move || {
                if let Some(view) = weak.upgrade() {
                    if let Some(release) = view.imp().own_release.borrow_mut().as_mut() {
                        // Already firing: clear so `cancel_own_release` does
                        // not call `SourceId::remove` on the active source.
                        let _ = release.fallback.take();
                    }
                    view.imp()
                        .finish_own_release(ReleaseReason::FallbackTimeout);
                }
            });
            self.own_release.replace(Some(OwnRelease {
                clock,
                after_paint,
                fallback: Some(fallback),
            }));
        }

        fn finish_own_release(&self, reason: ReleaseReason) {
            self.cancel_own_release();
            let mut h = self.handoff.get();
            let Some(nudge_redraw) = h.finish_release(reason) else {
                return;
            };
            self.handoff.set(h);
            if let Some(own) = self.own.borrow().as_ref() {
                own.clear();
            }
            let elapsed = self.switch_started.take().map(|t| t.elapsed());
            let ms = elapsed.map_or(0.0, |d| d.as_secs_f64() * 1e3);
            if nudge_redraw {
                tracing::warn!(
                    ms = format_args!("{ms:.1}"),
                    "own -> gtk handoff timed out waiting for after-paint; forcing own clear"
                );
                let obj = self.obj();
                if let Some(surface) = obj.native().and_then(|n| n.surface()) {
                    crate::widgets::force_commit::force_next_commit(&surface);
                }
                obj.queue_draw();
            } else if switch_is_slow(reason, elapsed) {
                tracing::warn!(
                    reason = ?reason,
                    ms = format_args!("{ms:.1}"),
                    "own -> gtk handoff slow"
                );
            } else {
                tracing::debug!(
                    reason = ?reason,
                    ms = format_args!("{ms:.1}"),
                    "own -> gtk handoff finished"
                );
            }
            self.fire_presented(false);
        }

        /// Disconnects a pending [`Self::release_own_after_paint`] and removes
        /// its fallback timer; true if there was one.
        pub(super) fn cancel_own_release(&self) -> bool {
            match self.own_release.take() {
                Some(release) => {
                    release.clock.disconnect(release.after_paint);
                    if let Some(id) = release.fallback {
                        id.remove();
                    }
                    true
                }
                None => false,
            }
        }

        // A late idle from a previous realization must not tear down a new renderer.
        pub(super) fn current_mailbox(&self, mailbox: &Arc<Mailbox>) -> bool {
            self.mailbox
                .borrow()
                .as_ref()
                .is_some_and(|m| Arc::ptr_eq(m, mailbox))
        }

        pub(super) fn fail_dmabuf(&self, reason: &str) {
            if self.torn_down.get() || !self.obj().is_realized() {
                return;
            }
            // Never wait for a GTK handoff frame that cannot be imported.
            self.fail_own(reason);
            self.notify_fatal(reason);
        }

        fn notify_fatal(&self, reason: &str) {
            if self.fatal_error_fired.replace(true) {
                return;
            }
            let hook = self.on_fatal_error.take();
            if let Some(hook) = hook {
                hook(reason.to_owned());
            }
        }

        /// Gives up the own presentation for the rest of this view's life:
        /// GTK presentation at once (re-rendered at the picture size, also
        /// while paused).
        pub(super) fn fail_own(&self, reason: &str) {
            if self.own_failed.replace(true) {
                return;
            }
            tracing::warn!(
                error = reason,
                "own video presentation failed; using GTK presentation for this page"
            );
            let mut h = self.handoff.get();
            h.fail();
            self.handoff.set(h);
            self.switch_started.set(None);
            self.last_frame_own.set(false);
            self.cancel_own_release();
            self.drop_own();
            self.published.set(false);
            self.apply_vo_size(true);
            self.obj().queue_draw();
            self.notify_geometry(true);
            let hook = self.on_failed.borrow().clone();
            if let Some(f) = hook {
                f();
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
        fn late_slot_error_after_teardown_is_ignored() {
            let view = VideoView::default();
            view.torn_down.set(true);
            view.fail_dmabuf("late slot error");
            assert!(!view.own_failed.get());
            assert!(!view.fatal_error_fired.get());
        }

        #[test]
        fn fatal_callback_is_once_only_even_if_reinstalled_during_notification() {
            let view = Rc::new(VideoView::default());
            let weak = Rc::downgrade(&view);
            *view.on_fatal_error.borrow_mut() = Some(Rc::new(move |reason| {
                assert_eq!(reason, "import");
                let view = weak.upgrade().unwrap();
                assert!(view.fatal_error_fired.get());
                *view.on_fatal_error.borrow_mut() = Some(Rc::new(|_| panic!("duplicate fallback")));
                view.notify_fatal("reentrant");
            }));
            view.notify_fatal("import");
            assert!(view.fatal_error_fired.get());
            view.notify_fatal("allocation");
        }

        #[test]
        fn geometry_listener_can_clear_itself_without_borrowing_conflicts() {
            let view = Rc::new(VideoView::default());
            let weak = Rc::downgrade(&view);
            let calls = Rc::new(Cell::new(0));
            let seen = Rc::clone(&calls);
            *view.geometry_listener.borrow_mut() = Some(Rc::new(move |discrete| {
                assert!(discrete);
                seen.set(seen.get() + 1);
                let view = weak.upgrade().unwrap();
                view.geometry_listener.borrow_mut().take();
                view.notify_geometry(false);
            }));
            view.notify_geometry(true);
            assert_eq!(calls.get(), 1);
            assert!(view.geometry_listener.borrow().is_none());
            assert_eq!(Rc::strong_count(&view), 1);
        }

        #[test]
        fn load_once_skips_none_or_empty_uri_and_loads_local_uri() {
            assert_eq!(normalize_initial_uri(None), None);
            assert_eq!(normalize_initial_uri(Some("")), None);
            assert_eq!(normalize_initial_uri(Some("local.mp4")), Some("local.mp4"));

            crate::pin_c_numeric_locale();
            let player = Player::new(&player::PlayerOptions {
                hwdec: "no".into(),
                extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
                ..Default::default()
            })
            .expect("headless player");

            // VOD / Live path: no URI set, `load_once` must not call `player.load`.
            let view_none = VideoView::default();
            let _ = view_none.player.set(Arc::clone(&player));
            view_none.load_once();
            assert_eq!(player.get::<i64>("playlist-count").unwrap_or(-1), 0);

            // Empty URI also does not call `player.load`.
            let view_empty = VideoView::default();
            let _ = view_empty.player.set(Arc::clone(&player));
            let _ = view_empty.uri.set(String::new());
            view_empty.load_once();
            assert_eq!(player.get::<i64>("playlist-count").unwrap_or(-1), 0);

            // CLI local file path: non-empty URI triggers `player.load`.
            let view_local = VideoView::default();
            let _ = view_local.player.set(Arc::clone(&player));
            let _ = view_local.uri.set("local-test-clip.mp4".to_owned());
            view_local.load_once();
            assert!(
                player.get::<i64>("playlist-count").unwrap_or(0) >= 1
                    || player.get::<String>("path").is_ok(),
                "expected local URI to be queued in mpv"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        Aligned, Geometry, HandoffRequest, HandoffState, OWN_RELEASE_FALLBACK, ReleaseReason,
        SLOW_SWITCH_WARN, align, compute_offload_geometry, fit_centered, offload_uses_cell,
        picture_area, picture_in, placement_dar, placement_for, same_aspect, switch_is_slow,
    };
    use crate::pages::player::effective_video_aspect;
    use crate::playback_mode::VideoAspectMode;

    #[test]
    fn own_and_gtk_geometry_match_across_scales_origins_aspects_and_cover_letterbox() {
        let origins = [(0.0, 0.0), (65.0, 47.0), (13.0, 7.0), (467.0, 21.0)];
        let sizes = [(1215.0, 673.0), (1707.0, 1067.0), (561.0, 997.0)];
        let natural_dars = [None, Some(16.0 / 9.0), Some(4.0 / 3.0), Some(9.0 / 16.0)];

        for scale in [1.0, 1.25, 1.5, 2.0] {
            for origin in origins {
                for size in sizes {
                    for natural_dar in natural_dars {
                        for mode in VideoAspectMode::ALL {
                            for detail_fill_crop in [false, true] {
                                let eff =
                                    effective_video_aspect(mode, natural_dar, detail_fill_crop);
                                for cover_letterbox in [false, true] {
                                    let geom = compute_offload_geometry(
                                        origin,
                                        size,
                                        scale,
                                        eff.view_dar,
                                        eff.fills_cell,
                                        cover_letterbox,
                                        true,
                                    )
                                    .expect("aligned geometry");
                                    assert_on_grid(origin, geom.aligned, scale);

                                    let uses_cell = offload_uses_cell(cover_letterbox, true);
                                    let place = placement_for(
                                        geom,
                                        eff.view_dar,
                                        eff.fills_cell,
                                        uses_cell,
                                    );

                                    // Exact logical position & size match GTK offload snapshot rect
                                    // in toplevel surface coordinates (zero pixel shift on switch).
                                    assert_eq!(
                                        f64::from(place.rect.x),
                                        geom.origin.0 + geom.aligned.x
                                    );
                                    assert_eq!(
                                        f64::from(place.rect.y),
                                        geom.origin.1 + geom.aligned.y
                                    );
                                    assert_eq!(f64::from(place.rect.width), geom.aligned.width);
                                    assert_eq!(f64::from(place.rect.height), geom.aligned.height);
                                    // Exact device buffer match (zero RenderThread::resize on switch).
                                    assert_eq!(place.buffer, geom.aligned.buffer);
                                    // Stale-buffer DAR only when rendering into the full cell with bars.
                                    let want_dar = if cover_letterbox && !eff.fills_cell {
                                        eff.view_dar
                                    } else {
                                        None
                                    };
                                    assert_eq!(place.dar, want_dar);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn handoff_state_keeps_own_presented_until_release_and_cancels_on_reversal() {
        let mut h = HandoffState::default();
        assert_eq!(OWN_RELEASE_FALLBACK, Duration::from_millis(50));

        // GTK -> Own.
        assert_eq!(
            h.request(true),
            Some(HandoffRequest {
                cancel_release: false,
                already_presented: false,
            })
        );
        assert_eq!(h.request(true), None);
        assert!(h.on_own_frame());
        assert!(!h.on_own_frame());
        assert!(h.own_presented);

        // Own -> GTK (normal after-paint completion).
        assert_eq!(
            h.request(false),
            Some(HandoffRequest {
                cancel_release: false,
                already_presented: false,
            })
        );
        assert!(h.own_presented, "stays true until release clears own");
        assert!(h.on_gtk_frame(), "first GTK frame arms release");
        assert!(
            !h.on_gtk_frame(),
            "subsequent GTK frames must not re-arm / starve fallback timer"
        );
        assert!(h.own_presented);
        assert_eq!(
            h.finish_release(ReleaseReason::AfterPaint),
            Some(false),
            "normal paint needs no fallback redraw nudge"
        );
        assert!(!h.own_presented);
        assert!(!h.release_armed);
        assert_eq!(h.finish_release(ReleaseReason::AfterPaint), None);

        // Own -> GTK (fallback timeout forces redraw nudge).
        h.request(true);
        h.on_own_frame();
        h.request(false);
        assert!(h.on_gtk_frame());
        assert_eq!(
            h.finish_release(ReleaseReason::FallbackTimeout),
            Some(true),
            "fallback timeout must nudge a redraw/commit"
        );
        assert!(!h.own_presented);

        // Mid-handoff reversal back to Own cancels armed release without clearing own.
        h.request(true);
        h.on_own_frame();
        h.request(false);
        assert!(h.on_gtk_frame());
        assert_eq!(
            h.request(true),
            Some(HandoffRequest {
                cancel_release: true,
                already_presented: true,
            })
        );
        assert!(h.own_presented);
        assert!(!h.release_armed);

        // Unmap during steady Own preserves own_presented; during release notifies GTK.
        assert!(!h.on_drop_own());
        assert!(h.own_presented);
        h.request(false);
        assert!(h.on_gtk_frame());
        assert!(h.on_drop_own());
        assert!(!h.own_presented);
        assert!(!h.release_armed);

        // Settle and fail converge cleanly.
        h.request(true);
        assert_eq!(h.settle(true), Some(true));
        assert_eq!(h.settle(true), None);
        h.request(false);
        h.on_gtk_frame();
        h.fail();
        assert_eq!(h, HandoffState::default());

        // Slow-switch warning predicate.
        assert!(!switch_is_slow(
            ReleaseReason::AfterPaint,
            Some(Duration::from_millis(12))
        ));
        assert!(!switch_is_slow(
            ReleaseReason::AfterPaint,
            Some(SLOW_SWITCH_WARN)
        ));
        assert!(switch_is_slow(
            ReleaseReason::AfterPaint,
            Some(SLOW_SWITCH_WARN + Duration::from_millis(1))
        ));
        assert!(switch_is_slow(
            ReleaseReason::FallbackTimeout,
            Some(OWN_RELEASE_FALLBACK)
        ));
    }

    #[test]
    fn placement_dar_clears_when_filling_cell() {
        assert_eq!(placement_dar(Some(16.0 / 9.0), false), Some(16.0 / 9.0));
        assert_eq!(placement_dar(Some(16.0 / 9.0), true), None);
        assert_eq!(placement_dar(None, false), None);
        assert_eq!(placement_dar(None, true), None);
    }

    #[test]
    fn aspect_override_ratios_and_fill_stay_on_offload_grid() {
        let origin = (13.0, 7.0);
        let size = (1280.0, 720.0);
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let cell = align(origin, size, scale).expect("cell");
            for (dar, fills_cell) in [
                (Some(16.0 / 9.0), false),
                (Some(4.0 / 3.0), false),
                (Some(16.0 / 9.0), true),
                (None, true),
            ] {
                let effective = placement_dar(dar, fills_cell);
                let area = picture_area(origin, size, scale, effective).expect("area");
                assert_on_grid(origin, area, scale);
                if fills_cell {
                    assert_eq!(area, cell);
                } else {
                    assert!(area.x >= cell.x && area.y >= cell.y);
                    assert!(area.x + area.width <= cell.x + cell.width);
                    assert!(area.y + area.height <= cell.y + cell.height);
                }
            }
        }
    }

    #[test]
    fn full_cell_offload_requires_own_subsurfaces_not_danmaku_visibility() {
        for full_cell in [false, true] {
            for own_active in [false, true] {
                assert_eq!(
                    offload_uses_cell(full_cell, own_active),
                    full_cell && own_active
                );
            }
        }
        // Runtime own failure restores picture-only GTK buffers.
        assert!(!offload_uses_cell(true, false));
    }

    #[test]
    fn aligned_cell_contains_portrait_and_letterboxed_pictures() {
        let origin = (13.0, 7.0);
        let size = (1600.0, 1000.0);
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let cell = align(origin, size, scale).unwrap();
            assert_on_grid(origin, cell, scale);
            for dar in [4.0 / 3.0, 9.0 / 16.0, 2.39] {
                let picture = picture_area(origin, size, scale, Some(dar)).unwrap();
                assert_on_grid(origin, picture, scale);
                assert!(picture.x >= cell.x && picture.y >= cell.y);
                assert!(picture.x + picture.width <= cell.x + cell.width);
                assert!(picture.y + picture.height <= cell.y + cell.height);
                assert_ne!(cell, picture);
                // Crop-to-fill and unknown DAR keep picture and cell equal.
                assert_eq!(picture_area(origin, size, scale, None), Some(cell));
            }
        }
    }

    #[test]
    fn picture_and_cell_rectangles_keep_their_own_coordinate_spaces() {
        let origin = (12.0, 8.0);
        let size = (1600.0, 1000.0);
        let picture = Geometry {
            aligned: picture_area(origin, size, 1.5, Some(9.0 / 16.0)).unwrap(),
            origin,
            scale: 1.5,
        };
        let cell = Geometry {
            aligned: align(origin, size, 1.5).unwrap(),
            ..picture
        };
        for g in [picture, cell] {
            let rect = g.rect();
            let own = g.dm_geom();
            assert_eq!(own.x, origin.0 + f64::from(rect.x()));
            assert_eq!(own.y, origin.1 + f64::from(rect.y()));
            assert_eq!(own.w, f64::from(rect.width()));
            assert_eq!(own.h, f64::from(rect.height()));
            assert_eq!(own.scale, 1.5);
        }
        assert!(picture.rect().width() < cell.rect().width());
        assert_eq!(cell.rect().height(), 1000.0);
    }

    #[test]
    fn picture_in_letterboxes_or_covers() {
        let dar = 16.0 / 9.0;
        let near = |got: (f64, f64, f64, f64), want: (f64, f64, f64, f64)| {
            let d = [
                got.0 - want.0,
                got.1 - want.1,
                got.2 - want.2,
                got.3 - want.3,
            ];
            assert!(d.iter().all(|e| e.abs() < 0.01), "{got:?} != {want:?}");
        };
        near(
            picture_in((1600.0, 1000.0), dar, false),
            (0.0, 50.0, 1600.0, 900.0),
        );
        near(
            picture_in((1600.0, 1000.0), dar, true),
            (-88.89, 0.0, 1777.78, 1000.0),
        );
        near(
            picture_in((1600.0, 800.0), dar, false),
            (88.89, 0.0, 1422.22, 800.0),
        );
    }

    #[test]
    fn buffer_covers_the_picture_on_the_grid() {
        let dar = 16.0 / 9.0;
        // Odd origin, scale 1.5: size from constrained axis of the aligned
        // cell, then translated onto the grid (not dual inward shrink).
        let a = picture_area((13.0, 7.0), (1600.0, 1000.0), 1.5, Some(dar)).expect("area");
        for v in [13.0 + a.x, 7.0 + a.y, a.width, a.height] {
            assert_eq!(v.fract(), 0.0, "{v}");
            assert_eq!((v * 1.5).fract(), 0.0, "{v}");
        }
        assert!(a.x >= 0.0 && a.x + a.width <= 1600.0);
        assert!(a.y >= 0.0 && a.y + a.height <= 1000.0);
        assert!(a.width >= 1596.0 && a.height >= 896.0);
        assert!((a.width / a.height - dar).abs() < 0.01);
        // Unknown DAR: the whole cell.
        let whole = picture_area((13.0, 7.0), (1600.0, 1000.0), 1.5, None).expect("area");
        assert_eq!(
            whole,
            align((13.0, 7.0), (1600.0, 1000.0), 1.5).expect("aligned")
        );
    }

    fn assert_on_grid(origin: (f64, f64), a: Aligned, scale: f64) {
        for v in [origin.0 + a.x, origin.1 + a.y, a.width, a.height] {
            assert_eq!(v.fract(), 0.0, "{v}");
            assert_eq!((v * scale).fract(), 0.0, "{v} scale={scale}");
        }
    }

    #[test]
    fn pillarbox_size_stable_across_cell_widths() {
        // K5: same cell height, drag changes width only — picture size must
        // not oscillate (was 558↔560 with dual inward align).
        let dar = 0.5625;
        let scale = 1.5;
        let origin = (0.0, 20.0);
        let cell_h = 997.0;
        let mut sizes = None;
        for cell_w in 578i32..=700 {
            let a =
                picture_area(origin, (f64::from(cell_w), cell_h), scale, Some(dar)).expect("area");
            assert_on_grid(origin, a, scale);
            assert!(a.x >= 0.0 && a.y >= 0.0);
            assert!(a.x + a.width <= f64::from(cell_w) + 1e-9);
            assert!(a.y + a.height <= cell_h + 1e-9);
            match sizes {
                None => sizes = Some((a.width, a.height)),
                Some((w, h)) => {
                    assert_eq!(
                        (a.width, a.height),
                        (w, h),
                        "cell_w={cell_w} size drifted from first {w}x{h}"
                    );
                }
            }
        }
        assert_eq!(sizes, Some((560.0, 996.0)));
    }

    #[test]
    fn letterbox_size_stable_across_cell_heights() {
        let dar = 16.0 / 9.0;
        let scale = 1.5;
        let origin = (20.0, 0.0);
        let cell_w = 800.0;
        let mut sizes = None;
        for cell_h in 700i32..=900 {
            let a =
                picture_area(origin, (cell_w, f64::from(cell_h)), scale, Some(dar)).expect("area");
            assert_on_grid(origin, a, scale);
            assert!(a.x >= 0.0 && a.y >= 0.0);
            assert!(a.x + a.width <= cell_w + 1e-9);
            assert!(a.y + a.height <= f64::from(cell_h) + 1e-9);
            match sizes {
                None => sizes = Some((a.width, a.height)),
                Some((w, h)) => {
                    assert_eq!(
                        (a.width, a.height),
                        (w, h),
                        "cell_h={cell_h} size drifted from first {w}x{h}"
                    );
                }
            }
        }
        let (w, h) = sizes.expect("sizes");
        assert!((w / h - dar).abs() < 0.01, "{w}x{h}");
        assert_eq!(w, 800.0);
    }

    #[test]
    fn letterbox_pillarbox_stable_at_integer_and_1_25_scale() {
        for (scale, q, cell_h, want_h) in [(1.0_f64, 1.0, 997.0, 997.0), (1.25, 4.0, 997.0, 996.0)]
        {
            let dar = 0.5625;
            let origin = (0.0, 0.0);
            let mut sizes = None;
            for cell_w in 578i32..=700 {
                let a = picture_area(origin, (f64::from(cell_w), cell_h), scale, Some(dar))
                    .expect("area");
                assert_on_grid(origin, a, scale);
                assert!(a.x + a.width <= f64::from(cell_w) + 1e-9);
                assert!(a.y + a.height <= cell_h + 1e-9);
                match sizes {
                    None => sizes = Some((a.width, a.height)),
                    Some((w, h)) => assert_eq!((a.width, a.height), (w, h)),
                }
            }
            let (w, h) = sizes.expect("sizes");
            assert_eq!(h, want_h, "scale={scale}");
            assert_eq!(w % q, 0.0);
            assert!((w / h - dar).abs() < f64::max(q / h, 0.01));
        }
    }

    #[test]
    fn k5_before_dual_inward_oscillated_width() {
        // Documents the old bug at the on-screen cell: centred then dual
        // inward align flipped between 558 and 560. New path stays at 560.
        let dar = 0.5625;
        let scale = 1.5;
        let origin = (0.0, 20.0);
        let cell = (633.0, 997.0);
        let a = picture_area(origin, cell, scale, Some(dar)).expect("area");
        assert_eq!((a.width, a.height), (560.0, 996.0));
        let a2 = picture_area((2.0, 20.0), cell, scale, Some(dar)).expect("area");
        assert_eq!((a2.width, a2.height), (560.0, 996.0));
        let a3 = picture_area((1.0, 20.0), cell, scale, Some(dar)).expect("area");
        assert_eq!((a3.width, a3.height), (560.0, 996.0));
    }

    #[test]
    fn scale_1_5_uses_even_logical_pixels() {
        let a = align((0.0, 0.0), (1683.0, 997.0), 1.5).expect("aligned");
        assert_eq!((a.x, a.y, a.width, a.height), (0.0, 0.0, 1682.0, 996.0));
        assert_eq!(a.buffer, (2523, 1494));
    }

    #[test]
    fn odd_origin_is_rounded_inwards() {
        let a = align((13.0, 7.0), (1684.0, 996.0), 1.5).expect("aligned");
        // Surface edges 14..1696 and 8..1002: even, so ×1.5 is integral.
        assert_eq!((a.x, a.y), (1.0, 1.0));
        assert_eq!((a.width, a.height), (1682.0, 994.0));
        assert_eq!(a.buffer, (2523, 1491));
        for v in [13.0 + a.x, 7.0 + a.y, a.width, a.height] {
            assert_eq!(v.fract(), 0.0);
            assert_eq!((v * 1.5).fract(), 0.0);
        }
    }

    #[test]
    fn other_scales() {
        let a = align((0.0, 0.0), (1001.0, 501.0), 1.0).expect("aligned");
        assert_eq!(a.buffer, (1001, 501));
        let a = align((0.0, 0.0), (1003.0, 503.0), 1.25).expect("aligned");
        assert_eq!((a.width, a.height), (1000.0, 500.0));
        assert_eq!(a.buffer, (1250, 625));
        let a = align((0.0, 0.0), (1001.0, 501.0), 2.0).expect("aligned");
        assert_eq!(a.buffer, (2002, 1002));
    }

    #[test]
    fn stale_buffer_fits_centred() {
        let geometry = |origin: (f64, f64), size: (f64, f64), scale: f64| Geometry {
            aligned: align(origin, size, scale).expect("aligned"),
            origin,
            scale,
        };
        let g = geometry((0.0, 0.0), (1000.0, 400.0), 1.0);
        // 2:1 buffer into a 2.5:1 cell: full height, centred horizontally.
        let r = fit_centered((800, 400), g).expect("fit");
        assert_eq!(
            (r.x(), r.y(), r.width(), r.height()),
            (100.0, 0.0, 800.0, 400.0)
        );
        // Wider buffer: full width, centred vertically.
        let r = fit_centered((2000, 400), g).expect("fit");
        assert_eq!(
            (r.x(), r.y(), r.width(), r.height()),
            (0.0, 100.0, 1000.0, 200.0)
        );
        assert!(fit_centered((0, 400), g).is_none());
        // Scale 1.5, odd origin: every edge integral in logical and device px.
        let g = geometry((13.0, 7.0), (1001.0, 573.0), 1.5);
        let r = fit_centered((1473, 855), g).expect("fit");
        for v in [
            13.0 + f64::from(r.x()),
            7.0 + f64::from(r.y()),
            f64::from(r.width()),
            f64::from(r.height()),
        ] {
            assert_eq!(v.fract(), 0.0, "{v}");
            assert_eq!((v * 1.5).fract(), 0.0, "{v}");
        }
    }

    #[test]
    fn stale_buffer_stretches_only_at_same_aspect() {
        // Locked drag: one grid step off, stretched (no edge flicker).
        assert!(same_aspect((1275, 717), (832.0, 468.0)));
        assert!(same_aspect((840, 1494), (600.0, 1066.0)));
        // Fullscreen with a portrait buffer, or a 16:9 buffer into a 16:10
        // cell: shown at its own aspect.
        assert!(!same_aspect((840, 1494), (1707.0, 1067.0)));
        assert!(!same_aspect((1272, 717), (1706.0, 1066.0)));
        assert!(!same_aspect((0, 717), (1706.0, 1066.0)));
    }

    #[test]
    fn degenerate() {
        assert!(align((0.0, 0.0), (1.0, 100.0), 1.5).is_none());
        assert!(align((0.0, 0.0), (100.0, 100.0), 0.0).is_none());
    }

    #[test]
    fn odd_origin_unaligned_rect_is_the_700_5_offload_fail() {
        // On-screen 🗙: device x=700.5 at scale 1.5 → logical 467.
        // Snapshot at widget x=0 (full cell) with that origin is
        // half-integral. `align` insets so the node is integral; the
        // remaining 1px is the CSS seam unless layout puts the origin
        // on the grid.
        let origin_x = 467.0;
        let scale = 1.5;
        assert_eq!(origin_x * scale, 700.5);
        let a = align((origin_x, 20.0), (558.0, 996.0), scale).expect("aligned");
        assert!(a.x >= 1.0, "align must not emit widget-x=0 at odd origin");
        assert_eq!(((origin_x + a.x) * scale).fract(), 0.0);
        assert_eq!((a.width * scale).fract(), 0.0);
        // Layout's 1px origin nudge (q=2) puts the cell on the grid: no
        // inset, snapshot x=0 is integral, no CSS seam.
        let nudged = origin_x + 1.0;
        assert_eq!((nudged * scale).fract(), 0.0);
        let on = align((nudged, 20.0), (558.0, 996.0), scale).expect("aligned");
        assert_eq!(on.x, 0.0);
        assert_eq!(on.y, 0.0);
        assert_eq!((on.width * scale).fract(), 0.0);
        assert_eq!((on.height * scale).fract(), 0.0);
    }

    #[test]
    fn resize_deferral_skips_only_intermediate_reallocations() {
        use super::should_defer_resize;

        // Not deferred: never skipped.
        assert!(!should_defer_resize(false, None, (1280, 720)));
        assert!(!should_defer_resize(false, Some((1280, 720)), (1000, 562)));
        // Deferred before first allocation: allow initial frame allocation.
        assert!(!should_defer_resize(true, None, (1280, 720)));
        // Deferred with unchanged size: no resize anyway.
        assert!(!should_defer_resize(true, Some((1280, 720)), (1280, 720)));
        // Deferred with an existing buffer and new intermediate size: defer.
        assert!(should_defer_resize(true, Some((1280, 720)), (1100, 620)));
    }

    #[test]
    fn layout_origin_update_queues_redraw_only_when_origin_moves_with_texture() {
        use super::{LayoutOriginAction, origin_changed, plan_layout_origin_update};

        // Pure translation 87.0 -> 88.0 (the exact scale=1.5 parity flip case):
        // GTK presentation (has_texture = true) must notify geometry and queue_draw
        // in the same layout phase so `snapshot` recomputes widget-local `a.x`.
        assert!(origin_changed(Some((87.0, 68.0)), (88.0, 68.0)));
        assert_eq!(
            plan_layout_origin_update(Some((87.0, 68.0)), Some((88.0, 68.0)), true),
            LayoutOriginAction {
                origin_updated: true,
                notify_geometry: true,
                queue_draw: true,
            }
        );

        // Own presentation (has_texture = false) updates origin and notifies
        // geometry (keeping `dm_surface` aligned) without queueing a GTK redraw.
        assert_eq!(
            plan_layout_origin_update(Some((87.0, 68.0)), Some((88.0, 68.0)), false),
            LayoutOriginAction {
                origin_updated: true,
                notify_geometry: true,
                queue_draw: false,
            }
        );

        // Unchanged origin (including sub-micro-pixel noise): complete no-op.
        assert!(!origin_changed(Some((88.0, 68.0)), (88.0, 68.0)));
        assert!(!origin_changed(Some((88.0, 68.0)), (88.0 + 1e-9, 68.0)));
        assert_eq!(
            plan_layout_origin_update(Some((88.0, 68.0)), Some((88.0, 68.0)), true),
            LayoutOriginAction {
                origin_updated: false,
                notify_geometry: false,
                queue_draw: false,
            }
        );

        // First observation after map (`prev = None`) records origin; missing or
        // non-finite coordinates never trigger work.
        assert!(origin_changed(None, (88.0, 68.0)));
        assert!(!origin_changed(None, (f64::NAN, 68.0)));
        assert!(!origin_changed(Some((88.0, 68.0)), (88.0, f64::INFINITY)));
        assert_eq!(
            plan_layout_origin_update(Some((88.0, 68.0)), None, true),
            LayoutOriginAction {
                origin_updated: false,
                notify_geometry: false,
                queue_draw: false,
            }
        );
        assert_eq!(
            plan_layout_origin_update(Some((88.0, 68.0)), Some((f64::NAN, 68.0)), true),
            LayoutOriginAction {
                origin_updated: false,
                notify_geometry: false,
                queue_draw: false,
            }
        );
    }
}
