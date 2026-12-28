//! `DanmakuOverlay`: danmaku drawn as cached bitmaps above the video.
//! This is the default danmaku render; `BILINUX_DM_RENDER=ass` selects the
//! libass fallback instead and this widget is not created.
//!
//! Each comment is rasterized once (outline, colour and opacity baked in)
//! into a `GdkMemoryTexture`; afterwards a frame only places textures, so
//! `snapshot` emits nothing but texture nodes. Positions come from
//! [`DmClock::pos_at`] at the frame's predicted presentation time. Textures
//! are placed on whole device pixels of the surface's fractional scale (no
//! resampling); scroll comments are rasterized at [`N_PHASES`] horizontal
//! subpixel offsets and each frame picks the one nearest the exact x, so
//! slow comments move in quarter-pixel steps instead of alternating 1 / 2 px.
//!
//! Rasterization runs ahead of time on a dedicated `dm-raster` thread:
//! every snapshot sends comments that start within [`LOOKAHEAD_MS`] (and
//! live ones still lacking a bitmap) to it; the thread returns plain BGRA
//! bytes and the main thread only wraps them into a texture. A live comment
//! without a bitmap is rasterized synchronously, at most
//! [`SYNC_PER_FRAME`] per frame (counted as `sync_raster` in the trace).
//!
//! The tick callback only queues a draw. It exists only while the overlay
//! is enabled, its clock runs (playing, not stalled on cache, not waiting
//! for the first video frame after a seek), mapped and has comments (the
//! danmaku-layer exception to the frame-pacing rules); the video widget is
//! never redrawn by it. In a gap (nothing on screen) the tick is removed
//! and a one-shot timer re-adds it just before the next comment starts
//! ([`idle_step`]); any state change ends the gap and decides again. A
//! ticked snapshot without a picture to draw into (no video parameters
//! yet) stops the tick the same way, without a timer, until the picture
//! changes or another state change re-evaluates.
//!
//! Default `--video-path surface` (see `crate::presentation`): while the
//! danmaku subsurface exists, the `dm-compose` thread draws the same
//! comments into it ([`crate::widgets::dm_surface`]) with the same placement
//! functions and a copy of the same [`DmClock`], in own *and* GTK
//! presentation. This widget then draws no bitmaps and runs no tick; it
//! forwards state and its gating decision to the thread, and its snapshot
//! is a single transparent colour node over its bounds: in GTK presentation
//! that keeps GTK's offloaded video lowered below the main surface (▽,
//! where the danmaku subsurface sits above it) even when nothing else
//! overlaps the video. [`DanmakuOverlay::place_dm`] restacks the
//! subsurface for a presentation switch. The bitmap layer above is the
//! fallback (`--video-path offload|glarea`, or after the subsurface
//! failed).

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Instant;

use danmaku::{Kind, LayoutConfig, Placed};
use gtk4::{gdk, glib, graphene, gsk, prelude::*, subclass::prelude::*};
use pango::prelude::FontMapExt;
use pangocairo::cairo;

use crate::danmaku_clock::{DmClock, MAX_SLEW};
use crate::dm_emote_bank::DmEmoteBank;
use crate::stats::Stats;
use crate::widgets::dm_sdf::{self, ResolvedInlineEmote};
use crate::widgets::dm_surface::{DmGeom, DmPlace, DmSurface, Event as DmEvent, Msg as DmMsg};
use crate::widgets::force_commit;
use crate::widgets::video_area::VideoArea;
use crate::widgets::video_offload::VideoView;

glib::wrapper! {
    pub struct DanmakuOverlay(ObjectSubclass<imp::DanmakuOverlay>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl DanmakuOverlay {
    /// `video` is the widget mpv draws into (`VideoView` or `VideoArea`);
    /// its picture rectangle is the danmaku coordinate frame. A `VideoArea`
    /// picture change (video-reconfig, framebuffer resize, panscan) redraws
    /// the overlay and ends a stop (e.g. the one for a missing picture).
    pub fn new(video: &gtk4::Widget, stats: &Arc<Stats>) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        imp.video.set(Some(video));
        let _ = imp.stats.set(Arc::clone(stats));
        imp.gtk_drag.on.set(stats.enabled());
        *imp.motion.borrow_mut() = Motion::new(stats.enabled());
        obj.connect_picture(video);
        if let Some(view) = video.downcast_ref::<VideoView>() {
            let weak = obj.downgrade();
            view.set_geometry_listener(Some(Rc::new(move |discrete| {
                if let Some(obj) = weak.upgrade() {
                    obj.imp().refresh_own_with(discrete);
                    if obj.imp().dm.borrow().is_none() {
                        obj.imp().report_aspect(discrete);
                        obj.imp().reevaluate("geometry");
                        obj.queue_draw();
                    }
                }
            })));
            if view.own_supported() {
                imp.own_ok.set(true);
                let weak = obj.downgrade();
                view.set_own_listener(Some(Rc::new(move || {
                    if let Some(obj) = weak.upgrade() {
                        obj.imp().refresh_own();
                    }
                })));
            }
        }
        obj
    }

    fn connect_picture(&self, video: &gtk4::Widget) {
        if let Some(area) = video.downcast_ref::<VideoArea>() {
            let weak = self.downgrade();
            area.connect_picture_changed(move |discrete| {
                if let Some(obj) = weak.upgrade() {
                    obj.imp().report_aspect(discrete);
                    obj.imp().reevaluate("picture");
                    obj.queue_draw();
                }
            });
        }
    }

    fn disconnect_video(&self) {
        if let Some(video) = self.imp().video.upgrade() {
            if let Some(view) = video.downcast_ref::<VideoView>() {
                view.set_geometry_listener(None);
                view.set_own_listener(None);
            } else if let Some(area) = video.downcast_ref::<VideoArea>() {
                area.clear_picture_changed();
            }
        }
    }

    /// Rebind the GTK bitmap layer after the page switches to GLArea.
    pub(crate) fn set_video_widget(&self, video: &gtk4::Widget) {
        let imp = self.imp();
        if imp.torn_down.get() {
            return;
        }
        self.disconnect_video();
        imp.fail_own();
        imp.video.set(Some(video));
        self.connect_picture(video);
        imp.report_aspect(true);
        imp.reevaluate("video-replaced");
        self.queue_draw();
    }

    /// Select the full aligned video cell instead of the picture only.
    /// This is independent of whether danmaku are currently shown.
    pub fn set_cover_letterbox(&self, on: bool) {
        let imp = self.imp();
        if imp.torn_down.get() || imp.cover_letterbox.replace(on) == on {
            return;
        }
        if let Some(view) = imp.video.upgrade().and_downcast::<VideoView>() {
            view.set_offload_full_cell(on);
        }
        imp.refresh_own_with(true);
        if imp.dm.borrow().is_none() {
            imp.report_aspect(true);
            imp.reevaluate("cover-letterbox");
            self.queue_draw();
        }
    }

    /// Report the current coordinate frame's aspect and discrete changes.
    /// Stored callbacks must capture weak references.
    pub fn set_on_aspect_changed(&self, f: Option<Rc<dyn Fn(f64, bool)>>) {
        *self.imp().on_aspect_changed.borrow_mut() = f;
        self.imp().report_aspect(true);
    }

    /// The clock changed without a redraw (slew from a drift sample); the
    /// `dm-compose` thread needs the new copy.
    pub fn clock_changed(&self) {
        self.imp().dm_send_clock();
    }

    /// The danmaku subsurface can be used (the video has its own
    /// subsurface and nothing failed).
    pub(crate) fn own_supported(&self) -> bool {
        self.imp().own_ok.get()
    }

    /// The danmaku subsurface was available and failed at runtime
    /// ([`Self::fail_own`]); the GTK layer draws for this widget's life.
    pub(crate) fn own_lost(&self) -> bool {
        self.imp().own_lost.get()
    }

    /// Runs when the danmaku subsurface fails for good (thread exit,
    /// creation error); the caller then switches everything to GTK
    /// presentation and calls [`Self::fail_own`].
    pub(crate) fn set_own_failed_hook(&self, f: Option<Rc<dyn Fn()>>) {
        *self.imp().on_own_failed.borrow_mut() = f;
    }

    /// Stacks the danmaku subsurface for a presentation
    /// ([`DmPlace::AboveVideo`]: own, [`DmPlace::BelowMain`]: GTK) and
    /// queues one GTK draw so the toplevel commits it (stacking is parent
    /// state). `placed` runs after the end of a later GTK frame than the
    /// request, i.e. once a commit carried it; at once when there is no
    /// subsurface (it is created with the latest placement). A newer
    /// request drops an older `placed` without running it. The subsurface
    /// keeps drawing throughout: nothing is withdrawn.
    pub(crate) fn place_dm(&self, place: DmPlace, placed: impl FnOnce() + 'static) {
        let imp = self.imp();
        imp.dm_place.set(place);
        imp.on_placed.borrow_mut().take();
        let has_dm = match imp.dm.borrow_mut().as_mut() {
            Some(s) => {
                s.set_place(place);
                true
            }
            None => false,
        };
        let clock = self.frame_clock();
        let (true, Some(clock)) = (has_dm && !imp.torn_down.get(), clock) else {
            placed();
            return;
        };
        imp.on_placed
            .replace(Some((clock.frame_counter(), Box::new(placed))));
        // `queue_draw` alone does not commit: with an unchanged snapshot
        // the GSK diff is empty, the GPU renderer takes its empty-frame
        // path and GDK Wayland commits only for its own pending state (GTK
        // 4.24 `gsk_gpu_renderer_render` → `gdk_wayland_surface_handle_
        // empty_frame`). Paused, nothing else would commit, and the switch
        // would then proceed on a stacking the compositor never got.
        // GTK ≥ 4.18: `gdk_wayland_surface_force_next_commit` marks the
        // toplevel so the next frame (empty or not) commits, without damage
        // (looked up at runtime, see `force_commit`; the workspace targets
        // 4.14). Older GTK or `BILINUX_FORCE_COMMIT=0`: flipping the
        // transparent node's bounds damages it for this one frame (no damage
        // afterwards; the video node is untouched, so offload is unaffected).
        imp.commit_parent_state();
    }

    /// Gives up the danmaku subsurface for this widget's life; GTK draws.
    pub(crate) fn fail_own(&self) {
        self.imp().fail_own();
    }

    /// Clock owned (and kept anchored) by the danmaku layer.
    pub fn set_clock(&self, clock: Rc<RefCell<DmClock>>) {
        *self.imp().clock.borrow_mut() = Some(clock);
    }

    /// Optional shared image bank for live danmaku emotes.
    pub fn set_emote_bank(&self, bank: Option<Arc<DmEmoteBank>>) {
        let imp = self.imp();
        if let (Some(old), Some(id)) = (
            imp.emote_bank.borrow_mut().take(),
            imp.emote_waker_id.take(),
        ) {
            old.unregister_waker(id);
        }
        imp.fallback_ids.borrow_mut().clear();
        if let Some(bank) = &bank {
            let pending = Arc::new(AtomicBool::new(false));
            let weak = glib::SendWeakRef::from(self.downgrade());
            let id = bank.register_waker(Arc::new(move || {
                if pending.swap(true, Ordering::AcqRel) {
                    return;
                }
                let p = Arc::clone(&pending);
                let w = weak.clone();
                glib::idle_add_full(glib::Priority::DEFAULT, move || {
                    p.store(false, Ordering::Release);
                    if let Some(overlay) = w.upgrade() {
                        overlay.imp().on_emote_bank_updated();
                    }
                    glib::ControlFlow::Break
                });
            }));
            imp.emote_waker_id.set(Some(id));
            *imp.emote_bank.borrow_mut() = Some(Arc::clone(bank));
        }
    }

    pub fn set_trace(&self, trace: Option<Rc<DmTrace>>) {
        let imp = self.imp();
        *imp.trace.borrow_mut() = trace;
        imp.sync_phase_hooks();
    }

    /// New layout result (sorted by `time_ms`). A changed config drops the
    /// rasterized bitmaps (font size, outline, opacity may differ).
    pub fn set_items(&self, items: Arc<[Placed]>, cfg: LayoutConfig) {
        let imp = self.imp();
        imp.clear_prewarm();
        let max_dur = compute_max_dur_ms(&items, &cfg);
        if *imp.cfg.borrow() != cfg {
            // Frame width and the subtitle band only move boxes.
            if bitmap_style(&imp.cfg.borrow()) != bitmap_style(&cfg) {
                imp.reset_cache();
            }
            *imp.cfg.borrow_mut() = cfg;
        }
        imp.max_dur_ms.set(max_dur);
        if !items.is_empty() {
            crate::open_timing::mark("danmaku items");
        }
        *imp.items.borrow_mut() = items;
        imp.dm_send_items();
        imp.reevaluate("items");
        // With the danmaku subsurface the snapshot is a static node: a
        // redraw would only cost a GTK frame (live sends up to 10 batches/s).
        // Off draws nothing (live keeps taking a job that lands while off);
        // `set_enabled(true)` queues the draw.
        if imp.dm.borrow().is_none() && imp.enabled.get() {
            self.queue_draw();
        }
    }

    /// Pre-`FileLoaded` stash window: forward a distance-field prewarm request
    /// to `dm-compose` around `start_pos_s` without drawing a frame. No-op on
    /// non-subsurface paths, when disabled, or for empty items.
    pub fn prewarm_items(&self, items: Arc<[Placed]>, cfg: LayoutConfig, start_pos_s: f64) {
        let imp = self.imp();
        if imp.torn_down.get() || !imp.own_ok.get() || !imp.enabled.get() || items.is_empty() {
            imp.clear_prewarm();
            return;
        }
        let max_dur_ms = compute_max_dur_ms(&items, &cfg);
        let start_ms = normalize_start_ms(start_pos_s);
        *imp.prewarm.borrow_mut() = Some(PrewarmSpec {
            items,
            cfg,
            max_dur_ms,
            start_ms,
        });
        imp.prewarm_sent.set(false);
        imp.try_send_prewarm();
    }

    /// Drop any pending pre-`FileLoaded` prewarm request.
    pub fn clear_prewarm(&self) {
        self.imp().clear_prewarm();
    }

    pub fn clear_items(&self) {
        let imp = self.imp();
        imp.clear_prewarm();
        *imp.items.borrow_mut() = Arc::from(Vec::new());
        imp.reset_cache();
        imp.dm_send_items();
        imp.reevaluate("clear");
        self.queue_draw();
    }

    pub fn set_enabled(&self, on: bool) {
        let imp = self.imp();
        if imp.enabled.replace(on) == on {
            return;
        }
        if !on {
            imp.clear_prewarm();
            imp.reset_cache();
        }
        imp.dm_send(DmMsg::Show(on));
        imp.reevaluate("enable");
        self.queue_draw();
    }

    /// Whether the clock advances: playing, not stalled on cache and not
    /// waiting for the first video frame (decided by the danmaku layer).
    pub fn set_playing(&self, on: bool) {
        let imp = self.imp();
        imp.playing.set(on);
        imp.dm_send_clock();
        imp.reevaluate("playing");
        self.queue_draw();
    }

    /// Fallback refresh rate when the frame clock has no refresh info.
    pub fn set_display_hz(&self, hz: f64) {
        let imp = self.imp();
        imp.display_hz.set(hz);
        imp.dm_send(DmMsg::DisplayHz(hz));
    }

    /// One redraw at the current clock position (seek, pause, re-anchor).
    /// Ends a gap stop: the clock may have jumped past its wake time.
    pub fn redraw(&self) {
        let imp = self.imp();
        imp.dm_send_clock();
        imp.reevaluate("redraw");
        self.queue_draw();
    }

    /// Runs `f` once when the video widget attaches / renders its next new
    /// frame (main thread). `false` when the video widget is gone.
    pub fn connect_next_video_frame(&self, f: impl FnOnce() + 'static) -> bool {
        let Some(video) = self.imp().video.upgrade() else {
            return false;
        };
        if let Some(view) = video.downcast_ref::<VideoView>() {
            view.connect_next_frame(f);
        } else if let Some(area) = video.downcast_ref::<VideoArea>() {
            area.connect_next_frame(f);
        } else {
            return false;
        }
        true
    }

    /// Runs `f(present_us)` once at the end of the next frame clock frame,
    /// with that frame's predicted presentation time (`frame_time` + one
    /// refresh interval, the time `snapshot` places comments at). A video
    /// frame attached / rendered before this is called is shown in that
    /// frame. `false` without a frame clock (not realized).
    pub fn connect_next_present(&self, f: impl FnOnce(i64) + 'static) -> bool {
        let Some(clock) = self.frame_clock() else {
            return false;
        };
        let hz = self.imp().display_hz.get();
        let own_frame = self
            .imp()
            .video
            .upgrade()
            .and_then(|w| w.downcast::<VideoView>().ok())
            .is_some_and(|v| v.last_frame_own());
        if own_frame {
            // GTK does not paint for it: the video frame was just committed
            // to its own subsurface and shows at the next refresh.
            f(glib::monotonic_time() + refresh_interval(Some(&clock), hz));
            return true;
        }
        let f = RefCell::new(Some(f));
        let id: Rc<RefCell<Option<glib::SignalHandlerId>>> = Rc::default();
        let slot = Rc::clone(&id);
        let handler = clock.connect_after_paint(move |clock| {
            if let Some(id) = slot.borrow_mut().take() {
                clock.disconnect(id);
            }
            if let Some(f) = f.borrow_mut().take() {
                f(present_time(clock, hz).1);
            }
        });
        *id.borrow_mut() = Some(handler);
        true
    }

    pub fn teardown(&self) {
        let imp = self.imp();
        imp.torn_down.set(true);
        imp.on_aspect_changed.borrow_mut().take();
        self.disconnect_video();
        imp.reevaluate("teardown");
        // Before dropping the subsurface: nothing may run a switch step now.
        imp.on_placed.borrow_mut().take();
        imp.refresh_own();
        imp.on_own_failed.borrow_mut().take();
        imp.sync_phase_hooks();
        imp.cancel_settle_timer();
        imp.clear_prewarm();
        imp.reset_cache();
        if let (Some(bank), Some(id)) = (
            imp.emote_bank.borrow_mut().take(),
            imp.emote_waker_id.take(),
        ) {
            bank.unregister_waker(id);
        }
        imp.fallback_ids.borrow_mut().clear();
        // Dropping the sender ends the raster thread after its current item.
        imp.worker.borrow_mut().take();
        *imp.items.borrow_mut() = Arc::from(Vec::new());
        if let Some(trace) = imp.trace.borrow_mut().take() {
            trace.flush();
        }
    }
}

fn bitmap_style(cfg: &LayoutConfig) -> LayoutConfig {
    LayoutConfig {
        bottom_reserve: 0.0,
        play_w: 0.0,
        ..cfg.clone()
    }
}

fn compute_max_dur_ms(items: &[Placed], cfg: &LayoutConfig) -> u32 {
    items
        .iter()
        .map(|p| p.duration_ms)
        .max()
        .unwrap_or(0)
        .max(cfg.scroll_ms)
        .max(cfg.fixed_ms)
}

fn normalize_start_ms(start_pos_s: f64) -> f64 {
    if start_pos_s.is_finite() {
        start_pos_s.max(0.0) * 1000.0
    } else {
        0.0
    }
}

/// Pending pre-`FileLoaded` distance-field prewarm held until `dm-compose` and
/// `GenScale` are both ready.
struct PrewarmSpec {
    items: Arc<[Placed]>,
    cfg: LayoutConfig,
    max_dur_ms: u32,
    start_ms: f64,
}

/// Picture rectangle in overlay coordinates (logical pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Pic {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// The video picture of `video` (a `VideoView` or `VideoArea`) in
/// `target`'s coordinates: the offload texture rectangle, or where mpv
/// draws inside the GLArea. Both are cached by the video widget (no mpv
/// read). Independent of the danmaku path, so the right-click hit test uses
/// it on the libass path too.
pub(crate) fn picture_in(video: &gtk4::Widget, target: &impl IsA<gtk4::Widget>) -> Option<Pic> {
    frame_in(video, target, false)
}

/// The selected danmaku frame in `target` coordinates, shared by drawing
/// and right-click hit testing on every video path.
pub(crate) fn frame_in(
    video: &gtk4::Widget,
    target: &impl IsA<gtk4::Widget>,
    cover_letterbox: bool,
) -> Option<Pic> {
    let rect = if let Some(view) = video.downcast_ref::<VideoView>() {
        if cover_letterbox {
            view.cell_rect()?
        } else {
            view.picture_rect()?
        }
    } else {
        let area = video.downcast_ref::<VideoArea>()?;
        if cover_letterbox {
            area.cell_rect()?
        } else {
            area.picture_rect()?
        }
    };
    let at = video.compute_point(target, &graphene::Point::new(rect.x(), rect.y()))?;
    Some(Pic {
        x: f64::from(at.x()),
        y: f64::from(at.y()),
        w: f64::from(rect.width()),
        h: f64::from(rect.height()),
    })
}

/// The picture if danmaku can be drawn into it: positive size and a
/// positive layout play area (the danmaku coordinate frame).
pub(crate) fn drawable_pic(pic: Option<Pic>, play_w: f64, play_h: f64) -> Option<Pic> {
    pic.filter(|p| p.w > 0.0 && p.h > 0.0 && play_w > 0.0 && play_h > 0.0)
}

/// Items that may be on screen at `t_ms`: `time_ms` in `(t − max_dur, t]`.
/// `items` must be sorted by `time_ms`. Callers still check [`is_live`].
pub(crate) fn visible_range(items: &[Placed], t_ms: f64, max_dur_ms: u32) -> Range<usize> {
    let lo = t_ms - f64::from(max_dur_ms);
    let start = items.partition_point(|p| f64::from(p.time_ms) <= lo);
    let end = items.partition_point(|p| f64::from(p.time_ms) <= t_ms);
    start..end.max(start)
}

/// Same interval as the ASS event: `[time, time + duration)`.
pub(crate) fn is_live(p: &Placed, t_ms: f64) -> bool {
    let t0 = f64::from(p.time_ms);
    t_ms >= t0 && t_ms < t0 + f64::from(p.duration_ms)
}

/// Top-left of the rendered text box in overlay logical coordinates.
/// Horizontal motion uses the actual frame and glyph width, independent
/// of the virtual layout width; y keeps its PlayRes height scaling.
pub(crate) fn place(
    p: &Placed,
    cfg: &LayoutConfig,
    pic: Pic,
    pos_s: f64,
    box_w: f64,
    box_h: f64,
) -> (f64, f64) {
    let sy = pic.h / cfg.play_h;
    match p.kind {
        Kind::Scroll => {
            let dur = f64::from(p.duration_ms.max(1));
            let frac = ((pos_s * 1000.0 - f64::from(p.time_ms)) / dur).clamp(0.0, 1.0);
            (pic.x + pic.w - (pic.w + box_w) * frac, pic.y + sy * p.y)
        }
        Kind::Top => (pic.x + pic.w / 2.0 - box_w / 2.0, pic.y + sy * p.y),
        Kind::Bottom => (pic.x + pic.w / 2.0 - box_w / 2.0, pic.y + sy * p.y - box_h),
    }
}

/// Where a bitmap rasterized for an earlier raster key goes when drawn
/// stretched by `f` (`k / k_old`): the text box scaled by `f` is placed
/// with [`place`] as a fresh one would be (no device-pixel snapping or
/// subpixel phase; linear filtering instead). `size` and `text_box`
/// (`x, y, w, h` of the text inside the bitmap) are the bitmap's device
/// pixels at its own scale. Returns `(x, y, w, h)` of the whole bitmap in
/// the coordinates of `pic` (logical px).
#[allow(clippy::too_many_arguments)]
pub(crate) fn stretched_box(
    p: &Placed,
    cfg: &LayoutConfig,
    pic: Pic,
    pos_s: f64,
    size: (i32, i32),
    text_box: (i32, i32, i32, i32),
    f: f64,
    scale: f64,
) -> (f64, f64, f64, f64) {
    let to_logical = |v: i32| f64::from(v) * f / scale;
    let (bx, by) = place(
        p,
        cfg,
        pic,
        pos_s,
        to_logical(text_box.2),
        to_logical(text_box.3),
    );
    (
        bx - to_logical(text_box.0),
        by - to_logical(text_box.1),
        to_logical(size.0),
        to_logical(size.1),
    )
}

/// Whether the rectangle `(x, y, w, h)` overlaps the picture.
pub(crate) fn overlaps_pic(r: (f64, f64, f64, f64), pic: Pic) -> bool {
    r.0 + r.2 > pic.x && r.0 < pic.x + pic.w && r.1 + r.3 > pic.y && r.1 < pic.y + pic.h
}

/// Scroll speed in device pixels per second of video time (negative: leftwards).
pub(crate) fn scroll_velocity_dev(p: &Placed, pic: Pic, box_w: f64, scale: f64) -> f64 {
    let dur_s = f64::from(p.duration_ms.max(1)) / 1000.0;
    -(pic.w + box_w) * scale / dur_s
}

/// Logical coordinate `v` (widget space, widget at `origin` in surface
/// space) rounded to the device pixel grid; returns the device pixel.
pub(crate) fn snap_device(v: f64, origin: f64, scale: f64) -> f64 {
    ((origin + v) * scale).round()
}

/// Horizontal subpixel phases rasterized per scroll comment: phase `i` has
/// the text shifted right by `i / N_PHASES` device pixels inside the bitmap.
pub(crate) const N_PHASES: usize = 4;

/// Bitmaps per comment: [`N_PHASES`] for scroll, one for fixed ones.
pub(crate) fn phase_count(kind: Kind) -> usize {
    match kind {
        Kind::Scroll => N_PHASES,
        Kind::Top | Kind::Bottom => 1,
    }
}

/// Splits device x into an integral base pixel and a phase in `0..n` so
/// that `base + phase / n` is the multiple of `1 / n` nearest `x_dev`
/// (`n = 1`: plain rounding). Rounding up to a whole pixel carries into
/// `base` with phase 0.
pub(crate) fn subpixel_split(x_dev: f64, n: usize) -> (f64, usize) {
    let n = n.max(1);
    let nf = n as f64;
    let q = (x_dev * nf).round();
    let base = (q / nf).floor();
    let phase = (q - base * nf) as usize;
    (base, phase.min(n - 1))
}

/// Resize drag freeze: while the raster key keeps changing, comments with
/// a stale bitmap keep showing it stretched (no one-by-one swap to fresh
/// bitmaps, which made them twitch); the lookahead waits for the key to
/// stay the same this long (µs), and the on-screen comments switch to their
/// fresh bitmaps together once all of them have one
/// ([`Bitmaps::try_release`]).
pub(crate) const FREEZE_SETTLE_US: f64 = 150_000.0;

/// A freeze hold ends this long (µs) after the key settled even if some
/// on-screen comment still lacks its fresh bitmap (raster thread gone,
/// results lost), so it cannot last forever; such comments then show their
/// stale bitmap until rasterized, each swapping on its own.
pub(crate) const FREEZE_HOLD_MAX_US: f64 = 1_000_000.0;

/// Comments starting within this much video time are rasterized ahead.
pub(crate) const LOOKAHEAD_MS: f64 = 1000.0;
/// Cached bitmaps whose start is further ahead than this are evicted (a
/// backward seek); larger than [`LOOKAHEAD_MS`] so prefetched entries stay.
pub(crate) const KEEP_AHEAD_MS: f64 = 2000.0;
/// Upper bound of comments queued on (or being drawn by) the raster thread.
const MAX_IN_FLIGHT: usize = 48;
/// Live comments without a bitmap rasterized on the main thread per frame;
/// the rest are queued as urgent and appear once the thread returns them.
pub(crate) const SYNC_PER_FRAME: u32 = 2;

/// Items that should get a bitmap at `t_ms`, in start order: live ones
/// (`time_ms <= t`, not ended) first, then those starting within
/// `(t, t + lookahead]`. `known(id)` is true for cached or in-flight ids.
/// `include_live: false` skips the live part (the caller knows every live
/// item has a bitmap), which keeps the per-frame scan to the lookahead.
/// `items` must be sorted by `time_ms`.
pub(crate) fn prefetch_candidates(
    items: &[Placed],
    t_ms: f64,
    max_dur_ms: u32,
    lookahead_ms: f64,
    include_live: bool,
    known: impl Fn(u64) -> bool,
    limit: usize,
) -> Vec<usize> {
    let mut out = Vec::new();
    if limit == 0 {
        return out;
    }
    let start = if include_live {
        visible_range(items, t_ms, max_dur_ms).start
    } else {
        items.partition_point(|p| f64::from(p.time_ms) <= t_ms)
    };
    let end = items.partition_point(|p| f64::from(p.time_ms) <= t_ms + lookahead_ms);
    for (i, p) in items.iter().enumerate().take(end).skip(start) {
        if f64::from(p.time_ms) <= t_ms && !is_live(p, t_ms) {
            continue;
        }
        if known(p.id) {
            continue;
        }
        out.push(i);
        if out.len() >= limit {
            break;
        }
    }
    out
}

/// Cache eviction rule: keep a bitmap until its comment has ended, unless
/// its start lies more than `keep_ahead_ms` ahead of `t_ms` (seeked away).
/// The raster thread uses the same rule to skip queued work after a seek.
pub(crate) fn keep_cached(time_ms: u32, duration_ms: u32, t_ms: f64, keep_ahead_ms: f64) -> bool {
    let t0 = f64::from(time_ms);
    t_ms < t0 + f64::from(duration_ms) && t0 <= t_ms + keep_ahead_ms
}

/// In a gap, the next comment is sent to the raster thread from this far
/// (video ms) before its start: the timer checks in once there, since no
/// snapshot runs the lookahead while the tick is stopped.
pub(crate) const IDLE_PREFETCH_MS: f64 = LOOKAHEAD_MS / 2.0;
/// Waits shorter than this are not slept (timers have 1 ms granularity).
const IDLE_MIN_SLEEP_US: f64 = 1000.0;

/// Whether the overlay can stop ticking at `t_ms` ([`idle_step`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum IdleStep {
    /// A comment is live, or the next one starts within the wake lead: tick.
    Run,
    /// Nothing on screen; the next comment starts at `next_ms`. Check again
    /// after `delay_us` of wall time: the prefetch point
    /// ([`IDLE_PREFETCH_MS`] before the start) while that is still ahead,
    /// else the wake point (`lead_us` before the start).
    Sleep { next_ms: u32, delay_us: u64 },
    /// Nothing on screen and no later comment.
    Stop,
}

/// Start of the first comment starting after `t_ms` (sorted `items`).
/// Every kind becomes visible at its start: scroll comments enter with
/// their left edge on the picture's right edge ([`place`]), so nothing
/// shows earlier.
pub(crate) fn next_start(items: &[Placed], t_ms: f64) -> Option<u32> {
    items
        .get(items.partition_point(|p| f64::from(p.time_ms) <= t_ms))
        .map(|p| p.time_ms)
}

/// Gap rule at clock position `t_ms` with clock `rate`: wall time is
/// estimated at the fastest the clock can run (`rate + MAX_SLEW`; the slew
/// may change at any sample), so a wake is early rather than late and the
/// caller simply steps again. `lead_us`: wake this long before the start
/// (two refresh intervals).
pub(crate) fn idle_step(
    items: &[Placed],
    max_dur_ms: u32,
    t_ms: f64,
    rate: f64,
    lead_us: f64,
) -> IdleStep {
    if items[visible_range(items, t_ms, max_dur_ms)]
        .iter()
        .any(|p| is_live(p, t_ms))
    {
        return IdleStep::Run;
    }
    let Some(next_ms) = next_start(items, t_ms) else {
        return IdleStep::Stop;
    };
    if !(rate.is_finite() && rate > 0.0) {
        return IdleStep::Run;
    }
    let speed = rate + MAX_SLEW;
    let dist_ms = f64::from(next_ms) - t_ms;
    let wall_us = |ms: f64| ms * 1000.0 / speed;
    let wake_us = wall_us(dist_ms) - lead_us;
    if wake_us < IDLE_MIN_SLEEP_US {
        return IdleStep::Run;
    }
    let prefetch_us = wall_us(dist_ms - IDLE_PREFETCH_MS);
    let delay_us = if prefetch_us >= IDLE_MIN_SLEEP_US {
        prefetch_us
    } else {
        wake_us
    };
    IdleStep::Sleep {
        next_ms,
        delay_us: delay_us as u64,
    }
}

/// Ids queued on the raster thread, tagged with the style generation they
/// were requested for. Any change that invalidates bitmaps bumps the
/// generation; results of older generations are dropped.
#[derive(Debug, Default)]
pub(crate) struct InFlight {
    generation: u64,
    ids: HashSet<u64>,
}

impl InFlight {
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// New style generation: forget every pending id.
    pub(crate) fn bump(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.ids.clear();
        self.generation
    }

    pub(crate) fn contains(&self, id: u64) -> bool {
        self.ids.contains(&id)
    }

    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }

    pub(crate) fn insert(&mut self, id: u64) {
        self.ids.insert(id);
    }

    /// A result arrived. True if it belongs to the current generation and
    /// was pending (the id is no longer in flight); false: drop it.
    pub(crate) fn complete(&mut self, generation: u64, id: u64) -> bool {
        generation == self.generation && self.ids.remove(&id)
    }

    /// Request could not be sent: the ids are not in flight after all.
    fn cancel(&mut self, ids: impl IntoIterator<Item = u64>) {
        for id in ids {
            self.ids.remove(&id);
        }
    }
}

/// What [`Bitmaps::get`] found for a comment.
#[derive(Debug)]
pub(crate) enum Lookup<'a, E> {
    /// Rasterized for the current key: drawn pixel-exact.
    Fresh(&'a E),
    /// Only a bitmap of an earlier key: drawn stretched by the factor
    /// (`k / k_old`) with linear filtering until it is rasterized again.
    Stale(&'a E, f64),
    Missing,
}

/// Comment bitmaps across raster keys (`(sy, surface scale)` bits, `k` =
/// device pixels per PlayRes pixel). A key change (resize, scale change)
/// does not drop them: the current bitmaps become the stale generation,
/// each remembering the `k` it was drawn for, and stay drawable (stretched)
/// until the comment is rasterized for the new key. During a continuous
/// change the newest bitmap of each comment is kept. Style changes still
/// [`Bitmaps::clear`] everything. `drop` callbacks receive every entry
/// removed (the `dm-compose` thread frees its atlas rectangles there).
#[derive(Debug)]
pub(crate) struct Bitmaps<E> {
    fresh: HashMap<u64, E>,
    stale: HashMap<u64, (E, f64)>,
    key: Option<(u64, u64)>,
    k: f64,
    /// When the key last changed from an earlier one (µs); `None`: settled.
    changed_us: Option<i64>,
    /// Holding (a key change starts it): a stale bitmap wins over a fresh
    /// one of the same id, and inserting a fresh one keeps the stale one, until
    /// [`Self::try_release`].
    hold: bool,
}

impl<E> Default for Bitmaps<E> {
    fn default() -> Self {
        Self {
            fresh: HashMap::new(),
            stale: HashMap::new(),
            key: None,
            k: 0.0,
            changed_us: None,
            hold: false,
        }
    }
}

impl<E> Bitmaps<E> {
    /// Stale bitmaps are being held ([`Self::try_release`] ends it).
    pub(crate) fn holding(&self) -> bool {
        self.hold
    }

    /// Ends a hold once the key has been unchanged for
    /// [`FREEZE_SETTLE_US`] and every id in `live` has a fresh bitmap: the
    /// fresh bitmaps show from now on (all in the same frame). Ends it
    /// anyway [`FREEZE_HOLD_MAX_US`] after that settle point. True when it
    /// released. No-op (false) when not holding. The swap is instant; the
    /// stale bitmaps left behind go with the next [`Self::drop_stale`].
    pub(crate) fn try_release(&mut self, now_us: i64, live: impl IntoIterator<Item = u64>) -> bool {
        if !self.hold || !self.settled(now_us, FREEZE_SETTLE_US) {
            return false;
        }
        if self.settled(now_us, FREEZE_SETTLE_US + FREEZE_HOLD_MAX_US)
            || live.into_iter().all(|id| self.fresh.contains_key(&id))
        {
            self.hold = false;
            return true;
        }
        false
    }

    /// Holding and the key settled: every on-screen comment with a stale
    /// bitmap is still waiting for its fresh one. (Only dm-compose used it
    /// before it switched to distance fields; kept for the freeze tests.)
    #[cfg(test)]
    pub(crate) fn release_pending(&self, now_us: i64) -> bool {
        self.hold && self.settled(now_us, FREEZE_SETTLE_US)
    }

    /// Sets the raster key (with its `k`) at `now_us`. A different key turns
    /// the fresh bitmaps stale (replacing older stale ones of the same id).
    /// True when the key changed.
    pub(crate) fn rekey(
        &mut self,
        key: (u64, u64),
        k: f64,
        now_us: i64,
        mut drop: impl FnMut(E),
    ) -> bool {
        if self.key == Some(key) {
            return false;
        }
        if self.key.is_some() {
            let k_old = self.k;
            for (id, e) in self.fresh.drain() {
                if let Some((old, _)) = self.stale.insert(id, (e, k_old)) {
                    drop(old);
                }
            }
            self.changed_us = Some(now_us);
            self.hold = true;
        }
        self.key = Some(key);
        self.k = k;
        true
    }

    /// The key has not changed for `interval_us` (or never changed): work
    /// ahead of time is worth doing again.
    pub(crate) fn settled(&self, now_us: i64, interval_us: f64) -> bool {
        self.settle_left_us(now_us, interval_us) <= 0.0
    }

    /// µs until [`Self::settled`] holds if the key stays (≤ 0: settled).
    pub(crate) fn settle_left_us(&self, now_us: i64, interval_us: f64) -> f64 {
        self.changed_us
            .map_or(0.0, |t| interval_us - (now_us - t) as f64)
    }

    pub(crate) fn get(&self, id: u64) -> Lookup<'_, E> {
        let stale = || match self.stale.get(&id) {
            Some((e, k_old)) if *k_old > 0.0 && self.k > 0.0 => {
                Some(Lookup::Stale(e, self.k / k_old))
            }
            _ => None,
        };
        if self.hold
            && let Some(l) = stale()
        {
            return l;
        }
        if let Some(e) = self.fresh.get(&id) {
            return Lookup::Fresh(e);
        }
        stale().unwrap_or(Lookup::Missing)
    }

    pub(crate) fn has_fresh(&self, id: u64) -> bool {
        self.fresh.contains_key(&id)
    }

    /// A bitmap for the current key; replaces this comment's stale one
    /// (kept while holding: it still shows until the release).
    pub(crate) fn insert(&mut self, id: u64, e: E, mut drop: impl FnMut(E)) {
        if !self.hold
            && let Some((old, _)) = self.stale.remove(&id)
        {
            drop(old);
        }
        if let Some(old) = self.fresh.insert(id, e) {
            drop(old);
        }
    }

    /// Keeps the entries (both generations) for which `keep` holds.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&E) -> bool, mut drop: impl FnMut(E)) {
        for (_, e) in self.fresh.extract_if(|_, e| !keep(e)) {
            drop(e);
        }
        for (_, (e, _)) in self.stale.extract_if(|_, (e, _)| !keep(e)) {
            drop(e);
        }
    }

    /// The new generation covers what is on screen: forget the rest of
    /// the old one.
    pub(crate) fn drop_stale(&mut self, mut drop: impl FnMut(E)) {
        for (_, (e, _)) in self.stale.drain() {
            drop(e);
        }
    }

    /// Style change, danmaku off, teardown: nothing is kept. The key stays
    /// (a clear is not a key change).
    pub(crate) fn clear(&mut self, mut drop: impl FnMut(E)) {
        for (_, e) in self.fresh.drain() {
            drop(e);
        }
        self.drop_stale(&mut drop);
        self.hold = false;
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.fresh.is_empty() && self.stale.is_empty()
    }
}

/// Rasterized comment as plain, `Send` data (raster thread → main thread).
pub(crate) struct Raster {
    /// One bitmap per subpixel phase ([`phase_count`]), all of the same
    /// size; phase `i` has the text shifted right by `i / n` device pixels.
    /// Cairo ARGB32: native-endian premultiplied, i.e. BGRA on little endian.
    pub(crate) phases: Vec<glib::Bytes>,
    pub(crate) stride: usize,
    /// Bitmap size in device pixels.
    pub(crate) w: i32,
    pub(crate) h: i32,
    /// Text box (pango logical rect) inside the phase-0 bitmap, device pixels.
    pub(crate) box_x: i32,
    pub(crate) box_y: i32,
    pub(crate) box_w: i32,
    pub(crate) box_h: i32,
}

/// Cached comment bitmaps, one texture per subpixel phase (empty if
/// rasterization failed, so the comment is not retried every frame).
struct Entry {
    textures: Vec<gdk::Texture>,
    w: i32,
    h: i32,
    box_x: i32,
    box_y: i32,
    box_w: i32,
    box_h: i32,
    start_ms: u32,
    dur_ms: u32,
}

impl Entry {
    /// Main thread: wraps the bytes (no copy) into a `GdkMemoryTexture`.
    fn new(raster: Option<Raster>, start_ms: u32, dur_ms: u32) -> Self {
        match raster {
            Some(r) => Self {
                textures: r
                    .phases
                    .iter()
                    .map(|bytes| {
                        gdk::MemoryTexture::new(
                            r.w,
                            r.h,
                            gdk::MemoryFormat::B8g8r8a8Premultiplied,
                            bytes,
                            r.stride,
                        )
                        .upcast()
                    })
                    .collect(),
                w: r.w,
                h: r.h,
                box_x: r.box_x,
                box_y: r.box_y,
                box_w: r.box_w,
                box_h: r.box_h,
                start_ms,
                dur_ms,
            },
            None => Self {
                textures: Vec::new(),
                w: 0,
                h: 0,
                box_x: 0,
                box_y: 0,
                box_w: 0,
                box_h: 0,
                start_ms,
                dur_ms,
            },
        }
    }
}

/// Per-stage wall time of one [`rasterize`] call in µs (trace `P` row).
/// Stages not reached (early return) or not run stay 0.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RasterStages {
    /// Font description, `set_text`, `pixel_extents`.
    layout_us: u32,
    /// 1×1 surface, `update_layout`, `layout_path`, `copy_path`.
    path_us: u32,
    /// Supersampled surface creation and context setup.
    surface_us: u32,
    shadow_us: u32,
    outline_us: u32,
    fill_us: u32,
    /// `pop_group_to_source`, `paint_with_alpha`, `flush`.
    composite_us: u32,
    /// All phases' box average, or the `take_data` copy for one phase.
    downsample_us: u32,
    /// Phase count and output bitmap size of the result.
    n: u32,
    w: i32,
    h: i32,
}

/// Microseconds since `*mark`; moves `*mark` to now.
fn lap(mark: &mut Instant) -> u32 {
    let now = Instant::now();
    let us = u32::try_from(now.duration_since(*mark).as_micros()).unwrap_or(u32::MAX);
    *mark = now;
    us
}

/// Rasterizes `p` at `k` device pixels per PlayRes pixel, one bitmap per
/// subpixel phase ([`phase_count`]). Fixed comments are drawn once at 1×.
/// Scroll comments are drawn once at `N_PHASES`× horizontal resolution and
/// each phase is a box average of `N_PHASES` adjacent columns
/// ([`downsample_phases`]); their bitmaps are one pixel wider so the ¾ px
/// shift never clips. The glyph path is built (and hinted) at 1× and only
/// scaled, so the anisotropic scale cannot change glyph shapes, and the
/// outline pen is circular again after downsampling. `layout` must belong
/// to a pango context of the calling thread. `stages` receives the
/// per-stage timing (measurement only).
#[cfg(test)]
pub(crate) fn rasterize(
    layout: &pango::Layout,
    p: &Placed,
    cfg: &LayoutConfig,
    k: f64,
    stages: &mut RasterStages,
) -> Option<Raster> {
    rasterize_with_emotes(layout, p, cfg, k, None, stages).map(|(r, _)| r)
}

pub(crate) fn rasterize_with_emotes(
    layout: &pango::Layout,
    p: &Placed,
    cfg: &LayoutConfig,
    k: f64,
    bank: Option<&DmEmoteBank>,
    stages: &mut RasterStages,
) -> Option<(Raster, bool)> {
    match p.rich.as_deref() {
        Some(danmaku::DanmakuRich::Big { emote, fallback }) => {
            if let Some(img) = bank.and_then(|b| b.get(&emote.url)) {
                return rasterize_big_emote(p, cfg, k, &img, stages).map(|r| (r, false));
            }
            let mut fb = p.clone();
            fb.text = fallback.clone();
            fb.rich = None;
            rasterize_text_and_inline(layout, &fb, &fb.text, &[], cfg, k, stages).map(|r| (r, true))
        }
        Some(danmaku::DanmakuRich::Inline(segs)) => {
            if let Some(bank) = bank
                && let Some((text, emotes)) = dm_sdf::resolve_inline_emotes(segs, p.fs, k, bank)
            {
                return rasterize_text_and_inline(layout, p, &text, &emotes, cfg, k, stages)
                    .map(|r| (r, false));
            }
            rasterize_text_and_inline(layout, p, &p.text, &[], cfg, k, stages).map(|r| (r, true))
        }
        None => {
            rasterize_text_and_inline(layout, p, &p.text, &[], cfg, k, stages).map(|r| (r, false))
        }
    }
}

fn rasterize_big_emote(
    p: &Placed,
    cfg: &LayoutConfig,
    k: f64,
    img: &crate::gif_decode::DmEmoteImage,
    stages: &mut RasterStages,
) -> Option<Raster> {
    let mut mark = Instant::now();
    let box_w = p.width * k;
    let box_h = p.fs * danmaku::BIG_EMOTE_SCALE * k;
    let bw = box_w.ceil() as i32;
    let bh = box_h.ceil() as i32;
    let n = phase_count(p.kind);
    let pad = 1i32;
    let w = bw + 2 * pad + i32::from(n > 1);
    let h = bh + 2 * pad;
    let nx = i32::try_from(n).ok()?;
    if w <= 0 || h <= 0 || w > 16384 / nx || h > 16384 {
        return None;
    }
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w * nx, h).ok()?;
    {
        let cr = cairo::Context::new(&surface).ok()?;
        cr.scale(n as f64, 1.0);
        cr.push_group();
        dm_sdf::blit_emote_to_cairo(&cr, img, f64::from(pad), f64::from(pad), box_w, box_h)?;
        if p.own {
            own_frame(
                &cr,
                f64::from(pad),
                f64::from(pad),
                pango::Rectangle::new(0, 0, bw, bh),
            )?;
        }
        cr.pop_group_to_source().ok()?;
        cr.paint_with_alpha(cfg.opacity.clamp(0.0, 1.0)).ok()?;
    }
    surface.flush();
    let src_stride = usize::try_from(surface.stride()).ok()?;
    let (wu, hu) = (usize::try_from(w).ok()?, usize::try_from(h).ok()?);
    let phases = if n == 1 {
        let data = surface.take_data().ok()?;
        vec![glib::Bytes::from(&data[..])]
    } else {
        let data = surface.data().ok()?;
        downsample_phases(&data, src_stride, wu, hu, n)
            .into_iter()
            .map(glib::Bytes::from_owned)
            .collect()
    };
    let stride = if n == 1 { src_stride } else { 4 * wu };
    stages.downsample_us = lap(&mut mark);
    stages.n = u32::try_from(n).unwrap_or(u32::MAX);
    stages.w = w;
    stages.h = h;
    Some(Raster {
        phases,
        stride,
        w,
        h,
        box_x: pad,
        box_y: pad,
        box_w: bw,
        box_h: bh,
    })
}

fn rasterize_text_and_inline(
    layout: &pango::Layout,
    p: &Placed,
    text: &str,
    inline_emotes: &[ResolvedInlineEmote],
    cfg: &LayoutConfig,
    k: f64,
    stages: &mut RasterStages,
) -> Option<Raster> {
    let mut mark = Instant::now();
    let (outline, shadow) = danmaku::ass::border_values(cfg);
    let outline = outline * k;
    let shadow = shadow * k;
    let inline_mid = if inline_emotes.is_empty() {
        layout.set_attributes(None);
        let mut desc = pango::FontDescription::new();
        desc.set_family("sans");
        desc.set_absolute_size(p.fs * k * f64::from(pango::SCALE));
        desc.set_weight(if cfg.bold {
            pango::Weight::Bold
        } else {
            pango::Weight::Normal
        });
        layout.set_font_description(Some(&desc));
        layout.set_text(text);
        0
    } else {
        dm_sdf::apply_inline_layout(layout, text, inline_emotes, p.fs, k, cfg.bold)
    };
    let (ink, logical) = layout.pixel_extents();
    let min_x = ink.x().min(logical.x());
    let min_y = ink.y().min(logical.y());
    let max_x = (ink.x() + ink.width()).max(logical.x() + logical.width());
    let max_y = (ink.y() + ink.height()).max(logical.y() + logical.height());
    stages.layout_us = lap(&mut mark);
    let n = phase_count(p.kind);
    let pad = (outline.ceil() + shadow.ceil()) as i32 + 1;
    let w = max_x - min_x + 2 * pad + i32::from(n > 1);
    let h = max_y - min_y + 2 * pad;
    let nx = i32::try_from(n).ok()?;
    if w <= 0 || h <= 0 || w > 16384 / nx || h > 16384 {
        return None;
    }
    let ox = f64::from(pad - min_x);
    let oy = f64::from(pad - min_y);
    let path = {
        let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).ok()?;
        let cr = cairo::Context::new(&surface).ok()?;
        pangocairo::functions::update_layout(&cr, layout);
        cr.move_to(ox, oy);
        pangocairo::functions::layout_path(&cr, layout);
        cr.copy_path().ok()?
    };
    stages.path_us = lap(&mut mark);
    let c = |shift: u32| f64::from((p.color >> shift) & 0xff) / 255.0;
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w * nx, h).ok()?;
    {
        let cr = cairo::Context::new(&surface).ok()?;
        cr.scale(n as f64, 1.0);
        cr.push_group();
        stages.surface_us = lap(&mut mark);
        if shadow > 0.0 {
            cr.save().ok()?;
            cr.translate(shadow, shadow);
            cr.append_path(&path);
            cr.set_source_rgb(0.0, 0.0, 0.0);
            cr.fill().ok()?;
            cr.restore().ok()?;
        }
        stages.shadow_us = lap(&mut mark);
        if outline > 0.0 {
            cr.append_path(&path);
            cr.set_source_rgb(0.0, 0.0, 0.0);
            cr.set_line_width(2.0 * outline);
            cr.set_line_join(cairo::LineJoin::Round);
            cr.stroke().ok()?;
        }
        stages.outline_us = lap(&mut mark);
        cr.append_path(&path);
        cr.set_source_rgb(c(16), c(8), c(0));
        cr.fill().ok()?;
        stages.fill_us = lap(&mut mark);
        if !inline_emotes.is_empty() {
            let s = f64::from(pango::SCALE);
            let baseline = f64::from(layout.baseline()) / s;
            for em in inline_emotes {
                let pos = layout.index_to_pos(em.byte);
                let ex = ox + f64::from(pos.x().min(pos.x() + pos.width())) / s;
                let ey = oy + baseline + (f64::from(inline_mid) / s) - em.h_px * 0.5;
                dm_sdf::blit_emote_to_cairo(&cr, &em.img, ex, ey, em.w_px, em.h_px);
            }
        }
        if p.own {
            own_frame(
                &cr,
                ox + f64::from(logical.x()),
                oy + f64::from(logical.y()),
                logical,
            )?;
        }
        cr.pop_group_to_source().ok()?;
        cr.paint_with_alpha(cfg.opacity.clamp(0.0, 1.0)).ok()?;
    }
    surface.flush();
    stages.composite_us = lap(&mut mark);
    let src_stride = usize::try_from(surface.stride()).ok()?;
    let (wu, hu) = (usize::try_from(w).ok()?, usize::try_from(h).ok()?);
    let phases = if n == 1 {
        let data = surface.take_data().ok()?;
        vec![glib::Bytes::from(&data[..])]
    } else {
        let data = surface.data().ok()?;
        downsample_phases(&data, src_stride, wu, hu, n)
            .into_iter()
            .map(glib::Bytes::from_owned)
            .collect()
    };
    let stride = if n == 1 { src_stride } else { 4 * wu };
    stages.downsample_us = lap(&mut mark);
    stages.n = u32::try_from(n).unwrap_or(u32::MAX);
    stages.w = w;
    stages.h = h;
    Some(Raster {
        phases,
        stride,
        w,
        h,
        box_x: pad - min_x + logical.x(),
        box_y: pad - min_y + logical.y(),
        box_w: logical.width(),
        box_h: logical.height(),
    })
}

/// The viewer's own comment ([`Placed::own`]): a one device pixel ring in
/// [`danmaku::OWN_BORDER_RGB`] just outside the text box (pango logical
/// rect, top-left `(x, y)` in phase-0 device pixels, integers), over the
/// outline and fill and under the comment's opacity. In user space, so a
/// scroll comment's `N_PHASES`× supersampling and downsampling shift it
/// with the text in every phase. The bitmap's `pad` (≥ 1) leaves room.
fn own_frame(cr: &cairo::Context, x: f64, y: f64, logical: pango::Rectangle) -> Option<()> {
    let (w, h) = (f64::from(logical.width()), f64::from(logical.height()));
    let c = |shift: u32| f64::from((danmaku::OWN_BORDER_RGB >> shift) & 0xff) / 255.0;
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    cr.rectangle(x - 1.0, y - 1.0, w + 2.0, h + 2.0);
    cr.rectangle(x, y, w, h);
    cr.set_source_rgb(c(16), c(8), c(0));
    cr.fill().ok()?;
    cr.set_fill_rule(cairo::FillRule::Winding);
    Some(())
}

/// All `n` phases of an `n`× horizontally supersampled premultiplied
/// 4-byte bitmap (`w * n` source columns). Phase `i`, output pixel `x`
/// averages source columns `n·x − i .. n·x − i + n` (missing ones count
/// as transparent, rounding half up), i.e. the 1× image shifted right by
/// `i / n` pixels. Each phase is `h` rows of `4 * w` bytes. Every source row
/// is read once for all phases while it is in cache.
pub(crate) fn downsample_phases(
    src: &[u8],
    src_stride: usize,
    w: usize,
    h: usize,
    n: usize,
) -> Vec<Vec<u8>> {
    // A literal `n` per arm lets the compiler unroll the fixed-width window
    // sums and drop their bound checks.
    match n {
        1 => downsample_phases_n(src, src_stride, w, h, 1),
        2 => downsample_phases_n(src, src_stride, w, h, 2),
        3 => downsample_phases_n(src, src_stride, w, h, 3),
        4 => downsample_phases_n(src, src_stride, w, h, 4),
        _ => downsample_phases_n(src, src_stride, w, h, n),
    }
}

#[inline(always)]
fn downsample_phases_n(
    src: &[u8],
    src_stride: usize,
    w: usize,
    h: usize,
    n: usize,
) -> Vec<Vec<u8>> {
    // Window sums of at most `n` bytes plus `n / 2` stay within u16.
    assert!(n <= 128, "phase count {n}");
    let row_len = 4 * w;
    let mut out: Vec<Vec<u8>> = (0..n).map(|_| vec![0u8; row_len * h]).collect();
    if w == 0 || n == 0 {
        return out;
    }
    let src_row_len = row_len * n;
    let half = (n / 2) as u16;
    let div = n as u16;
    let store = |d: &mut [u8; 4], acc: [u16; 4]| {
        for ch in 0..4 {
            d[ch] = ((acc[ch] + half) / div) as u8;
        }
    };
    let add = |acc: &mut [u16; 4], pixels: &[[u8; 4]]| {
        for px in pixels {
            for ch in 0..4 {
                acc[ch] += u16::from(px[ch]);
            }
        }
    };
    for y in 0..h {
        let row = &src[y * src_stride..][..src_row_len];
        for (i, plane) in out.iter_mut().enumerate() {
            let (dst, _) = plane[y * row_len..][..row_len].as_chunks_mut::<4>();
            let (first, rest) = dst.split_at_mut(1);
            // Pixel 0 of phase i > 0 is clipped at column 0: it covers only
            // the first `n − i` columns. The right edge never clips.
            let lead = n - i;
            let mut acc = [0u16; 4];
            add(&mut acc, row[..4 * lead].as_chunks::<4>().0);
            store(&mut first[0], acc);
            // Pixels 1.. start at column n·x − i: consecutive full windows.
            let windows = row[4 * lead..].chunks_exact(4 * n);
            for (d, win) in rest.iter_mut().zip(windows) {
                let mut acc = [0u16; 4];
                add(&mut acc, win.as_chunks::<4>().0);
                store(d, acc);
            }
        }
    }
    out
}

/// Main-thread layout for the synchronous fallback (default font map).
fn measure_layout() -> Option<pango::Layout> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).ok()?;
    let cr = cairo::Context::new(&surface).ok()?;
    Some(pangocairo::functions::create_layout(&cr))
}

/// One batch for the raster thread.
struct Job {
    generation: u64,
    bank_ver: u64,
    /// Device pixels per PlayRes pixel.
    k: f64,
    cfg: LayoutConfig,
    /// `(item, urgent)`: urgent items were already live when requested.
    items: Vec<(Placed, bool)>,
    queued: Instant,
}

/// One result of the raster thread.
struct Done {
    generation: u64,
    bank_ver: u64,
    id: u64,
    start_ms: u32,
    dur_ms: u32,
    urgent: bool,
    /// Not rasterized: the comment was out of the keep window (seek).
    skipped: bool,
    missing_emote: bool,
    raster: Option<Raster>,
    queued: Instant,
    raster_us: u64,
    /// Per-stage timing of `raster_us` (all 0 when skipped).
    stages: RasterStages,
}

/// State the raster thread reads without a round trip to the main thread.
struct Shared {
    /// Current style generation; queued items of older ones are skipped.
    generation: AtomicU64,
    /// Latest drawn position (ms of video time, `f64` bits).
    now_ms: AtomicU64,
}

/// Results handed to the main thread: coalesced idle dispatch, as in
/// `video_offload::Mailbox`.
struct Mailbox {
    done: Mutex<Vec<Done>>,
    pending: AtomicBool,
    /// Created on the main thread; only upgraded there.
    overlay: glib::SendWeakRef<DanmakuOverlay>,
}

impl Mailbox {
    /// Raster thread.
    fn post(self: &Arc<Self>, done: Done) {
        self.done
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(done);
        if self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let this = Arc::clone(self);
        glib::idle_add_full(glib::Priority::DEFAULT, move || {
            this.dispatch();
            glib::ControlFlow::Break
        });
    }

    /// Main thread.
    fn dispatch(&self) {
        self.pending.store(false, Ordering::Release);
        let done = std::mem::take(&mut *self.done.lock().unwrap_or_else(|p| p.into_inner()));
        if let Some(overlay) = self.overlay.upgrade() {
            overlay.imp().accept(done);
        }
    }
}

/// Handle of the overlay's `dm-raster` thread. Dropping it closes the
/// channel; the thread exits after the item it is drawing.
struct Worker {
    tx: mpsc::Sender<Job>,
    shared: Arc<Shared>,
}

impl Worker {
    fn spawn(
        overlay: &DanmakuOverlay,
        generation: u64,
        emote_bank: Option<Arc<DmEmoteBank>>,
    ) -> Option<Self> {
        let (tx, rx) = mpsc::channel::<Job>();
        let shared = Arc::new(Shared {
            generation: AtomicU64::new(generation),
            now_ms: AtomicU64::new(0f64.to_bits()),
        });
        let mailbox = Arc::new(Mailbox {
            done: Mutex::new(Vec::new()),
            pending: AtomicBool::new(false),
            overlay: glib::SendWeakRef::from(overlay.downgrade()),
        });
        let thread_shared = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("dm-raster".into())
            .spawn(move || raster_thread(rx, &thread_shared, &mailbox, emote_bank.as_deref()));
        match spawned {
            Ok(_) => Some(Self { tx, shared }),
            Err(e) => {
                tracing::warn!(error = %e, "cannot start danmaku raster thread");
                None
            }
        }
    }
}

/// Raster thread body. Its own pangocairo font map and layout live for the
/// whole thread (pango objects are not thread-safe; the main thread keeps
/// the default font map), so font loading is paid once.
fn raster_thread(
    rx: mpsc::Receiver<Job>,
    shared: &Shared,
    mailbox: &Arc<Mailbox>,
    bank: Option<&DmEmoteBank>,
) {
    let font_map = pangocairo::FontMap::new();
    let context = font_map.create_context();
    let layout = pango::Layout::new(&context);
    while let Ok(job) = rx.recv() {
        for (p, urgent) in job.items {
            if shared.generation.load(Ordering::Acquire) != job.generation {
                // The main thread forgot these ids; nothing to report.
                break;
            }
            let now_ms = f64::from_bits(shared.now_ms.load(Ordering::Relaxed));
            let started = Instant::now();
            let skipped = !keep_cached(p.time_ms, p.duration_ms, now_ms, KEEP_AHEAD_MS);
            let mut stages = RasterStages::default();
            let (raster, missing_emote) = if skipped {
                (None, false)
            } else {
                match rasterize_with_emotes(&layout, &p, &job.cfg, job.k, bank, &mut stages) {
                    Some((r, miss)) => (Some(r), miss),
                    None => (None, false),
                }
            };
            mailbox.post(Done {
                generation: job.generation,
                bank_ver: job.bank_ver,
                id: p.id,
                start_ms: p.time_ms,
                dur_ms: p.duration_ms,
                urgent,
                skipped,
                missing_emote,
                raster,
                queued: job.queued,
                raster_us: u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                stages,
            });
        }
    }
}

/// Per-frame timestamps from the frame clock signals (trace only). Our
/// handlers run after GTK's own handlers of the same signal, so each value
/// is roughly the end of that phase; `paint` includes GTK's snapshot and
/// GSK render of the whole window.
#[derive(Default)]
struct FramePhases {
    before_paint: Cell<i64>,
    update: Cell<i64>,
    layout: Cell<i64>,
    paint: Cell<i64>,
    snap_start: Cell<i64>,
    snap_us: Cell<i64>,
    sync_raster: Cell<u32>,
    /// Prefetched bitmaps inserted since the previous frame.
    inserted: Cell<u32>,
}

impl FramePhases {
    fn begin(&self, now: i64) {
        self.before_paint.set(now);
        self.update.set(0);
        self.layout.set(0);
        self.paint.set(0);
        self.snap_start.set(0);
        self.snap_us.set(0);
        self.sync_raster.set(0);
    }
}

/// Per-second diagnostics of the GTK presentation (`BILINUX_STATS=1`
/// only; logged as `dm drag: gtk …` in seconds where the overlay drew or a
/// frame was late), fed by the snapshot and the frame clock hooks:
/// - `draws` (overlay snapshots), `stale` (of those with a stretched stale
///   bitmap), `releases` (freeze holds ended);
/// - `snap`: overlay snapshot time, avg / max µs;
/// - `gaps`: frame clock frames more than 6 ms after the previous one
///   (≤ 100 ms apart only, so idle stretches do not count), and the
///   largest such interval in ms;
/// - `layout` / `paint`: GTK's layout phase and paint phase (snapshot of
///   the whole window + GSK render) per frame, avg / max µs, from the
///   phase signals (our handlers run after GTK's, so each stamp is about
///   the end of that phase).
#[derive(Default)]
struct GtkDrag {
    on: Cell<bool>,
    since_us: Cell<i64>,
    last_frame_us: Cell<i64>,
    frames: Cell<u32>,
    draws: Cell<u32>,
    stale_draws: Cell<u32>,
    releases: Cell<u32>,
    snap_sum: Cell<i64>,
    snap_max: Cell<i64>,
    gaps: Cell<u32>,
    gap_max: Cell<i64>,
    layout_sum: Cell<i64>,
    layout_max: Cell<i64>,
    paint_sum: Cell<i64>,
    paint_max: Cell<i64>,
}

/// A frame clock interval counted as a gap (µs): over 6 ms, up to 100 ms.
fn is_frame_gap(dt_us: i64) -> bool {
    dt_us > 6_000 && dt_us <= 100_000
}

impl GtkDrag {
    /// `after-paint` of a frame at `frame_us`; logs once a second.
    fn frame(&self, frame_us: i64, ph: &FramePhases, now: i64) {
        let last = self.last_frame_us.replace(frame_us);
        if last > 0 && is_frame_gap(frame_us - last) {
            self.gaps.set(self.gaps.get() + 1);
            self.gap_max.set(self.gap_max.get().max(frame_us - last));
        }
        self.frames.set(self.frames.get() + 1);
        let start = ph.before_paint.get().max(ph.update.get());
        let layout_end = ph.layout.get();
        if start > 0 && layout_end > 0 {
            let d = layout_end - start;
            self.layout_sum.set(self.layout_sum.get() + d);
            self.layout_max.set(self.layout_max.get().max(d));
        }
        let paint_end = ph.paint.get();
        if start > 0 && paint_end > 0 {
            let d = paint_end - layout_end.max(start);
            self.paint_sum.set(self.paint_sum.get() + d);
            self.paint_max.set(self.paint_max.get().max(d));
        }
        let since = self.since_us.get();
        if since == 0 {
            self.since_us.set(now);
            return;
        }
        if now - since < 1_000_000 {
            return;
        }
        let frames = i64::from(self.frames.get().max(1));
        let draws = self.draws.get();
        if draws > 0 || self.gaps.get() > 0 {
            tracing::info!(
                "dm drag: gtk frames={} draws={} stale={} releases={} snap={}/{}us gaps={} gap_max={:.1}ms layout={}/{}us paint={}/{}us",
                self.frames.get(),
                draws,
                self.stale_draws.get(),
                self.releases.get(),
                self.snap_sum.get() / i64::from(draws.max(1)),
                self.snap_max.get(),
                self.gaps.get(),
                self.gap_max.get() as f64 / 1000.0,
                self.layout_sum.get() / frames,
                self.layout_max.get(),
                self.paint_sum.get() / frames,
                self.paint_max.get(),
            );
        }
        self.reset(now);
    }

    /// Starts a new second at `now` (keeps `on` and the last frame time).
    fn reset(&self, now: i64) {
        self.since_us.set(now);
        for c in [
            &self.frames,
            &self.draws,
            &self.stale_draws,
            &self.releases,
            &self.gaps,
        ] {
            c.set(0);
        }
        for c in [
            &self.snap_sum,
            &self.snap_max,
            &self.gap_max,
            &self.layout_sum,
            &self.layout_max,
            &self.paint_sum,
            &self.paint_max,
        ] {
            c.set(0);
        }
    }
}

/// Per-second stall diagnostics of one presentation (`BILINUX_STATS=1`
/// only; logged as `dm stall: <label> …` in seconds with something to
/// report), shared by the GTK layer and the `dm-compose` thread. Fields:
/// - `frames`; `gap` / `cb`: largest interval between consecutive presented
///   frames (own: commit to commit; GTK: frame clock times of consecutive
///   overlay draws) and between frame callbacks (own only), ms; `long`:
///   presented intervals over 1.5 refresh intervals; `cpu`: largest
///   single-frame CPU (own: place + raster + GL + fence thread CPU; GTK:
///   snapshot time), µs;
/// - `clk`: over consecutive running frames, frames whose clock position
///   (`DmClock::pos_at` of the draw time) did not advance, the largest
///   backward step and the largest |Δpos − rate × Δwall|, ms;
/// - `stuck`: on-screen scroll comments whose drawn x did not decrease
///   from the previous running frame (and the longest such run of frames
///   for any comment); `back`: those whose x grew, and the largest growth
///   (device px). x is the left edge of the drawn text box in surface
///   device pixels for both bitmap kinds (fresh: whole pixel + phase;
///   stale: the stretched box as drawn, which the own path places on whole
///   device pixels, so a slow comment can count `stuck` frames while a
///   freeze holds). Frames where a comment switched between a stale and a
///   fresh bitmap (a release, or a swap without a freeze) are not judged:
///   they are counted in `swap`, with the largest |Δx| (device px, motion
///   included);
/// - `hold` (frames drawn while a freeze holds), `rel` (releases).
///
/// Two maps are swapped and reused per frame (no per-frame allocation once
/// their capacity is reached).
#[derive(Default)]
pub(crate) struct Motion {
    on: bool,
    since_us: i64,
    frames: u32,
    gap_max_us: i64,
    cb_max_us: i64,
    long: u32,
    cpu_max_us: i64,
    clk_stuck: u32,
    clk_back_ms: f64,
    clk_err_ms: f64,
    stuck: u32,
    stuck_run: u32,
    back: u32,
    back_max: f64,
    swap: u32,
    swap_max: f64,
    pub(crate) hold_frames: u32,
    pub(crate) releases: u32,
    /// Across seconds.
    last_present_us: i64,
    last_cb_us: i64,
    last_pos: Option<(i64, f64)>,
    running: bool,
    /// Scroll comments of the previous / current frame: `(x, stuck run,
    /// drawn from a stale bitmap)`.
    prev: HashMap<u64, (f64, u32, bool)>,
    cur: HashMap<u64, (f64, u32, bool)>,
}

impl Motion {
    pub(crate) fn new(on: bool) -> Self {
        Self {
            on,
            ..Self::default()
        }
    }

    pub(crate) fn on(&self) -> bool {
        self.on
    }

    /// A frame was presented at `now_us` (refresh interval `interval_us`).
    pub(crate) fn presented(&mut self, now_us: i64, interval_us: f64) {
        if !self.on {
            return;
        }
        let last = std::mem::replace(&mut self.last_present_us, now_us);
        let dt = now_us - last;
        if last > 0 && dt <= 1_000_000 {
            self.gap_max_us = self.gap_max_us.max(dt);
            if dt as f64 > 1.5 * interval_us {
                self.long += 1;
            }
        }
    }

    /// A frame callback arrived at `now_us`.
    pub(crate) fn callback(&mut self, now_us: i64) {
        if !self.on {
            return;
        }
        let last = std::mem::replace(&mut self.last_cb_us, now_us);
        if last > 0 && now_us - last <= 1_000_000 {
            self.cb_max_us = self.cb_max_us.max(now_us - last);
        }
    }

    /// Start of a drawn frame for presentation time `draw_us` at clock
    /// position `pos_s` (clock speed `rate`); `running`: the clock runs and
    /// frames are being driven (else per-comment motion is not judged).
    pub(crate) fn begin(&mut self, draw_us: i64, pos_s: f64, rate: f64, running: bool) {
        if !self.on {
            return;
        }
        self.frames += 1;
        if !running {
            self.running = false;
            self.last_pos = None;
            self.prev.clear();
            self.cur.clear();
            return;
        }
        if self.running
            && let Some((t0, p0)) = self.last_pos
        {
            let dpos_ms = (pos_s - p0) * 1000.0;
            let dwall_ms = (draw_us - t0) as f64 / 1000.0;
            if dpos_ms <= 0.0 {
                self.clk_stuck += 1;
            }
            if dpos_ms < 0.0 {
                self.clk_back_ms = self.clk_back_ms.max(-dpos_ms);
            }
            self.clk_err_ms = self.clk_err_ms.max((dpos_ms - rate * dwall_ms).abs());
        }
        self.running = true;
        self.last_pos = Some((draw_us, pos_s));
    }

    /// A scroll comment drawn in this frame with its text box left edge
    /// at surface device x `x`; `stale`: from a stretched stale bitmap.
    pub(crate) fn comment(&mut self, id: u64, x: f64, stale: bool) {
        if !self.on || !self.running {
            return;
        }
        let mut run = 0;
        if let Some(&(x0, run0, stale0)) = self.prev.get(&id) {
            if stale0 != stale {
                self.swap += 1;
                self.swap_max = self.swap_max.max((x - x0).abs());
            } else {
                if x >= x0 - 1e-6 {
                    self.stuck += 1;
                    run = run0 + 1;
                    self.stuck_run = self.stuck_run.max(run);
                }
                if x > x0 + 1e-6 {
                    self.back += 1;
                    self.back_max = self.back_max.max(x - x0);
                }
            }
        }
        self.cur.insert(id, (x, run, stale));
    }

    /// End of a drawn frame (`cpu_us`: its CPU time).
    pub(crate) fn end(&mut self, cpu_us: i64) {
        if !self.on {
            return;
        }
        self.cpu_max_us = self.cpu_max_us.max(cpu_us);
        std::mem::swap(&mut self.prev, &mut self.cur);
        self.cur.clear();
    }

    /// Whether this second has anything to report.
    fn notable(&self) -> bool {
        self.long > 0
            || self.clk_stuck > 0
            || self.clk_back_ms > 0.0
            || self.stuck > 0
            || self.back > 0
            || self.swap > 0
            || self.hold_frames > 0
            || self.releases > 0
    }

    /// Logs and resets once a second.
    pub(crate) fn tick(&mut self, now_us: i64, label: &str) {
        if !self.on {
            return;
        }
        if self.since_us == 0 {
            self.since_us = now_us;
            return;
        }
        if now_us - self.since_us < 1_000_000 {
            return;
        }
        if self.notable() {
            tracing::info!(
                "dm stall: {label} frames={} gap={:.1}ms cb={:.1}ms long={} cpu={}us clk stuck={} back={:.1}ms err={:.1}ms stuck={} run={} back={} max={:.1}px swap={} max={:.1}px hold={} rel={}",
                self.frames,
                self.gap_max_us as f64 / 1000.0,
                self.cb_max_us as f64 / 1000.0,
                self.long,
                self.cpu_max_us,
                self.clk_stuck,
                self.clk_back_ms,
                self.clk_err_ms,
                self.stuck,
                self.stuck_run,
                self.back,
                self.back_max,
                self.swap,
                self.swap_max,
                self.hold_frames,
                self.releases,
            );
        }
        *self = Self {
            on: true,
            since_us: now_us,
            last_present_us: self.last_present_us,
            last_cb_us: self.last_cb_us,
            last_pos: self.last_pos,
            running: self.running,
            prev: std::mem::take(&mut self.prev),
            cur: std::mem::take(&mut self.cur),
            ..Self::default()
        };
    }
}

/// Reference scroll comment of one traced frame (device pixels).
#[derive(Debug, Clone, Copy)]
struct RefSample {
    id: u64,
    /// Whole-pixel base of the box left edge (where the texture is placed).
    x: f64,
    /// Unrounded box left edge.
    xf: f64,
    /// Velocity per second of video time.
    v: f64,
    /// Subpixel phase drawn (`0..N_PHASES`).
    phase: usize,
    /// Effective box left edge: `x + phase / N_PHASES`.
    xe: f64,
}

/// `(frame_time, predicted presentation time)` of `clock`'s current frame
/// in monotonic µs: one refresh interval after `frame_time`. `display_hz`
/// (else 60 Hz) when the clock has no refresh info.
fn present_time(clock: &gdk::FrameClock, display_hz: f64) -> (i64, i64) {
    let frame = clock.frame_time();
    (frame, frame + refresh_interval(Some(clock), display_hz))
}

/// Refresh interval in µs: the frame clock's, else `display_hz`, else 60 Hz.
fn refresh_interval(clock: Option<&gdk::FrameClock>, display_hz: f64) -> i64 {
    if let Some(clock) = clock {
        let (interval, _) = clock.refresh_info(clock.frame_time());
        if interval > 0 {
            return interval;
        }
    }
    let hz = if display_hz.is_finite() && display_hz > 0.0 {
        display_hz
    } else {
        60.0
    };
    (1e6 / hz) as i64
}

/// `BILINUX_DM_TRACE=<path>`: per-snapshot and per-sample CSV for the
/// headless prechecks. Positions and timestamps only; no URLs, no cookies.
pub struct DmTrace {
    out: RefCell<BufWriter<File>>,
}

impl DmTrace {
    pub fn from_env() -> Option<Rc<Self>> {
        let path = std::env::var_os("BILINUX_DM_TRACE")?;
        match File::create(&path) {
            Ok(f) => {
                let mut out = BufWriter::with_capacity(64 * 1024, f);
                let _ = writeln!(
                    out,
                    "# frame_us,draw_us,pos,ref_x_dev,n_visible,snap_us,ref_id,ref_v_dev,ref_xf_dev,sync_raster,missing,ref_phase,ref_xe_dev\n\
                     # S,t_us,time_pos,pred,slew\n\
                     # R,t_us,pos,rate,paused,reason\n\
                     # F,frame_us,update_us,layout_us,paint_us,after_paint_us,prev_presentation_us,prev_refresh_us,before_paint_us,frame_counter,prev_counter,snap_start_us,snap_us,sync_raster,prefetch_inserted\n\
                     # P,t_us,id,inserted,urgent,latency_us,raster_us,layout_us,path_us,surface_us,shadow_us,outline_us,fill_us,composite_us,downsample_us,n,w,h\n\
                     # I,t_us,pos,next_pos,delay_us\n\
                     # W,t_us,pos,reason"
                );
                tracing::info!("danmaku overlay trace enabled");
                Some(Rc::new(Self {
                    out: RefCell::new(out),
                }))
            }
            Err(e) => {
                tracing::warn!(error = %e, "cannot create BILINUX_DM_TRACE file");
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn frame(
        &self,
        frame_us: i64,
        draw_us: i64,
        pos: f64,
        reference: Option<RefSample>,
        n_visible: usize,
        snap_us: i64,
        sync_raster: u32,
        missing: u32,
    ) {
        let mut out = self.out.borrow_mut();
        let _ = match reference {
            Some(r) => writeln!(
                out,
                "{frame_us},{draw_us},{pos:.6},{:.0},{n_visible},{snap_us},{},{:.3},{:.3},{sync_raster},{missing},{},{:.3}",
                r.x, r.id, r.v, r.xf, r.phase, r.xe
            ),
            None => writeln!(
                out,
                "{frame_us},{draw_us},{pos:.6},nan,{n_visible},{snap_us},0,nan,nan,{sync_raster},{missing},0,nan"
            ),
        };
    }

    /// `F` row, written from the frame clock's `after-paint`. `prev` is
    /// `(frame_counter, presentation_time, refresh_interval)` of the newest
    /// earlier frame whose timings are complete.
    fn phases(
        &self,
        clock: &gdk::FrameClock,
        ph: &FramePhases,
        after_paint: i64,
        prev: Option<(i64, i64, i64)>,
    ) {
        let (prev_counter, prev_pres, prev_refresh) = prev.unwrap_or((0, 0, 0));
        let _ = writeln!(
            self.out.borrow_mut(),
            "F,{},{},{},{},{after_paint},{prev_pres},{prev_refresh},{},{},{prev_counter},{},{},{},{}",
            clock.frame_time(),
            ph.update.get(),
            ph.layout.get(),
            ph.paint.get(),
            ph.before_paint.get(),
            clock.frame_counter(),
            ph.snap_start.get(),
            ph.snap_us.get(),
            ph.sync_raster.get(),
            ph.inserted.replace(0),
        );
    }

    /// `P` row: one raster-thread result reached the main thread. The
    /// columns after `raster_us` are its per-stage split ([`RasterStages`]).
    fn prefetch(&self, t_us: i64, d: &Done, inserted: bool) {
        let latency = u64::try_from(d.queued.elapsed().as_micros()).unwrap_or(u64::MAX);
        let s = &d.stages;
        let _ = writeln!(
            self.out.borrow_mut(),
            "P,{t_us},{},{},{},{latency},{},{},{},{},{},{},{},{},{},{},{},{}",
            d.id,
            u8::from(inserted),
            u8::from(d.urgent),
            d.raster_us,
            s.layout_us,
            s.path_us,
            s.surface_us,
            s.shadow_us,
            s.outline_us,
            s.fill_us,
            s.composite_us,
            s.downsample_us,
            s.n,
            s.w,
            s.h
        );
    }

    /// `I` row: the tick stopped for a gap. `next_pos` is the next start
    /// (`nan`: none), `delay_us` the first timer delay (`-1`: no timer).
    fn idle(&self, t_us: i64, pos: f64, next_ms: Option<u32>, delay_us: Option<u64>) {
        let next = next_ms.map_or(f64::NAN, |ms| f64::from(ms) / 1000.0);
        let delay = delay_us.map_or(-1, |d| i64::try_from(d).unwrap_or(i64::MAX));
        let _ = writeln!(self.out.borrow_mut(), "I,{t_us},{pos:.6},{next:.6},{delay}");
    }

    /// `I` row of a stop for lack of a picture: no next comment, no timer,
    /// reason `nopic` in an extra column.
    fn idle_no_picture(&self, t_us: i64, pos: f64) {
        let _ = writeln!(self.out.borrow_mut(), "I,{t_us},{pos:.6},nan,-1,nopic");
    }

    /// `W` row: a gap stop ended; `timer` = woken for the next comment,
    /// otherwise the state change that re-evaluated.
    fn wake(&self, t_us: i64, pos: f64, reason: &str) {
        let _ = writeln!(self.out.borrow_mut(), "W,{t_us},{pos:.6},{reason}");
    }

    pub fn sample(&self, t_us: i64, time_pos: f64, pred: f64, slew: f64) {
        let _ = writeln!(
            self.out.borrow_mut(),
            "S,{t_us},{time_pos:.6},{pred:.6},{slew:.5}"
        );
    }

    pub fn reanchor(&self, t_us: i64, pos: f64, rate: f64, paused: bool, reason: &str) {
        let _ = writeln!(
            self.out.borrow_mut(),
            "R,{t_us},{pos:.6},{rate:.4},{},{reason}",
            u8::from(paused)
        );
    }

    pub fn flush(&self) {
        let _ = self.out.borrow_mut().flush();
    }
}

/// Logical rectangle of a stale bitmap ([`stretched_box`]) in overlay
/// coordinates, `None` when it misses the picture.
fn stretched_rect(
    p: &Placed,
    cfg: &LayoutConfig,
    pic: Pic,
    pos_s: f64,
    e: &Entry,
    f: f64,
    scale: f64,
) -> Option<graphene::Rect> {
    if e.textures.is_empty() {
        return None;
    }
    let r = stretched_box(
        p,
        cfg,
        pic,
        pos_s,
        (e.w, e.h),
        (e.box_x, e.box_y, e.box_w, e.box_h),
        f,
        scale,
    );
    overlaps_pic(r, pic)
        .then(|| graphene::Rect::new(r.0 as f32, r.1 as f32, r.2 as f32, r.3 as f32))
}

/// [`DanmakuOverlay::place_dm`]'s callback.
type OnPlaced = Box<dyn FnOnce()>;
type OnAspectChanged = Rc<dyn Fn(f64, bool)>;

mod imp {
    use super::*;

    pub struct DanmakuOverlay {
        pub(super) video: glib::WeakRef<gtk4::Widget>,
        pub(super) clock: RefCell<Option<Rc<RefCell<DmClock>>>>,
        pub(super) stats: OnceCell<Arc<Stats>>,
        pub(super) trace: RefCell<Option<Rc<DmTrace>>>,
        pub(super) items: RefCell<Arc<[Placed]>>,
        pub(super) cfg: RefCell<LayoutConfig>,
        pub(super) max_dur_ms: Cell<u32>,
        pub(super) enabled: Cell<bool>,
        pub(super) playing: Cell<bool>,
        pub(super) cover_letterbox: Cell<bool>,
        pub(super) on_aspect_changed: RefCell<Option<OnAspectChanged>>,
        pub(super) torn_down: Cell<bool>,
        pub(super) display_hz: Cell<f64>,
        cache: RefCell<Bitmaps<Entry>>,
        pub(super) emote_bank: RefCell<Option<Arc<DmEmoteBank>>>,
        pub(super) emote_waker_id: Cell<Option<u64>>,
        pub(super) fallback_ids: RefCell<HashSet<u64>>,
        in_flight: RefCell<InFlight>,
        pub(super) worker: RefCell<Option<Worker>>,
        /// The raster thread could not be started; sync fallback only.
        worker_failed: Cell<bool>,
        tick: RefCell<Option<gtk4::TickCallbackId>>,
        /// Tick stopped for a gap (nothing on screen).
        idle: Cell<bool>,
        /// One-shot timer of the gap stop (prefetch check / wake).
        idle_timer: RefCell<Option<glib::SourceId>>,
        /// Last allocated size; a change ends a gap stop.
        alloc: Cell<(i32, i32)>,
        /// A frame showed a comment since the last open (open timing).
        first_shown: Cell<bool>,
        ref_id: Cell<u64>,
        layout: OnceCell<Option<pango::Layout>>,
        phases: Rc<FramePhases>,
        phase_hooks: RefCell<Option<(gdk::FrameClock, Vec<glib::SignalHandlerId>)>>,
        /// `dm drag: gtk` diagnostics (`BILINUX_STATS=1`).
        pub(super) gtk_drag: Rc<GtkDrag>,
        /// `dm stall: gtk` diagnostics (`BILINUX_STATS=1`).
        pub(super) motion: RefCell<Motion>,
        /// Freeze hold while paused (no tick): one wake at the settle point
        /// that only submits the lookahead ([`FREEZE_SETTLE_US`]).
        pub(super) settle_timer: RefCell<Option<glib::SourceId>>,
        /// The danmaku subsurface is available (the video has its own
        /// subsurface, nothing failed).
        pub(super) own_ok: Cell<bool>,
        /// `own_ok` went from true to false ([`Self::fail_own`]).
        pub(super) own_lost: Cell<bool>,
        /// The danmaku subsurface and its thread (while mapped and the
        /// video subsurface exists; it then draws, this widget does not);
        /// its run state (the tick's counterpart) and the geometry last
        /// sent.
        pub(super) dm: RefCell<Option<DmSurface>>,
        dm_running: Cell<bool>,
        dm_geom: Cell<Option<DmGeom>>,
        /// Generation scale last sent ([`DmMsg::GenScale`]).
        dm_k_s: Cell<Option<f64>>,
        /// Pending pre-`FileLoaded` prewarm waiting for `dm` + `dm_k_s`.
        pub(super) prewarm: RefCell<Option<PrewarmSpec>>,
        /// Whether the current `prewarm` was already sent to `dm-compose`.
        pub(super) prewarm_sent: Cell<bool>,
        /// Latest requested stacking (also for a subsurface created later).
        pub(super) dm_place: Cell<DmPlace>,
        /// [`super::DanmakuOverlay::place_dm`]'s callback, with the frame
        /// counter at the request.
        pub(super) on_placed: RefCell<Option<(i64, OnPlaced)>>,
        /// Toggled per placement request when GTK cannot force the commit
        /// (< 4.18, `BILINUX_FORCE_COMMIT=0`): the transparent node is `h` or
        /// `h − 0.5` tall, so the request's frame has damage and commits
        /// (see [`super::DanmakuOverlay::place_dm`]).
        pub(super) place_flip: Cell<bool>,
        /// `after-paint` hook while the subsurface exists
        /// ([`Self::after_gtk_paint`]).
        dm_paint_hook: RefCell<Option<(gdk::FrameClock, glib::SignalHandlerId)>>,
        pub(super) on_own_failed: RefCell<Option<Rc<dyn Fn()>>>,
    }

    impl Default for DanmakuOverlay {
        fn default() -> Self {
            Self {
                video: glib::WeakRef::new(),
                clock: RefCell::new(None),
                stats: OnceCell::new(),
                trace: RefCell::new(None),
                items: RefCell::new(Arc::from(Vec::new())),
                cfg: RefCell::new(LayoutConfig::default()),
                max_dur_ms: Cell::new(0),
                enabled: Cell::new(true),
                playing: Cell::new(false),
                cover_letterbox: Cell::new(false),
                on_aspect_changed: RefCell::new(None),
                torn_down: Cell::new(false),
                display_hz: Cell::new(0.0),
                cache: RefCell::new(Bitmaps::default()),
                emote_bank: RefCell::new(None),
                emote_waker_id: Cell::new(None),
                fallback_ids: RefCell::new(HashSet::new()),
                in_flight: RefCell::new(InFlight::default()),
                worker: RefCell::new(None),
                worker_failed: Cell::new(false),
                tick: RefCell::new(None),
                idle: Cell::new(false),
                idle_timer: RefCell::new(None),
                alloc: Cell::new((0, 0)),
                first_shown: Cell::new(false),
                ref_id: Cell::new(0),
                layout: OnceCell::new(),
                phases: Rc::new(FramePhases::default()),
                phase_hooks: RefCell::new(None),
                gtk_drag: Rc::new(GtkDrag::default()),
                motion: RefCell::new(Motion::default()),
                settle_timer: RefCell::new(None),
                own_ok: Cell::new(false),
                own_lost: Cell::new(false),
                dm: RefCell::new(None),
                dm_running: Cell::new(false),
                dm_geom: Cell::new(None),
                dm_k_s: Cell::new(None),
                prewarm: RefCell::new(None),
                prewarm_sent: Cell::new(false),
                dm_place: Cell::new(DmPlace::default()),
                on_placed: RefCell::new(None),
                place_flip: Cell::new(false),
                dm_paint_hook: RefCell::new(None),
                on_own_failed: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DanmakuOverlay {
        const NAME: &'static str = "BilinuxDanmakuOverlay";
        type Type = super::DanmakuOverlay;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for DanmakuOverlay {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_can_focus(false);
            obj.set_overflow(gtk4::Overflow::Hidden);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }
    }

    impl WidgetImpl for DanmakuOverlay {
        fn map(&self) {
            self.parent_map();
            self.reevaluate("map");
            self.refresh_own();
            self.sync_phase_hooks();
            self.obj().queue_draw();
        }

        fn unmap(&self) {
            self.parent_unmap();
            self.reevaluate("unmap");
            self.cancel_settle_timer();
            // Drops the subsurface (and answers a pending placement).
            self.refresh_own();
            self.sync_phase_hooks();
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            if self.alloc.replace((width, height)) != (width, height) && self.idle.get() {
                self.reevaluate("resize");
            }
            self.refresh_own();
            if self.dm.borrow().is_none() {
                self.report_aspect(false);
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            if self.dm.borrow().is_some() {
                // The `dm-compose` thread draws (and counts). One static
                // transparent node overlapping the video: GSK then lowers
                // GTK's offloaded video below the main surface (▽, a
                // transparent hole there) instead of raising it above, where
                // it would cover the danmaku subsurface. No damage while it
                // stays the same.
                let obj = self.obj();
                let (w, h) = (obj.width() as f32, obj.height() as f32);
                if w > 1.0 && h > 1.0 {
                    let h = if self.place_flip.get() { h - 0.5 } else { h };
                    snapshot.append_color(
                        &gdk::RGBA::new(0.0, 0.0, 0.0, 0.0),
                        &graphene::Rect::new(0.0, 0.0, w, h),
                    );
                }
                return;
            }
            self.draw(snapshot);
        }
    }

    impl DanmakuOverlay {
        /// The GTK snapshot. True when every live comment was drawn (or
        /// there was nothing to draw).
        fn draw(&self, snapshot: &gtk4::Snapshot) -> bool {
            let started = Instant::now();
            if let Some(stats) = self.stats.get() {
                stats.count_dm_paint();
            }
            if !self.enabled.get() || self.torn_down.get() {
                return true;
            }
            let items = Arc::clone(&self.items.borrow());
            if items.is_empty() {
                return true;
            }
            let obj = self.obj();
            let cfg = self.cfg.borrow().clone();
            let geometry = self.surface_geometry();
            let Some(((origin, scale), pic)) =
                geometry.zip(drawable_pic(self.picture(), cfg.play_w, cfg.play_h))
            else {
                self.stop_no_picture();
                return true;
            };
            let sy = pic.h / cfg.play_h;
            let (frame_us, draw_us) = self.draw_time();
            self.rekey(sy, scale, frame_us);
            let drag = &self.gtk_drag;
            let Some((pos, rate, clock_runs)) = self.clock.borrow().as_ref().map(|c| {
                let c = c.borrow();
                (c.pos_at(draw_us), c.rate() + c.slew(), !c.paused())
            }) else {
                return true;
            };
            let t_ms = pos * 1000.0;
            // Running: the clock moves and frames keep coming (ticking).
            let running = clock_runs && self.tick.borrow().is_some();
            let mut motion = self.motion.borrow_mut();
            let motion_on = motion.on();
            if motion_on {
                let interval = refresh_interval(obj.frame_clock().as_ref(), self.display_hz.get());
                motion.presented(frame_us, interval as f64);
                motion.begin(draw_us, pos, rate, running);
            }

            let full = pic.x <= 0.0
                && pic.y <= 0.0
                && pic.x + pic.w >= f64::from(obj.width())
                && pic.y + pic.h >= f64::from(obj.height());
            if !full {
                snapshot.push_clip(&graphene::Rect::new(
                    pic.x as f32,
                    pic.y as f32,
                    pic.w as f32,
                    pic.h as f32,
                ));
            }
            let k = sy * scale;
            let mut n_visible = 0usize;
            let mut n_live = 0usize;
            let mut sync_raster = 0u32;
            let mut missing = 0u32;
            let mut stale_drawn = 0u32;
            let mut ref_seen = false;
            let mut first_scroll: Option<RefSample> = None;
            let mut ref_out: Option<RefSample> = None;
            let prev_ref = self.ref_id.get();
            {
                let mut cache = self.cache.borrow_mut();
                if cache.holding() {
                    motion.hold_frames += 1;
                    // Freeze: all on-screen comments switch to their fresh
                    // bitmaps in this frame once the key settled and each
                    // has one.
                    let live = items[visible_range(&items, t_ms, self.max_dur_ms.get())]
                        .iter()
                        .filter(|p| is_live(p, t_ms))
                        .map(|p| p.id);
                    if cache.try_release(frame_us, live) {
                        drag.releases.set(drag.releases.get() + 1);
                        motion.releases += 1;
                    }
                }
                for p in &items[visible_range(&items, t_ms, self.max_dur_ms.get())] {
                    if !is_live(p, t_ms) {
                        continue;
                    }
                    n_live += 1;
                    if matches!(cache.get(p.id), Lookup::Missing) {
                        // Not prefetched in time (or after a style change):
                        // draw it here, within budget. A comment with a
                        // bitmap of an earlier key shows that one meanwhile
                        // (the lookahead re-rasterizes it).
                        if sync_raster >= SYNC_PER_FRAME {
                            missing += 1;
                            continue;
                        }
                        sync_raster += 1;
                        let layout = self.layout.get_or_init(measure_layout).as_ref();
                        let bank = self.emote_bank.borrow().clone();
                        let (raster, miss) = layout
                            .and_then(|l| {
                                rasterize_with_emotes(
                                    l,
                                    p,
                                    &cfg,
                                    k,
                                    bank.as_deref(),
                                    &mut RasterStages::default(),
                                )
                            })
                            .map_or((None, false), |(r, m)| (Some(r), m));
                        if miss {
                            self.fallback_ids.borrow_mut().insert(p.id);
                        } else {
                            self.fallback_ids.borrow_mut().remove(&p.id);
                        }
                        cache.insert(p.id, Entry::new(raster, p.time_ms, p.duration_ms), drop);
                    }
                    let entry = match cache.get(p.id) {
                        Lookup::Fresh(e) => e,
                        Lookup::Stale(e, f) => {
                            stale_drawn += 1;
                            if let Some(rect) = stretched_rect(p, &cfg, pic, pos, e, f, scale) {
                                n_visible += 1;
                                if motion_on && p.kind == Kind::Scroll {
                                    // Text box left edge, surface device px
                                    // (as for fresh bitmaps below).
                                    let x = (origin.0 + f64::from(rect.x())) * scale
                                        + f64::from(e.box_x) * f;
                                    motion.comment(p.id, x, true);
                                }
                                snapshot.append_scaled_texture(
                                    &e.textures[0],
                                    gsk::ScalingFilter::Linear,
                                    &rect,
                                );
                            }
                            continue;
                        }
                        Lookup::Missing => continue,
                    };
                    if entry.textures.is_empty() {
                        continue;
                    }
                    let (bx, by) = place(
                        p,
                        &cfg,
                        pic,
                        pos,
                        f64::from(entry.box_w) / scale,
                        f64::from(entry.box_h) / scale,
                    );
                    let xf = (origin.0 + bx) * scale;
                    let (dx, phase) = subpixel_split(xf, entry.textures.len());
                    let texture = &entry.textures[phase];
                    let dy = snap_device(by, origin.1, scale);
                    let rect = graphene::Rect::new(
                        ((dx - f64::from(entry.box_x)) / scale - origin.0) as f32,
                        ((dy - f64::from(entry.box_y)) / scale - origin.1) as f32,
                        (f64::from(entry.w) / scale) as f32,
                        (f64::from(entry.h) / scale) as f32,
                    );
                    if p.kind == Kind::Scroll {
                        let sample = RefSample {
                            id: p.id,
                            x: dx,
                            xf,
                            v: scroll_velocity_dev(p, pic, f64::from(entry.box_w) / scale, scale),
                            phase,
                            xe: dx + phase as f64 / entry.textures.len() as f64,
                        };
                        if p.id == prev_ref {
                            ref_seen = true;
                            ref_out = Some(sample);
                        } else if first_scroll.is_none() {
                            first_scroll = Some(sample);
                        }
                    }
                    let r = f64::from(rect.x()) + f64::from(rect.width());
                    let b = f64::from(rect.y()) + f64::from(rect.height());
                    if r <= pic.x
                        || f64::from(rect.x()) >= pic.x + pic.w
                        || b <= pic.y
                        || f64::from(rect.y()) >= pic.y + pic.h
                    {
                        continue;
                    }
                    n_visible += 1;
                    if motion_on && p.kind == Kind::Scroll {
                        motion.comment(
                            p.id,
                            dx + phase as f64 / entry.textures.len() as f64,
                            false,
                        );
                    }
                    snapshot.append_texture(texture, &rect);
                }
                cache.retain(
                    |e| keep_cached(e.start_ms, e.dur_ms, t_ms, KEEP_AHEAD_MS),
                    drop,
                );
                if stale_drawn == 0 {
                    // Every live comment has a bitmap of the current key.
                    cache.drop_stale(drop);
                }
                self.fallback_ids
                    .borrow_mut()
                    .retain(|id| cache.fresh.contains_key(id));
            }
            if !full {
                snapshot.pop();
            }
            if n_visible > 0 && !self.first_shown.replace(true) {
                crate::open_timing::mark_with("first danmaku frame", "presentation=gtk");
            }
            // Every live item without a current bitmap was counted in
            // `missing` or `stale_drawn`. While the key keeps changing
            // (a resize drag) the lookahead waits for it to settle: each
            // result would be stale a frame later ([`FREEZE_SETTLE_US`]).
            // The next ticked frame checks again; without a tick, one wake
            // at the settle point submits it (no draw), and the urgent
            // results queue the frame that swaps.
            let settled = self
                .cache
                .borrow()
                .settle_left_us(frame_us, FREEZE_SETTLE_US);
            if settled > 0.0 && self.tick.borrow().is_none() {
                self.arm_settle_timer(settled);
            }
            if settled <= 0.0 {
                self.prefetch(&items, t_ms, k, &cfg, missing > 0 || stale_drawn > 0);
            } else if let Some(worker) = self.worker.borrow().as_ref() {
                worker
                    .shared
                    .now_ms
                    .store(t_ms.to_bits(), Ordering::Relaxed);
            }
            if motion_on {
                let us = i64::try_from(started.elapsed().as_micros()).unwrap_or(i64::MAX);
                motion.end(us);
                motion.tick(glib::monotonic_time(), "gtk");
            }
            drop(motion);
            if drag.on.get() {
                drag.draws.set(drag.draws.get() + 1);
                drag.stale_draws
                    .set(drag.stale_draws.get() + u32::from(stale_drawn > 0));
                let us = i64::try_from(started.elapsed().as_micros()).unwrap_or(i64::MAX);
                drag.snap_sum.set(drag.snap_sum.get() + us);
                drag.snap_max.set(drag.snap_max.get().max(us));
            }
            if !ref_seen {
                ref_out = first_scroll;
            }
            self.ref_id.set(ref_out.map_or(0, |r| r.id));
            if let Some(trace) = self.trace.borrow().as_ref() {
                let snap_us = i64::try_from(started.elapsed().as_micros()).unwrap_or(i64::MAX);
                let ph = &self.phases;
                ph.snap_start
                    .set(glib::monotonic_time().saturating_sub(snap_us));
                ph.snap_us.set(snap_us);
                ph.sync_raster.set(ph.sync_raster.get() + sync_raster);
                trace.frame(
                    frame_us,
                    draw_us,
                    pos,
                    ref_out,
                    n_visible,
                    snap_us,
                    sync_raster,
                    missing,
                );
            }
            // An empty frame while ticking: stop until the next comment.
            if n_live == 0 && self.tick.borrow().is_some() {
                self.enter_idle();
            }
            missing == 0
        }
        /// Drops every bitmap and starts a new style generation, so queued
        /// and in-flight raster results are discarded.
        pub(super) fn reset_cache(&self) {
            self.cache.borrow_mut().clear(drop);
            self.fallback_ids.borrow_mut().clear();
            self.bump_generation();
        }

        pub(super) fn on_emote_bank_updated(&self) {
            if self.torn_down.get() {
                return;
            }
            let ids: Vec<u64> = self.fallback_ids.borrow_mut().drain().collect();
            if ids.is_empty() {
                return;
            }
            let mut cache = self.cache.borrow_mut();
            let mut evicted = false;
            for id in ids {
                if cache.fresh.remove(&id).is_some() {
                    evicted = true;
                }
            }
            drop(cache);
            if evicted {
                self.obj().queue_draw();
            }
        }

        /// Raster key of this draw (`sy`, surface scale) at `now_us`. A
        /// change keeps the bitmaps as the stale generation; queued and
        /// in-flight results of the old key are discarded.
        fn rekey(&self, sy: f64, scale: f64, now_us: i64) {
            let key = (sy.to_bits(), scale.to_bits());
            if self.cache.borrow_mut().rekey(key, sy * scale, now_us, drop) {
                self.bump_generation();
            }
        }

        fn bump_generation(&self) {
            let generation = self.in_flight.borrow_mut().bump();
            if let Some(worker) = self.worker.borrow().as_ref() {
                worker
                    .shared
                    .generation
                    .store(generation, Ordering::Release);
            }
        }

        /// Queues comments that start within the lookahead (and live ones
        /// still without a bitmap) on the raster thread, bounded by
        /// [`MAX_IN_FLIGHT`].
        fn prefetch(
            &self,
            items: &[Placed],
            t_ms: f64,
            k: f64,
            cfg: &LayoutConfig,
            include_live: bool,
        ) {
            if let Some(worker) = self.worker.borrow().as_ref() {
                worker
                    .shared
                    .now_ms
                    .store(t_ms.to_bits(), Ordering::Relaxed);
            }
            if self.worker_failed.get() {
                return;
            }
            let mut in_flight = self.in_flight.borrow_mut();
            let room = MAX_IN_FLIGHT.saturating_sub(in_flight.len());
            let picks = {
                let cache = self.cache.borrow();
                let pending = &*in_flight;
                prefetch_candidates(
                    items,
                    t_ms,
                    self.max_dur_ms.get(),
                    LOOKAHEAD_MS,
                    include_live,
                    |id| cache.has_fresh(id) || pending.contains(id),
                    room,
                )
            };
            if picks.is_empty() {
                return;
            }
            let generation = in_flight.generation();
            let mut worker = self.worker.borrow_mut();
            if worker.is_none() {
                let bank = self.emote_bank.borrow().clone();
                *worker = Worker::spawn(&self.obj(), generation, bank);
                let Some(w) = worker.as_ref() else {
                    self.worker_failed.set(true);
                    return;
                };
                w.shared.now_ms.store(t_ms.to_bits(), Ordering::Relaxed);
            }
            let Some(w) = worker.as_ref() else {
                return;
            };
            let bank_ver = self.emote_bank.borrow().as_ref().map_or(0, |b| b.version());
            let job = Job {
                generation,
                bank_ver,
                k,
                cfg: cfg.clone(),
                items: picks
                    .iter()
                    .map(|&i| (items[i].clone(), is_live(&items[i], t_ms)))
                    .collect(),
                queued: Instant::now(),
            };
            for &i in &picks {
                in_flight.insert(items[i].id);
            }
            if w.tx.send(job).is_err() {
                tracing::warn!("danmaku raster thread is gone; rasterizing on the main thread");
                in_flight.cancel(picks.iter().map(|&i| items[i].id));
                *worker = None;
                self.worker_failed.set(true);
            }
        }

        /// Main thread: results from the raster thread. Results of an older
        /// style generation (or already rasterized synchronously) are dropped.
        pub(super) fn accept(&self, done: Vec<Done>) {
            let trace = self.trace.borrow().clone();
            let now_us = if trace.is_some() {
                glib::monotonic_time()
            } else {
                0
            };
            let mut redraw = false;
            let mut inserted_n = 0u32;
            {
                let mut in_flight = self.in_flight.borrow_mut();
                let mut cache = self.cache.borrow_mut();
                let cur_bank_ver = self.emote_bank.borrow().as_ref().map_or(0, |b| b.version());
                let mut fallback_ids = self.fallback_ids.borrow_mut();
                for mut d in done {
                    let mut inserted = false;
                    if in_flight.complete(d.generation, d.id)
                        && !d.skipped
                        && !cache.has_fresh(d.id)
                    {
                        inserted = true;
                        redraw |= d.urgent;
                        cache.insert(
                            d.id,
                            Entry::new(d.raster.take(), d.start_ms, d.dur_ms),
                            drop,
                        );
                        if d.missing_emote {
                            if d.bank_ver != cur_bank_ver {
                                cache.fresh.remove(&d.id);
                                redraw = true;
                            } else {
                                fallback_ids.insert(d.id);
                            }
                        } else {
                            fallback_ids.remove(&d.id);
                        }
                    }
                    if let Some(trace) = &trace {
                        trace.prefetch(now_us, &d, inserted);
                    }
                    inserted_n += u32::from(inserted);
                }
            }
            if trace.is_some() {
                let ph = &self.phases;
                ph.inserted.set(ph.inserted.get() + inserted_n);
            }
            // Live comments that missed the sync budget: show them now even
            // when no tick is running (paused).
            if redraw {
                self.obj().queue_draw();
            }
        }

        /// Tick only queues draws, and only while there is motion to show
        /// (not during a gap stop). Idempotent.
        pub(super) fn sync_tick(&self) {
            let obj = self.obj();
            let want = self.enabled.get()
                && self.playing.get()
                && !self.torn_down.get()
                && obj.is_mapped()
                && !self.items.borrow().is_empty()
                && !self.idle.get();
            // The same decision drives the `dm-compose` thread while its
            // subsurface exists (it draws in both presentations), and the
            // GTK tick otherwise (fallback).
            let has_dm = self.dm.borrow().is_some();
            let want_dm = want && has_dm && self.dm_geom.get().is_some();
            if self.dm_running.replace(want_dm) != want_dm {
                self.dm_send(DmMsg::Run(want_dm));
            }
            let want = want && !has_dm;
            let has = self.tick.borrow().is_some();
            if want && !has {
                let id = obj.add_tick_callback(|w, _| {
                    w.queue_draw();
                    glib::ControlFlow::Continue
                });
                *self.tick.borrow_mut() = Some(id);
            } else if !want && let Some(id) = self.tick.borrow_mut().take() {
                id.remove();
            }
        }

        /// Ends a gap stop (if any) and re-applies the tick conditions; the
        /// next ticked snapshot decides about the gap again.
        pub(super) fn reevaluate(&self, reason: &str) {
            self.end_idle(reason);
            self.sync_tick();
        }

        fn end_idle(&self, reason: &str) {
            if let Some(id) = self.idle_timer.borrow_mut().take() {
                id.remove();
            }
            if self.idle.replace(false)
                && let Some(trace) = self.trace.borrow().as_ref()
            {
                let now = glib::monotonic_time();
                trace.wake(now, self.pos_now(now).unwrap_or(f64::NAN), reason);
            }
        }

        /// Clock position (s) at `now_us`, and the clock rate; `None`
        /// without a clock or while it is paused.
        fn clock_at(&self, now_us: i64) -> Option<(f64, f64)> {
            let clock = self.clock.borrow();
            let clock = clock.as_ref()?.borrow();
            (!clock.paused()).then(|| (clock.pos_at(now_us), clock.rate()))
        }

        fn pos_now(&self, now_us: i64) -> Option<f64> {
            let clock = self.clock.borrow();
            Some(clock.as_ref()?.borrow().pos_at(now_us))
        }

        /// [`idle_step`] now; `None` while the clock is paused.
        fn idle_step_now(&self, now_us: i64) -> Option<(f64, IdleStep)> {
            let (pos, rate) = self.clock_at(now_us)?;
            let lead_us = 2.0
                * refresh_interval(self.obj().frame_clock().as_ref(), self.display_hz.get()) as f64;
            let items = Arc::clone(&self.items.borrow());
            let step = idle_step(&items, self.max_dur_ms.get(), pos * 1000.0, rate, lead_us);
            Some((pos, step))
        }

        /// The snapshot drew nothing while ticking: remove the tick unless
        /// the next comment is about to start. The frame just drawn is
        /// empty, so nothing stays on screen.
        fn enter_idle(&self) {
            let now = glib::monotonic_time();
            let Some((pos, step)) = self.idle_step_now(now) else {
                return;
            };
            let (next_ms, delay_us) = match step {
                IdleStep::Run => return,
                IdleStep::Sleep { next_ms, delay_us } => (Some(next_ms), Some(delay_us)),
                IdleStep::Stop => (None, None),
            };
            self.idle.set(true);
            self.sync_tick();
            if let Some(trace) = self.trace.borrow().as_ref() {
                trace.idle(now, pos, next_ms, delay_us);
            }
            if let Some(us) = delay_us {
                self.arm_idle_timer(us);
            }
        }

        /// The snapshot has no picture to draw into (no video parameters
        /// yet, no surface, zero size) while ticking: stop like a gap
        /// without a next comment (`I` row with `nopic`). No timer; the
        /// picture-changed callback, resize, map or any other re-evaluation
        /// restarts the tick.
        pub(super) fn stop_no_picture(&self) {
            if self.tick.borrow().is_none() {
                return;
            }
            self.idle.set(true);
            self.sync_tick();
            if let Some(trace) = self.trace.borrow().as_ref() {
                let now = glib::monotonic_time();
                trace.idle_no_picture(now, self.pos_now(now).unwrap_or(f64::NAN));
            }
        }

        fn arm_idle_timer(&self, delay_us: u64) {
            let weak = self.obj().downgrade();
            let id = glib::timeout_add_local_once(
                std::time::Duration::from_micros(delay_us),
                move || {
                    if let Some(obj) = weak.upgrade() {
                        obj.imp().on_idle_timer();
                    }
                },
            );
            if let Some(old) = self.idle_timer.borrow_mut().replace(id) {
                old.remove();
            }
        }

        /// Freeze hold without a tick (paused): one wake at the settle
        /// point that only submits the lookahead to the raster thread (no
        /// draw); its results (live, so urgent) queue the draw that swaps,
        /// as after any paused prefetch. Not re-armed while pending.
        fn arm_settle_timer(&self, left_us: f64) {
            if self.settle_timer.borrow().is_some() {
                return;
            }
            let weak = self.obj().downgrade();
            let delay = std::time::Duration::from_micros(left_us.ceil() as u64 + 1000);
            let id = glib::timeout_add_local_once(delay, move || {
                if let Some(obj) = weak.upgrade() {
                    obj.imp().on_settle_timer();
                }
            });
            self.settle_timer.replace(Some(id));
        }

        pub(super) fn cancel_settle_timer(&self) {
            if let Some(id) = self.settle_timer.borrow_mut().take() {
                id.remove();
            }
        }

        /// Settle wake ([`Self::arm_settle_timer`]): rasterizes ahead at
        /// the current key, or waits again if the key changed meanwhile.
        fn on_settle_timer(&self) {
            // This source is finishing: forget its id instead of removing it.
            self.settle_timer.borrow_mut().take();
            let obj = self.obj();
            if self.torn_down.get()
                || !self.enabled.get()
                || self.dm.borrow().is_some()
                || !obj.is_mapped()
                || !self.cache.borrow().holding()
            {
                return;
            }
            let items = Arc::clone(&self.items.borrow());
            if items.is_empty() {
                return;
            }
            let cfg = self.cfg.borrow().clone();
            let Some(((_, scale), pic)) =
                self.surface_geometry()
                    .zip(drawable_pic(self.picture(), cfg.play_w, cfg.play_h))
            else {
                return;
            };
            let now = glib::monotonic_time();
            let sy = pic.h / cfg.play_h;
            // Normally a no-op (a key change queues a draw that re-keys).
            self.rekey(sy, scale, now);
            let left = self.cache.borrow().settle_left_us(now, FREEZE_SETTLE_US);
            if left > 0.0 {
                self.arm_settle_timer(left);
                return;
            }
            let Some(pos) = self.clock.borrow().as_ref().map(|c| c.borrow().pos_at(now)) else {
                return;
            };
            self.prefetch(&items, pos * 1000.0, sy * scale, &cfg, true);
        }

        /// Gap timer: submit the lookahead to the raster thread (no draw),
        /// then sleep again or re-add the tick.
        fn on_idle_timer(&self) {
            // This source is finishing: forget its id instead of removing it.
            self.idle_timer.borrow_mut().take();
            if !self.idle.get() {
                return;
            }
            let now = glib::monotonic_time();
            let Some((pos, step)) = self.idle_step_now(now) else {
                // Paused: whatever resumes the clock re-evaluates.
                return;
            };
            self.prefetch_idle(pos * 1000.0);
            match step {
                IdleStep::Run => {
                    self.end_idle("timer");
                    self.sync_tick();
                }
                IdleStep::Sleep { delay_us, .. } => self.arm_idle_timer(delay_us),
                IdleStep::Stop => {}
            }
        }

        /// The snapshot's prefetch at `t_ms`, for a gap (no snapshot runs).
        fn prefetch_idle(&self, t_ms: f64) {
            // The `dm-compose` thread rasterizes its own lookahead.
            self.dm_send(DmMsg::Prefetch);
            if self.dm.borrow().is_some() {
                return;
            }
            let items = Arc::clone(&self.items.borrow());
            let Some((_, scale)) = self.surface_geometry() else {
                return;
            };
            let Some(pic) = self.picture() else {
                return;
            };
            let cfg = self.cfg.borrow().clone();
            if pic.h <= 0.0 || cfg.play_h <= 0.0 {
                return;
            }
            let sy = pic.h / cfg.play_h;
            self.rekey(sy, scale, glib::monotonic_time());
            self.prefetch(&items, t_ms, sy * scale, &cfg, true);
        }

        /// Sends `msg` to the `dm-compose` thread, if any.
        pub(super) fn dm_send(&self, msg: DmMsg) {
            if let Some(s) = self.dm.borrow().as_ref() {
                s.send(msg);
            }
        }

        /// A copy of the clock for the thread (every clock change).
        pub(super) fn dm_send_clock(&self) {
            if self.dm.borrow().is_none() {
                return;
            }
            let clock = self.clock.borrow().as_ref().map(|c| c.borrow().clone());
            if let Some(c) = clock {
                self.dm_send(DmMsg::Clock(c));
            }
        }

        pub(super) fn dm_send_items(&self) {
            if self.dm.borrow().is_none() {
                return;
            }
            self.dm_send(DmMsg::Items {
                items: Arc::clone(&self.items.borrow()),
                cfg: self.cfg.borrow().clone(),
                max_dur_ms: self.max_dur_ms.get(),
            });
        }

        pub(super) fn clear_prewarm(&self) {
            self.prewarm.borrow_mut().take();
            self.prewarm_sent.set(false);
        }

        pub(super) fn try_send_prewarm(&self) {
            if self.torn_down.get()
                || !self.enabled.get()
                || self.dm.borrow().is_none()
                || self.dm_k_s.get().is_none()
                || self.prewarm_sent.get()
            {
                return;
            }
            let msg = {
                let prewarm = self.prewarm.borrow();
                let Some(spec) = prewarm.as_ref() else {
                    return;
                };
                DmMsg::Prewarm {
                    items: Arc::clone(&spec.items),
                    cfg: spec.cfg.clone(),
                    max_dur_ms: spec.max_dur_ms,
                    start_ms: spec.start_ms,
                }
            };
            self.prewarm_sent.set(true);
            self.dm_send(msg);
        }

        /// Main thread: an [`DmEvent`] from `dm-compose`.
        fn on_dm_event(&self, event: DmEvent) {
            match event {
                // An empty running frame: the gap decision the snapshot
                // makes otherwise.
                DmEvent::Empty => {
                    if self.dm_running.get() {
                        self.enter_idle();
                    }
                }
                DmEvent::Exited(reason) => {
                    tracing::warn!(
                        error = %reason,
                        "danmaku subsurface thread stopped; using GTK presentation"
                    );
                    self.own_failed();
                }
            }
        }

        /// The danmaku subsurface cannot be used any more: the owner of the
        /// presentation switches everything back (and calls `fail_own`).
        fn own_failed(&self) {
            let hook = self.on_own_failed.borrow().clone();
            match hook {
                Some(f) => f(),
                None => self.fail_own(),
            }
        }

        /// End of every GTK frame while the subsurface exists: in GTK
        /// presentation, ask for `place_below(toplevel)` again (GTK may have
        /// restacked its video above us in this frame; see
        /// [`DmSurface::restack_below_main`]); then answer a placement
        /// requested before this frame (its commit carried the request).
        fn after_gtk_paint(&self, frame: i64) {
            if let Some(s) = self.dm.borrow().as_ref() {
                s.restack_below_main();
            }
            let due = self
                .on_placed
                .borrow()
                .as_ref()
                .is_some_and(|(asked, _)| frame > *asked);
            if !due {
                return;
            }
            let placed = self.on_placed.borrow_mut().take();
            if let Some((_, f)) = placed {
                tracing::info!(
                    place = self.dm_place.get().label(),
                    "danmaku subsurface stacking applied"
                );
                f();
            }
        }

        /// Drops the subsurface; a pending placement answers at once
        /// (nothing of ours is on screen any more).
        fn stop_dm(&self) {
            if let Some((clock, id)) = self.dm_paint_hook.take() {
                clock.disconnect(id);
            }
            let had = self.dm.take().is_some();
            self.dm_running.set(false);
            self.dm_geom.set(None);
            self.prewarm_sent.set(false);
            if had {
                // The snapshot goes back to the bitmap layer.
                self.obj().queue_draw();
            }
            let placed = self.on_placed.borrow_mut().take();
            if let Some((_, f)) = placed {
                f();
            }
        }

        /// Creates / drops the danmaku subsurface to follow the video
        /// subsurface and this widget's mapping, and pushes the picture
        /// geometry.
        pub(super) fn refresh_own(&self) {
            self.refresh_own_with(false);
        }

        pub(super) fn refresh_own_with(&self, discrete: bool) {
            if !self.own_ok.get() {
                return;
            }
            let obj = self.obj();
            let Some(view) = self
                .video
                .upgrade()
                .and_then(|w| w.downcast::<VideoView>().ok())
            else {
                self.stop_dm();
                return;
            };
            let above = (obj.is_mapped() && !self.torn_down.get())
                .then(|| view.own_video_surface())
                .flatten();
            let Some(above) = above else {
                self.stop_dm();
                self.sync_tick();
                return;
            };
            if self.dm.borrow().is_none() {
                let Some(toplevel) = obj.native().and_then(|n| n.surface()) else {
                    return;
                };
                let Some(stats) = self.stats.get().cloned() else {
                    return;
                };
                let weak = glib::SendWeakRef::from(obj.downgrade());
                let on_event = Box::new(move |event: DmEvent| {
                    let weak = weak.clone();
                    glib::MainContext::default().invoke(move || {
                        if let Some(obj) = weak.upgrade() {
                            obj.imp().on_dm_event(event);
                        }
                    });
                });
                let place = self.dm_place.get();
                let bank = self.emote_bank.borrow().clone();
                match DmSurface::new(&toplevel, &above, place, stats, bank, on_event) {
                    Ok(s) => {
                        self.dm.replace(Some(s));
                        self.dm_running.set(false);
                        self.dm_geom.set(None);
                        self.dm_k_s.set(None);
                        let hz = self.display_hz.get();
                        if hz > 0.0 {
                            self.dm_send(DmMsg::DisplayHz(hz));
                        }
                        self.dm_send_items();
                        self.dm_send_clock();
                        self.dm_send(DmMsg::Show(self.enabled.get()));
                        if let Some(clock) = obj.frame_clock() {
                            let weak = obj.downgrade();
                            let id = clock.connect_after_paint(move |clock| {
                                if let Some(obj) = weak.upgrade() {
                                    obj.imp().after_gtk_paint(clock.frame_counter());
                                }
                            });
                            if let Some((old, old_id)) =
                                self.dm_paint_hook.replace(Some((clock, id)))
                            {
                                old.disconnect(old_id);
                            }
                        }
                        // The thread draws from now on, in both
                        // presentations: GTK's bitmaps are not needed.
                        self.reset_cache();
                        tracing::debug!(place = place.label(), "danmaku subsurface stacked");
                        // Stacking is parent state; the snapshot changes to
                        // the transparent node.
                        obj.queue_draw();
                    }
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "danmaku subsurface unavailable; using GTK presentation"
                        );
                        self.own_failed();
                        return;
                    }
                }
            }
            // Before the geometry: the thread then draws the new picture
            // with fields of the right scale.
            if let Some(k) = self.gen_scale(&view)
                && self.dm_k_s.get() != Some(k)
            {
                self.dm_k_s.set(Some(k));
                self.dm_send(DmMsg::GenScale(k));
            }
            self.try_send_prewarm();
            let geometry = if self.cover_letterbox.get() {
                view.own_cell()
            } else {
                view.own_picture()
            };
            if let Some(g) = geometry
                && self.dm_geom.get() != Some(g)
            {
                self.dm_geom.set(Some(g));
                let moved = self
                    .dm
                    .borrow_mut()
                    .as_mut()
                    .is_some_and(|s| s.set_geometry(g));
                if moved {
                    // Subsurface position is parent state: GTK commits the
                    // toplevel on its next frame.
                    self.commit_parent_state();
                }
            }
            self.sync_tick();
            self.report_aspect(discrete);
        }

        /// Subsurface position and stacking need a parent commit even
        /// while paused and GTK's snapshot has no other damage.
        pub(super) fn commit_parent_state(&self) {
            let obj = self.obj();
            let forced = obj
                .native()
                .and_then(|n| n.surface())
                .is_some_and(|s| force_commit::force_next_commit(&s));
            if !forced {
                self.place_flip.set(!self.place_flip.get());
            }
            obj.queue_draw();
        }

        pub(super) fn report_aspect(&self, discrete: bool) {
            if self.torn_down.get() {
                return;
            }
            let frame = if self.dm.borrow().is_some() {
                self.dm_geom.get().map(|g| Pic {
                    x: g.x,
                    y: g.y,
                    w: g.w,
                    h: g.h,
                })
            } else {
                self.picture()
            };
            let Some(pic) =
                frame.filter(|p| p.w.is_finite() && p.h.is_finite() && p.w > 0.0 && p.h > 0.0)
            else {
                return;
            };
            // The geometry and callback borrows are gone before re-entry.
            self.notify_aspect(pic.w / pic.h, discrete);
        }

        fn notify_aspect(&self, aspect: f64, discrete: bool) {
            let callback = self.on_aspect_changed.borrow().clone();
            if let Some(f) = callback {
                f(aspect, discrete);
            }
        }

        /// Generation scale of the danmaku distance fields: the largest
        /// fullscreen picture over the display's monitors (device px) for
        /// the current picture aspect, per PlayRes pixel.
        fn gen_scale(&self, view: &VideoView) -> Option<f64> {
            let monitors = self.obj().display().monitors();
            let outputs: Vec<(f64, f64)> = (0..monitors.n_items())
                .filter_map(|i| monitors.item(i).and_downcast::<gdk::Monitor>())
                .map(|m| {
                    let g = m.geometry();
                    let s = m.scale();
                    (f64::from(g.width()) * s, f64::from(g.height()) * s)
                })
                .collect();
            let play_h = self.cfg.borrow().play_h;
            let aspect = (!self.cover_letterbox.get())
                .then(|| view.fullscreen_aspect())
                .flatten();
            crate::widgets::dm_sdf::k_s(outputs, aspect, play_h)
        }

        /// [`super::DanmakuOverlay::fail_own`]: GTK draws from now on.
        pub(super) fn fail_own(&self) {
            if !self.own_ok.replace(false) {
                return;
            }
            self.own_lost.set(true);
            self.clear_prewarm();
            // The presenter already switched to GTK for good: no switch
            // step may run any more.
            self.on_placed.borrow_mut().take();
            self.stop_dm();
            if let Some(view) = self
                .video
                .upgrade()
                .and_then(|w| w.downcast::<VideoView>().ok())
            {
                view.set_own_listener(None);
            }
            self.reevaluate("own-failed");
            self.obj().queue_draw();
        }

        /// Frame clock phase hooks for the `F` trace rows: connected only
        /// while tracing and mapped, so they cost nothing otherwise.
        pub(super) fn sync_phase_hooks(&self) {
            let obj = self.obj();
            let trace = self.trace.borrow().clone();
            let drag = Rc::clone(&self.gtk_drag);
            let want =
                (trace.is_some() || drag.on.get()) && obj.is_mapped() && !self.torn_down.get();
            let mut hooks = self.phase_hooks.borrow_mut();
            if !want {
                if let Some((clock, ids)) = hooks.take() {
                    for id in ids {
                        clock.disconnect(id);
                    }
                }
                return;
            }
            if hooks.is_some() {
                return;
            }
            let Some(clock) = obj.frame_clock() else {
                return;
            };
            let mut ids = Vec::with_capacity(5);
            let ph = Rc::clone(&self.phases);
            ids.push(clock.connect_before_paint(move |_| ph.begin(glib::monotonic_time())));
            let ph = Rc::clone(&self.phases);
            ids.push(clock.connect_update(move |_| ph.update.set(glib::monotonic_time())));
            let ph = Rc::clone(&self.phases);
            ids.push(clock.connect_layout(move |_| ph.layout.set(glib::monotonic_time())));
            let ph = Rc::clone(&self.phases);
            ids.push(clock.connect_paint(move |_| ph.paint.set(glib::monotonic_time())));
            let ph = Rc::clone(&self.phases);
            ids.push(clock.connect_after_paint(move |clock| {
                let now = glib::monotonic_time();
                if drag.on.get() {
                    drag.frame(clock.frame_time(), &ph, now);
                }
                let Some(trace) = trace.as_ref() else {
                    return;
                };
                let counter = clock.frame_counter();
                let prev = (1..=8).find_map(|back| {
                    clock
                        .timings(counter - back)
                        .filter(|t| t.is_complete() && t.presentation_time() != 0)
                        .map(|t| {
                            (
                                t.frame_counter(),
                                t.presentation_time(),
                                t.refresh_interval(),
                            )
                        })
                });
                trace.phases(clock, &ph, now, prev);
            }));
            *hooks = Some((clock, ids));
        }

        /// `(frame_time, predicted presentation time)` in monotonic µs.
        fn draw_time(&self) -> (i64, i64) {
            let Some(clock) = self.obj().frame_clock() else {
                let now = glib::monotonic_time();
                return (now, now);
            };
            present_time(&clock, self.display_hz.get())
        }

        /// This widget's origin in surface coordinates and the surface's
        /// fractional scale.
        fn surface_geometry(&self) -> Option<((f64, f64), f64)> {
            let obj = self.obj();
            let native = obj.native()?;
            let scale = native.surface()?.scale();
            if !(scale.is_finite() && scale > 0.0) {
                return None;
            }
            let point = obj.compute_point(&native, &graphene::Point::new(0.0, 0.0))?;
            let (sx, sy) = native.surface_transform();
            Some((
                (f64::from(point.x()) + sx, f64::from(point.y()) + sy),
                scale,
            ))
        }

        /// The video picture in this widget's coordinates: the offload
        /// texture rectangle, or where mpv draws inside the GLArea. Both
        /// are cached by the video widget (no mpv read here).
        fn picture(&self) -> Option<Pic> {
            let video = self.video.upgrade()?;
            if self.cover_letterbox.get() {
                super::frame_in(&video, &*self.obj(), true)
            } else {
                super::picture_in(&video, &*self.obj())
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn aspect_listener_can_clear_itself_and_reenter_without_a_cycle() {
            let overlay = Rc::new(DanmakuOverlay::default());
            let weak = Rc::downgrade(&overlay);
            let calls = Rc::new(Cell::new(0));
            let seen = Rc::clone(&calls);
            *overlay.on_aspect_changed.borrow_mut() = Some(Rc::new(move |aspect, discrete| {
                assert_eq!(aspect, 9.0 / 16.0);
                assert!(discrete);
                seen.set(seen.get() + 1);
                let overlay = weak.upgrade().unwrap();
                overlay.on_aspect_changed.borrow_mut().take();
                overlay.notify_aspect(1.0, false);
            }));
            overlay.notify_aspect(9.0 / 16.0, true);
            assert_eq!(calls.get(), 1);
            assert!(overlay.on_aspect_changed.borrow().is_none());
            assert_eq!(Rc::strong_count(&overlay), 1);
        }

        #[test]
        fn prewarm_waits_for_dm_and_gen_scale_and_clears_cleanly() {
            let overlay = DanmakuOverlay::default();
            let cfg = LayoutConfig::default();
            *overlay.prewarm.borrow_mut() = Some(PrewarmSpec {
                items: Arc::from(Vec::new()),
                cfg,
                max_dur_ms: 6000,
                start_ms: 0.0,
            });
            // Neither `dm` nor `dm_k_s` is ready: must not mark as sent.
            overlay.try_send_prewarm();
            assert!(!overlay.prewarm_sent.get());
            assert!(overlay.prewarm.borrow().is_some());

            overlay.prewarm_sent.set(true);
            overlay.clear_prewarm();
            assert!(!overlay.prewarm_sent.get());
            assert!(overlay.prewarm.borrow().is_none());
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn frame_width_and_subtitle_band_preserve_bitmap_style() {
        let cfg = LayoutConfig::default();
        let narrow = LayoutConfig {
            play_w: 608.0,
            bottom_reserve: 0.168,
            ..cfg.clone()
        };
        assert_eq!(bitmap_style(&cfg), bitmap_style(&narrow));
        for changed in [
            LayoutConfig {
                bold: true,
                ..narrow.clone()
            },
            LayoutConfig {
                base_fs: 48.0,
                ..narrow.clone()
            },
            LayoutConfig {
                opacity: 0.5,
                ..narrow.clone()
            },
            LayoutConfig {
                border: danmaku::BorderStyle::Shadow,
                ..narrow
            },
        ] {
            assert_ne!(bitmap_style(&cfg), bitmap_style(&changed));
        }
    }

    #[test]
    fn max_dur_and_start_ms_helpers_handle_bounds() {
        let cfg = LayoutConfig::default();
        assert_eq!(
            compute_max_dur_ms(&[], &cfg),
            cfg.scroll_ms.max(cfg.fixed_ms)
        );
        let long = vec![placed(1, 0, Kind::Scroll, 12_000)];
        assert_eq!(compute_max_dur_ms(&long, &cfg), 12_000);

        assert_eq!(normalize_start_ms(0.0), 0.0);
        assert_eq!(normalize_start_ms(83.5), 83_500.0);
        for bad in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(normalize_start_ms(bad), 0.0);
        }
    }

    /// Reference (pre-optimisation) single-phase downsample: phase `i` of
    /// an `n`× horizontally supersampled premultiplied 4-byte bitmap.
    fn downsample_phase_ref(
        src: &[u8],
        src_stride: usize,
        w: usize,
        h: usize,
        n: usize,
        i: usize,
    ) -> Vec<u8> {
        let mut out = vec![0u8; 4 * w * h];
        let src_w = w * n;
        let half = (n / 2) as u32;
        for y in 0..h {
            let row = &src[y * src_stride..y * src_stride + 4 * src_w];
            let dst = &mut out[y * 4 * w..(y + 1) * 4 * w];
            for x in 0..w {
                let mut acc = [0u32; 4];
                let first = (n * x).saturating_sub(i);
                let last = (n * x + n - i).min(src_w);
                for col in first..last {
                    let px = &row[4 * col..4 * col + 4];
                    for ch in 0..4 {
                        acc[ch] += u32::from(px[ch]);
                    }
                }
                for ch in 0..4 {
                    dst[4 * x + ch] = ((acc[ch] + half) / n as u32) as u8;
                }
            }
        }
        out
    }

    fn placed(id: u64, time_ms: u32, kind: Kind, dur: u32) -> Placed {
        Placed {
            id,
            time_ms,
            kind,
            color: 0xffffff,
            fs: 36.0,
            text: "x".into(),
            y: 100.0,
            width: 180.0,
            duration_ms: dur,
            own: false,
            rich: None,
        }
    }

    const PIC: Pic = Pic {
        x: 10.0,
        y: 20.0,
        w: 960.0,
        h: 540.0,
    };

    #[test]
    fn visible_range_bounds() {
        let items: Vec<Placed> = [0, 1000, 2000, 5000, 9000]
            .iter()
            .enumerate()
            .map(|(i, &t)| placed(i as u64, t, Kind::Scroll, 6000))
            .collect();
        let ids = |t_ms: f64| -> Vec<u64> {
            items[visible_range(&items, t_ms, 6000)]
                .iter()
                .filter(|p| is_live(p, t_ms))
                .map(|p| p.id)
                .collect()
        };
        assert_eq!(ids(0.0), [0]);
        assert_eq!(ids(5999.0), [0, 1, 2, 3]);
        assert_eq!(ids(6000.0), [1, 2, 3]);
        assert_eq!(ids(9000.0), [3, 4]);
        assert_eq!(ids(20_000.0), Vec::<u64>::new());
        assert_eq!(ids(-1.0), Vec::<u64>::new());
        assert!(visible_range(&[], 100.0, 6000).is_empty());
    }

    #[test]
    fn visible_range_uses_max_duration() {
        // Mixed durations: the range bound is the longest one.
        let items = vec![
            placed(1, 0, Kind::Top, 4000),
            placed(2, 0, Kind::Scroll, 6000),
        ];
        let r = visible_range(&items, 5000.0, 6000);
        let live: Vec<u64> = items[r]
            .iter()
            .filter(|p| is_live(p, 5000.0))
            .map(|p| p.id)
            .collect();
        assert_eq!(live, [2]);
    }

    #[test]
    fn scroll_follows_ass_move() {
        let cfg = LayoutConfig::default();
        let p = placed(1, 1000, Kind::Scroll, 6000);
        // Start: left edge at play_w (right edge of the picture).
        let (x, y) = place(&p, &cfg, PIC, 1.0, 90.0, 20.0);
        assert!((x - (PIC.x + PIC.w)).abs() < 1e-9);
        assert!((y - (PIC.y + 50.0)).abs() < 1e-9);
        // End: left edge at −width (scaled by sx = 0.5).
        let (x, _) = place(&p, &cfg, PIC, 7.0, 90.0, 20.0);
        assert!((x - (PIC.x - 90.0)).abs() < 1e-9);
        // Halfway, linear.
        let (x, _) = place(&p, &cfg, PIC, 4.0, 90.0, 20.0);
        assert!((x - (PIC.x + 0.5 * (1920.0 - 2100.0 / 2.0))).abs() < 1e-9);
    }

    #[test]
    fn scroll_velocity_matches_place_step() {
        let cfg = LayoutConfig::default();
        let p = placed(1, 0, Kind::Scroll, 6000);
        let scale = 1.5;
        let box_w = p.width * 0.5;
        let v = scroll_velocity_dev(&p, PIC, box_w, scale);
        let (x0, _) = place(&p, &cfg, PIC, 1.0, box_w, 18.0);
        let (x1, _) = place(&p, &cfg, PIC, 1.1, box_w, 18.0);
        assert!(((x1 - x0) * scale - v * 0.1).abs() < 1e-9);
    }

    #[test]
    fn changing_virtual_width_never_moves_live_comments() {
        let wide = LayoutConfig::default();
        let narrow = LayoutConfig {
            play_w: 608.0,
            ..wide.clone()
        };
        for pic in [
            PIC,
            Pic {
                x: 30.0,
                y: 15.0,
                w: 540.0,
                h: 960.0,
            },
        ] {
            let sy = pic.h / wide.play_h;
            for kind in [Kind::Scroll, Kind::Top, Kind::Bottom] {
                let p = placed(1, 1000, kind, 6000);
                let box_w = p.width * sy;
                let box_h = p.fs * sy;
                for time in [1.0, 1.5, 4.0, 6.999, 7.0] {
                    let a = place(&p, &wide, pic, time, box_w, box_h);
                    let b = place(&p, &narrow, pic, time, box_w, box_h);
                    assert_eq!(a, b, "{kind:?} at {time}");
                }
                if kind == Kind::Scroll {
                    assert_eq!(place(&p, &narrow, pic, 1.0, box_w, box_h).0, pic.x + pic.w);
                    assert!(
                        (place(&p, &narrow, pic, 7.0, box_w, box_h).0 - (pic.x - box_w)).abs()
                            < 1e-9
                    );
                }
            }
        }
    }
    #[test]
    fn fixed_comments_center_and_anchor_y() {
        let cfg = LayoutConfig::default();
        let top = placed(1, 0, Kind::Top, 4000);
        let (x, y) = place(&top, &cfg, PIC, 1.0, 100.0, 24.0);
        assert!((x - (PIC.x + 480.0 - 50.0)).abs() < 1e-9);
        assert!((y - (PIC.y + 50.0)).abs() < 1e-9);
        let bottom = Placed {
            y: 1080.0,
            ..placed(2, 0, Kind::Bottom, 4000)
        };
        let (x, y) = place(&bottom, &cfg, PIC, 1.0, 100.0, 24.0);
        assert!((x - (PIC.x + 480.0 - 50.0)).abs() < 1e-9);
        assert!((y - (PIC.y + 540.0 - 24.0)).abs() < 1e-9);
    }

    #[test]
    fn snap_rounds_in_surface_device_space() {
        // Fractional scale 1.5, widget at surface x = 3 (not on the device grid
        // of the widget's own origin alone).
        assert_eq!(snap_device(0.0, 3.0, 1.5), 5.0); // 4.5 rounds to 5 (half away)
        assert_eq!(snap_device(1.0, 3.0, 1.5), 6.0);
        assert_eq!(snap_device(10.2, 0.0, 1.5), 15.0);
        assert_eq!(snap_device(10.4, 0.0, 1.5), 16.0);
        // Snapped logical coordinate maps back to an integral device pixel.
        let d = snap_device(7.3, 3.0, 1.5);
        let local = d / 1.5 - 3.0;
        assert!((((local + 3.0) * 1.5) - d).abs() < 1e-9);
    }

    fn at(times: &[(u32, u32)]) -> Vec<Placed> {
        times
            .iter()
            .enumerate()
            .map(|(i, &(t, d))| placed(i as u64, t, Kind::Scroll, d))
            .collect()
    }

    #[test]
    fn prefetch_picks_live_then_lookahead_in_start_order() {
        // ids: 0 ended, 1 live, 2 live, 3/4 within 1 s ahead, 5 beyond.
        let items = at(&[
            (0, 1000),
            (1500, 6000),
            (4000, 6000),
            (5200, 6000),
            (6000, 6000),
            (6500, 6000),
        ]);
        let t = 5000.0;
        let ids = |include_live, known: &dyn Fn(u64) -> bool, limit| -> Vec<u64> {
            prefetch_candidates(&items, t, 6000, LOOKAHEAD_MS, include_live, known, limit)
                .into_iter()
                .map(|i| items[i].id)
                .collect()
        };
        assert_eq!(ids(true, &|_| false, 10), [1, 2, 3, 4]);
        // Cached / in-flight ids are skipped; the limit bounds the batch.
        assert_eq!(ids(true, &|id| id == 1 || id == 3, 10), [2, 4]);
        assert_eq!(ids(true, &|_| false, 2), [1, 2]);
        assert!(ids(true, &|_| false, 0).is_empty());
        // Without live items only the lookahead window is scanned.
        assert_eq!(ids(false, &|_| false, 10), [3, 4]);
        // An item starting exactly at t is live, not upcoming.
        assert_eq!(
            prefetch_candidates(&items, 5200.0, 6000, LOOKAHEAD_MS, false, |_| false, 10)
                .into_iter()
                .map(|i| items[i].id)
                .collect::<Vec<_>>(),
            [4]
        );
    }

    #[test]
    fn drawable_pic_needs_a_positive_picture_and_play_area() {
        let pic = Pic {
            x: 0.0,
            y: 10.0,
            w: 640.0,
            h: 360.0,
        };
        assert_eq!(drawable_pic(Some(pic), 1920.0, 1080.0), Some(pic));
        assert_eq!(drawable_pic(None, 1920.0, 1080.0), None);
        assert_eq!(
            drawable_pic(Some(Pic { w: 0.0, ..pic }), 1920.0, 1080.0),
            None
        );
        assert_eq!(
            drawable_pic(Some(Pic { h: 0.0, ..pic }), 1920.0, 1080.0),
            None
        );
        assert_eq!(drawable_pic(Some(pic), 0.0, 1080.0), None);
        assert_eq!(drawable_pic(Some(pic), 1920.0, 0.0), None);
    }

    #[test]
    fn next_start_is_first_start_after_t() {
        let items = at(&[(1000, 6000), (5000, 6000), (5000, 4000), (9000, 6000)]);
        assert_eq!(next_start(&[], 0.0), None);
        assert_eq!(next_start(&items, 0.0), Some(1000));
        // A comment starting exactly at t is live, not next.
        assert_eq!(next_start(&items, 1000.0), Some(5000));
        assert_eq!(next_start(&items, 8999.9), Some(9000));
        assert_eq!(next_start(&items, 9000.0), None);
    }

    #[test]
    fn idle_step_sleeps_until_prefetch_then_wake_point() {
        const LEAD: f64 = 2.0 * 1e6 / 240.0;
        let speed = 1.0 + MAX_SLEW;
        let sleep = |items: &[Placed], t_ms: f64, rate: f64| -> Option<(u32, f64)> {
            match idle_step(items, 6000, t_ms, rate, LEAD) {
                IdleStep::Sleep { next_ms, delay_us } => Some((next_ms, delay_us as f64)),
                _ => None,
            }
        };
        // Empty list / past the last comment: stop until re-evaluated.
        assert_eq!(idle_step(&[], 6000, 0.0, 1.0, LEAD), IdleStep::Stop);
        let items = at(&[(1000, 6000), (20_000, 6000), (30_000, 4000)]);
        assert_eq!(idle_step(&items, 6000, 40_000.0, 1.0, LEAD), IdleStep::Stop);
        // A live comment keeps the tick, also at its very start.
        assert_eq!(idle_step(&items, 6000, 1000.0, 1.0, LEAD), IdleStep::Run);
        assert_eq!(idle_step(&items, 6000, 6999.0, 1.0, LEAD), IdleStep::Run);
        // Gap 7 s .. 20 s: first the prefetch point 500 ms before the start,
        // at the fastest clock speed (never late).
        let (next, d) = sleep(&items, 7000.0, 1.0).expect("sleep");
        assert_eq!(next, 20_000);
        assert!((d - (13_000.0 - IDLE_PREFETCH_MS) * 1000.0 / speed).abs() < 1.0);
        // Within the prefetch lead: the wake point, two refreshes early.
        let (_, d) = sleep(&items, 19_800.0, 1.0).expect("sleep");
        assert!((d - (200_000.0 / speed - LEAD)).abs() < 1.0);
        // Rate 2: video time passes twice as fast.
        let (_, d) = sleep(&items, 19_800.0, 2.0).expect("sleep");
        assert!((d - (200_000.0 / (2.0 + MAX_SLEW) - LEAD)).abs() < 1.0);
        let (_, d) = sleep(&items, 7000.0, 0.5).expect("sleep");
        assert!((d - 12_500_000.0 / (0.5 + MAX_SLEW)).abs() < 1.0);
        // Wake point already reached (or within the timer granularity): run.
        assert_eq!(idle_step(&items, 6000, 19_995.0, 1.0, LEAD), IdleStep::Run);
        assert_eq!(
            idle_step(&items, 6000, 20_000.0 - LEAD / 1000.0, 1.0, LEAD),
            IdleStep::Run
        );
        // Mixed kinds: a top comment in the gap is the next start.
        let mut mixed = items.clone();
        mixed.insert(1, placed(9, 12_000, Kind::Top, 4000));
        assert_eq!(sleep(&mixed, 7000.0, 1.0).map(|s| s.0), Some(12_000));
        assert_eq!(idle_step(&mixed, 6000, 15_000.0, 1.0, LEAD), IdleStep::Run);
        // No usable rate: keep ticking.
        assert_eq!(
            idle_step(&items, 6000, 7000.0, f64::NAN, LEAD),
            IdleStep::Run
        );
        const _: () = assert!(IDLE_PREFETCH_MS < LOOKAHEAD_MS);
    }

    #[test]
    fn eviction_keeps_prefetched_until_they_end() {
        // Prefetched, starts 1 s ahead: kept.
        assert!(keep_cached(6000, 6000, 5000.0, KEEP_AHEAD_MS));
        // Live: kept; ended: evicted (end is exclusive, like is_live).
        assert!(keep_cached(1000, 6000, 6999.0, KEEP_AHEAD_MS));
        assert!(!keep_cached(1000, 6000, 7000.0, KEEP_AHEAD_MS));
        // Backward seek: start now beyond the keep window -> evicted.
        assert!(!keep_cached(6000, 6000, 3000.0, KEEP_AHEAD_MS));
        assert!(keep_cached(6000, 6000, 4000.0, KEEP_AHEAD_MS));
        // Forward seek past the end: evicted.
        assert!(!keep_cached(6000, 6000, 60_000.0, KEEP_AHEAD_MS));
        // Everything the lookahead selects survives eviction.
        const _: () = assert!(KEEP_AHEAD_MS > LOOKAHEAD_MS);
    }

    #[test]
    fn in_flight_drops_stale_and_duplicate_results() {
        let mut f = InFlight::default();
        let g0 = f.generation();
        f.insert(1);
        f.insert(2);
        assert_eq!(f.len(), 2);
        assert!(f.complete(g0, 1));
        // Duplicate result, or one never requested: dropped.
        assert!(!f.complete(g0, 1));
        assert!(!f.complete(g0, 9));
        // Style change: pending ids forgotten, old results dropped even if
        // the same id was re-requested under the new generation.
        let g1 = f.bump();
        assert_ne!(g0, g1);
        assert_eq!(f.len(), 0);
        f.insert(2);
        assert!(!f.complete(g0, 2));
        assert!(f.contains(2));
        assert!(f.complete(g1, 2));
        assert!(!f.contains(2));
        f.insert(3);
        f.cancel([3]);
        assert_eq!(f.len(), 0);
    }

    /// Lookup as `(entry, factor)`; `None` when missing. Fresh is factor 1.
    fn look(b: &Bitmaps<&'static str>, id: u64) -> Option<(&'static str, f64)> {
        match b.get(id) {
            Lookup::Fresh(e) => Some((e, 1.0)),
            Lookup::Stale(e, f) => Some((e, f)),
            Lookup::Missing => None,
        }
    }

    /// Holding `a@k1` / `b@k1` (k 2 → 4) with fresh `a@k2` / `b@k2`;
    /// returns the settle time.
    fn held_with_fresh(b: &mut Bitmaps<&'static str>, dropped: &mut Vec<&'static str>) -> i64 {
        b.rekey(K1, 2.0, 0, |e| dropped.push(e));
        b.insert(1, "a@k1", |e| dropped.push(e));
        b.insert(2, "b@k1", |e| dropped.push(e));
        b.rekey(K2, 4.0, 0, |e| dropped.push(e));
        b.insert(1, "a@k2", |e| dropped.push(e));
        b.insert(2, "b@k2", |e| dropped.push(e));
        FREEZE_SETTLE_US as i64
    }

    #[test]
    fn release_swaps_at_once() {
        let mut dropped = Vec::new();
        let mut b = Bitmaps::default();
        let t1 = held_with_fresh(&mut b, &mut dropped);
        assert!(b.try_release(t1, [1, 2]));
        assert!(!b.holding());
        assert_eq!(look(&b, 1), Some(("a@k2", 1.0)));
        assert_eq!(look(&b, 2), Some(("b@k2", 1.0)));
        assert!(dropped.is_empty(), "the usual drop_stale frees them");
        b.drop_stale(|e| dropped.push(e));
        dropped.sort_unstable();
        assert_eq!(dropped, vec!["a@k1", "b@k1"]);
    }

    #[test]
    fn motion_counts_stuck_and_backward_comments_and_clock_stalls() {
        let mut m = Motion::new(true);
        m.begin(0, 1.0, 1.0, true);
        m.comment(7, 100.0, false);
        m.end(10);
        // Clock 4 ms later moved 4 ms: fine; comment moved left: fine.
        m.begin(4_000, 1.004, 1.0, true);
        m.comment(7, 98.5, false);
        m.end(20);
        // Clock stuck, comment did not move; then it went back.
        m.begin(8_000, 1.004, 1.0, true);
        m.comment(7, 98.5, false);
        m.end(30);
        m.begin(12_000, 1.002, 1.0, true);
        m.comment(7, 99.0, false);
        m.end(5);
        assert_eq!(m.clk_stuck, 2);
        assert!((m.clk_back_ms - 2.0).abs() < 1e-9);
        assert!((m.clk_err_ms - 6.0).abs() < 1e-9);
        assert_eq!(m.stuck, 2);
        assert_eq!(m.stuck_run, 2);
        assert_eq!(m.back, 1);
        assert!((m.back_max - 0.5).abs() < 1e-9);
        assert_eq!(m.cpu_max_us, 30);
        // Paused frames are not judged and break the chain.
        m.begin(16_000, 1.002, 1.0, false);
        m.comment(7, 99.0, false);
        m.end(1);
        m.begin(20_000, 1.006, 1.0, true);
        m.comment(7, 99.0, false);
        m.end(1);
        assert_eq!(m.stuck, 2);
        assert_eq!(m.clk_stuck, 2);
        // A switch between a stale and a fresh bitmap is a swap, not a
        // stall or a backward step, even if x jumps right.
        m.begin(24_000, 1.010, 1.0, true);
        m.comment(7, 101.0, true);
        m.end(1);
        assert_eq!((m.stuck, m.back, m.swap), (2, 1, 1));
        assert!((m.swap_max - 2.0).abs() < 1e-9);
    }

    const K1: (u64, u64) = (1, 1);
    const K2: (u64, u64) = (2, 1);
    const K3: (u64, u64) = (3, 1);

    #[test]
    fn key_change_keeps_bitmaps_drawable_stretched() {
        let mut dropped = Vec::new();
        let mut b = Bitmaps::default();
        // The first key is not a change: nothing to wait for.
        assert!(b.rekey(K1, 2.0, 0, |e| dropped.push(e)));
        assert!(b.settled(0, 1000.0));
        b.insert(1, "a@k1", |e| dropped.push(e));
        b.insert(2, "b@k1", |e| dropped.push(e));
        assert_eq!(look(&b, 1), Some(("a@k1", 1.0)));
        assert!(!b.rekey(K1, 2.0, 10, |e| dropped.push(e)), "same key");

        assert!(b.rekey(K2, 3.0, 100, |e| dropped.push(e)));
        assert!(dropped.is_empty(), "nothing dropped on a key change");
        assert_eq!(look(&b, 1), Some(("a@k1", 1.5)));
        assert!(!b.has_fresh(1));
        // Lookahead waits one interval after the change.
        assert!(!b.settled(100, 4000.0));
        assert!((b.settle_left_us(1100, 4000.0) - 3000.0).abs() < 1e-9);
        assert!(b.settled(4100, 4000.0));
    }

    #[test]
    fn new_bitmaps_replace_stale_ones_per_id_and_newest_wins() {
        let mut dropped = Vec::new();
        let mut b = Bitmaps::default();
        b.rekey(K1, 2.0, 0, |e| dropped.push(e));
        b.insert(1, "a@k1", |e| dropped.push(e));
        b.insert(2, "b@k1", |e| dropped.push(e));
        b.rekey(K2, 4.0, 10, |e| dropped.push(e));
        // Hold over (nothing on screen): comment 1 re-rasterized for k2
        // replaces its stale bitmap.
        assert!(b.try_release(10 + FREEZE_SETTLE_US as i64, []));
        b.insert(1, "a@k2", |e| dropped.push(e));
        assert_eq!(dropped, vec!["a@k1"]);
        assert_eq!(look(&b, 1), Some(("a@k2", 1.0)));
        assert_eq!(look(&b, 2), Some(("b@k1", 2.0)));
        // Still changing: each comment keeps its newest bitmap, stretched
        // from the scale it was drawn at.
        b.rekey(K3, 8.0, 20, |e| dropped.push(e));
        assert_eq!(dropped, vec!["a@k1"]);
        assert_eq!(look(&b, 1), Some(("a@k2", 2.0)));
        assert_eq!(look(&b, 2), Some(("b@k1", 4.0)));
        assert_eq!(look(&b, 3), None);
        // A k2 result for comment 1 would be fresh again only after a
        // rekey back to k2 ([`InFlight`] drops it meanwhile); once the
        // hold is over a fresh one for k3 replaces it.
        assert!(b.try_release(20 + FREEZE_SETTLE_US as i64, []));
        b.insert(1, "a@k3", |e| dropped.push(e));
        assert_eq!(dropped, vec!["a@k1", "a@k2"]);
        assert_eq!(look(&b, 1), Some(("a@k3", 1.0)));
    }

    #[test]
    fn stale_bitmaps_go_when_covered_or_expired_and_style_clears_all() {
        let mut dropped = Vec::new();
        let mut b = Bitmaps::default();
        b.rekey(K1, 2.0, 0, |e| dropped.push(e));
        b.insert(1, "a@k1", |e| dropped.push(e));
        b.insert(2, "b@k1", |e| dropped.push(e));
        b.insert(3, "c@k1", |e| dropped.push(e));
        b.rekey(K2, 3.0, 10, |e| dropped.push(e));
        assert!(b.try_release(10 + FREEZE_SETTLE_US as i64, []));
        b.insert(1, "a@k2", |e| dropped.push(e));
        dropped.clear();
        // Expiry applies to both generations.
        b.retain(|e| !e.starts_with('b'), |e| dropped.push(e));
        assert_eq!(dropped, vec!["b@k1"]);
        assert_eq!(look(&b, 2), None);
        // Every live comment drawn fresh: the rest of the old generation
        // (here a prefetched one) is dropped.
        dropped.clear();
        b.drop_stale(|e| dropped.push(e));
        assert_eq!(dropped, vec!["c@k1"]);
        assert_eq!(look(&b, 1), Some(("a@k2", 1.0)));
        assert_eq!(look(&b, 3), None);

        // A style change clears both generations at once; the key stays.
        b.rekey(K3, 6.0, 20, |e| dropped.push(e));
        b.insert(4, "d@k3", |e| dropped.push(e));
        dropped.clear();
        b.clear(|e| dropped.push(e));
        dropped.sort_unstable();
        assert_eq!(dropped, vec!["a@k2", "d@k3"]);
        assert!(b.is_empty());
        assert!(!b.rekey(K3, 6.0, 30, |e| dropped.push(e)));
    }

    #[test]
    fn freeze_holds_stale_until_settled_and_all_live_fresh() {
        let mut dropped = Vec::new();
        let mut b = Bitmaps::default();
        // The first key is not a change: no hold.
        b.rekey(K1, 2.0, 0, |e| dropped.push(e));
        assert!(!b.holding());
        b.insert(1, "a@k1", |e| dropped.push(e));
        b.insert(2, "b@k1", |e| dropped.push(e));
        assert_eq!(look(&b, 1), Some(("a@k1", 1.0)));

        // A key change holds.
        let t0 = 1_000;
        b.rekey(K2, 4.0, t0, |e| dropped.push(e));
        assert!(b.holding());
        assert!(!b.settled(t0 + 2000, FREEZE_SETTLE_US));
        // A fresh bitmap does not replace the stale one while holding.
        b.insert(1, "a@k2", |e| dropped.push(e));
        assert!(dropped.is_empty());
        assert!(b.has_fresh(1));
        assert_eq!(look(&b, 1), Some(("a@k1", 2.0)));
        // A comment with no bitmap at all (sync budget) shows fresh at once.
        b.insert(3, "c@k2", |e| dropped.push(e));
        assert_eq!(look(&b, 3), Some(("c@k2", 1.0)));

        // Not settled yet: no release even when every live one is fresh.
        b.insert(2, "b@k2", |e| dropped.push(e));
        assert!(!b.release_pending(t0 + 100_000));
        assert!(!b.try_release(t0 + 100_000, [1, 2, 3]));
        assert_eq!(look(&b, 2), Some(("b@k1", 2.0)));
        // Settled, but one live comment still lacks a fresh bitmap.
        let t1 = t0 + FREEZE_SETTLE_US as i64;
        assert!(b.release_pending(t1));
        assert!(!b.try_release(t1, [1, 2, 3, 4]));
        assert!(b.holding());
        // All live fresh: the whole set swaps together.
        assert!(b.try_release(t1, [1, 2, 3]));
        assert!(!b.holding());
        assert_eq!(look(&b, 1), Some(("a@k2", 1.0)));
        assert_eq!(look(&b, 2), Some(("b@k2", 1.0)));
        // The shadowed stale ones go with the usual drop.
        b.drop_stale(|e| dropped.push(e));
        dropped.sort_unstable();
        assert_eq!(dropped, vec!["a@k1", "b@k1"]);
        assert!(!b.try_release(t1, [1]), "not holding");
    }

    #[test]
    fn freeze_hold_ends_after_the_bound_without_fresh_bitmaps() {
        let mut dropped = Vec::new();
        let mut b = Bitmaps::default();
        b.rekey(K1, 2.0, 0, |e| dropped.push(e));
        b.insert(1, "a@k1", |e| dropped.push(e));
        b.rekey(K2, 4.0, 0, |e| dropped.push(e));
        // Comment 1 never gets a fresh bitmap (raster thread gone).
        let settled = FREEZE_SETTLE_US as i64;
        assert!(!b.try_release(settled, [1]));
        assert!(!b.try_release(settled + FREEZE_HOLD_MAX_US as i64 - 1, [1]));
        assert!(b.try_release(settled + FREEZE_HOLD_MAX_US as i64, [1]));
        assert!(!b.holding());
        // Without a fresh one it keeps showing stretched until rasterized.
        assert_eq!(look(&b, 1), Some(("a@k1", 2.0)));
    }

    #[test]
    fn freeze_keeps_newest_across_changes_and_clear_ends_hold() {
        let mut dropped = Vec::new();
        let mut b = Bitmaps::default();
        b.rekey(K1, 2.0, 0, |e| dropped.push(e));
        b.insert(1, "a@k1", |e| dropped.push(e));
        b.rekey(K2, 4.0, 10, |e| dropped.push(e));
        b.insert(1, "a@k2", |e| dropped.push(e));
        // Still holding: k1 shows. Another change makes the k2 bitmap the
        // stale one (newest wins) and restarts the settle window.
        b.rekey(K3, 8.0, 20, |e| dropped.push(e));
        assert_eq!(dropped, vec!["a@k1"]);
        assert_eq!(look(&b, 1), Some(("a@k2", 2.0)));
        assert!(!b.release_pending(10 + FREEZE_SETTLE_US as i64));
        assert!(b.release_pending(20 + FREEZE_SETTLE_US as i64));
        // A style clear drops everything and ends the hold.
        b.clear(|e| dropped.push(e));
        assert!(!b.holding());
        assert!(b.is_empty());
    }

    #[test]
    fn frame_gaps_ignore_idle_stretches() {
        assert!(!is_frame_gap(4_167));
        assert!(!is_frame_gap(6_000));
        assert!(is_frame_gap(8_333));
        assert!(is_frame_gap(100_000));
        assert!(!is_frame_gap(500_000));
    }

    #[test]
    fn stretched_box_scales_the_text_box_around_place() {
        let cfg = LayoutConfig::default();
        let top = placed(1, 0, Kind::Top, 4000);
        let scale = 1.5;
        // Bitmap 120×40 device px with the text box at (6, 4) 108×30.
        let (size, text_box) = ((120, 40), (6, 4, 108, 30));
        let fresh = stretched_box(&top, &cfg, PIC, 1.0, size, text_box, 1.0, scale);
        let (bx, by) = place(&top, &cfg, PIC, 1.0, 108.0 / scale, 30.0 / scale);
        assert!((fresh.0 - (bx - 6.0 / scale)).abs() < 1e-9);
        assert!((fresh.1 - (by - 4.0 / scale)).abs() < 1e-9);
        assert!((fresh.2 - 120.0 / scale).abs() < 1e-9);
        // Twice the size, still centred on the same point, same top.
        let big = stretched_box(&top, &cfg, PIC, 1.0, size, text_box, 2.0, scale);
        assert!((big.2 - 2.0 * fresh.2).abs() < 1e-9);
        assert!((big.3 - 2.0 * fresh.3).abs() < 1e-9);
        let centre = |r: (f64, f64, f64, f64)| r.0 + (6.0 + 54.0) / 120.0 * r.2;
        assert!((centre(big) - centre(fresh)).abs() < 1e-9);
        assert!((big.1 + 2.0 * 4.0 / scale - by).abs() < 1e-9);
        assert!(overlaps_pic(big, PIC));
        assert!(!overlaps_pic((PIC.x + PIC.w, 0.0, 10.0, 10.0), PIC));
    }

    /// Own comments get a one pixel ring just outside the text box in every
    /// phase; everything else is the plain comment's bitmap, unchanged.
    #[test]
    fn own_comment_bitmap_has_a_frame_and_nothing_else_changes() {
        let font_map = pangocairo::FontMap::new();
        let layout = pango::Layout::new(&font_map.create_context());
        let cfg = LayoutConfig {
            opacity: 1.0,
            ..LayoutConfig::default()
        };
        let c = |shift: u32| ((danmaku::OWN_BORDER_RGB >> shift) & 0xff) as u8;
        let ring_bgra = [c(0), c(8), c(16), 0xff];
        for kind in [Kind::Scroll, Kind::Top] {
            let plain = Placed {
                text: "弹幕 x".into(),
                ..placed(1, 0, kind, 4000)
            };
            let mine = Placed {
                own: true,
                ..plain.clone()
            };
            let mut st = RasterStages::default();
            let a = rasterize(&layout, &plain, &cfg, 1.5, &mut st).expect("plain");
            let b = rasterize(&layout, &mine, &cfg, 1.5, &mut st).expect("own");
            assert_eq!(
                (a.w, a.h, a.box_x, a.box_y, a.box_w, a.box_h, a.phases.len()),
                (b.w, b.h, b.box_x, b.box_y, b.box_w, b.box_h, b.phases.len())
            );
            let (x0, y0) = (b.box_x - 1, b.box_y - 1);
            let (x1, y1) = (b.box_x + b.box_w, b.box_y + b.box_h);
            assert!(
                x0 >= 0 && y0 >= 0 && x1 < b.w && y1 < b.h,
                "ring inside the bitmap"
            );
            let on_ring = |x: i32, y: i32| {
                (x0..=x1).contains(&x)
                    && (y0..=y1).contains(&y)
                    && (x == x0 || x == x1 || y == y0 || y == y1)
            };
            let px = |r: &Raster, i: usize, x: i32, y: i32| {
                let o = y as usize * r.stride + 4 * x as usize;
                [
                    r.phases[i][o],
                    r.phases[i][o + 1],
                    r.phases[i][o + 2],
                    r.phases[i][o + 3],
                ]
            };
            for i in 0..b.phases.len() {
                for y in 0..b.h {
                    for x in 0..b.w {
                        // Phase i shifts right by i / n px: the ring touches
                        // the column to its right.
                        let near = on_ring(x, y) || (i > 0 && on_ring(x - 1, y));
                        if i == 0 && on_ring(x, y) {
                            assert_eq!(px(&b, 0, x, y), ring_bgra, "{kind:?} ring {x},{y}");
                        } else if !near {
                            assert_eq!(px(&a, i, x, y), px(&b, i, x, y), "{kind:?} {i} {x},{y}");
                        }
                    }
                }
                if i > 0 {
                    // The left side of the ring is split over two columns.
                    let mid = b.box_y + b.box_h / 2;
                    assert!(px(&b, i, x0, mid)[3] > 0 && px(&b, i, x0 + 1, mid)[3] > 0);
                }
            }
        }
    }

    #[test]
    fn rasterizes_off_the_main_thread_with_own_font_map() {
        let handle = std::thread::spawn(|| {
            let font_map = pangocairo::FontMap::new();
            let layout = pango::Layout::new(&font_map.create_context());
            let cfg = LayoutConfig::default();
            let mut scroll_stages = RasterStages::default();
            let mut top_stages = RasterStages::default();
            let scroll = rasterize(
                &layout,
                &placed(1, 0, Kind::Scroll, 6000),
                &cfg,
                1.5,
                &mut scroll_stages,
            )
            .expect("scroll raster");
            let top = rasterize(
                &layout,
                &placed(2, 0, Kind::Top, 4000),
                &cfg,
                1.5,
                &mut top_stages,
            )
            .expect("top raster");
            (scroll, top, scroll_stages, top_stages)
        });
        let (scroll, top, scroll_stages, top_stages) = handle.join().expect("thread");
        // Trace stage record describes the returned bitmaps.
        for (r, st) in [(&scroll, &scroll_stages), (&top, &top_stages)] {
            assert_eq!(st.n as usize, r.phases.len());
            assert_eq!((st.w, st.h), (r.w, r.h));
        }
        for r in [&scroll, &top] {
            assert!(r.w > 0 && r.h > 0 && r.box_w > 0 && r.box_h > 0);
            assert!(r.box_w <= r.w && r.box_h <= r.h);
            assert!(r.stride >= 4 * r.w as usize);
            for bytes in &r.phases {
                assert_eq!(bytes.len(), r.stride * r.h as usize);
            }
        }
        // Scroll: N_PHASES equal-size bitmaps, one pixel wider than the
        // fixed comment's single bitmap of the same text.
        assert_eq!(scroll.phases.len(), N_PHASES);
        assert_eq!(top.phases.len(), 1);
        assert_eq!(scroll.w, top.w + 1);
        assert_eq!(scroll.h, top.h);
        // The phases really are shifted copies.
        assert_ne!(&scroll.phases[0][..], &scroll.phases[2][..]);
        // Shifting by a quarter pixel moves ink rightwards: the alpha-weighted
        // column centroid grows with the phase.
        let centroid = |bytes: &[u8]| {
            let (mut sum, mut wsum) = (0.0, 0.0);
            for y in 0..scroll.h as usize {
                for x in 0..scroll.w as usize {
                    let a = f64::from(bytes[y * scroll.stride + 4 * x + 3]);
                    sum += a * x as f64;
                    wsum += a;
                }
            }
            sum / wsum
        };
        let c: Vec<f64> = scroll.phases.iter().map(|b| centroid(b)).collect();
        for (i, pair) in c.windows(2).enumerate() {
            let step = pair[1] - pair[0];
            assert!((step - 0.25).abs() < 0.05, "phase {i} -> {}: {step}", i + 1);
        }
    }

    #[test]
    fn supersampled_phase_zero_matches_single_raster() {
        let font_map = pangocairo::FontMap::new();
        let layout = pango::Layout::new(&font_map.create_context());
        for (text, border) in [
            (
                "这是一条比较长的测试弹幕 233333 hhhh",
                danmaku::BorderStyle::Outline,
            ),
            ("wwwiii ||| 測試", danmaku::BorderStyle::Heavy),
            ("Shadow 影子", danmaku::BorderStyle::Shadow),
        ] {
            let cfg = LayoutConfig {
                border,
                ..LayoutConfig::default()
            };
            let mut scroll = placed(1, 0, Kind::Scroll, 6000);
            scroll.text = text.into();
            scroll.fs = 25.0;
            let fixed = Placed {
                kind: Kind::Top,
                ..scroll.clone()
            };
            let mut st = RasterStages::default();
            let a = rasterize(&layout, &scroll, &cfg, 1.125, &mut st).expect("scroll");
            let b = rasterize(&layout, &fixed, &cfg, 1.125, &mut st).expect("fixed");
            assert_eq!((a.w, a.h), (b.w + 1, b.h));
            assert_eq!((a.box_x, a.box_y), (b.box_x, b.box_y));
            let alpha = |r: &Raster, x: i32, y: i32| -> f64 {
                if x >= r.w {
                    return 0.0;
                }
                f64::from(r.phases[0][y as usize * r.stride + 4 * x as usize + 3])
            };
            let (mut sum_a, mut sum_b, mut diff) = (0.0, 0.0, 0.0);
            let mut ink_a = (i32::MAX, i32::MIN, i32::MAX, i32::MIN);
            let mut ink_b = ink_a;
            let grow = |ink: &mut (i32, i32, i32, i32), x: i32, y: i32| {
                *ink = (ink.0.min(x), ink.1.max(x), ink.2.min(y), ink.3.max(y));
            };
            for y in 0..a.h {
                for x in 0..a.w {
                    let (va, vb) = (alpha(&a, x, y), alpha(&b, x, y));
                    sum_a += va;
                    sum_b += vb;
                    diff += (va - vb).abs();
                    if va > 8.0 {
                        grow(&mut ink_a, x, y);
                    }
                    if vb > 8.0 {
                        grow(&mut ink_b, x, y);
                    }
                }
            }
            let cov = (sum_a - sum_b).abs() / sum_b;
            let l1 = diff / sum_b;
            assert!(cov < 0.02, "{text}: coverage differs by {cov}");
            assert!(l1 < 0.05, "{text}: per-pixel alpha L1 {l1}");
            for (ea, eb) in [
                (ink_a.0, ink_b.0),
                (ink_a.1, ink_b.1),
                (ink_a.2, ink_b.2),
                (ink_a.3, ink_b.3),
            ] {
                assert!((ea - eb).abs() <= 1, "{text}: ink {ink_a:?} vs {ink_b:?}");
            }
        }
    }

    /// Reference (pre-optimisation) [`rasterize`], kept verbatim for the
    /// pixel-diff test and the offline benchmark.
    fn rasterize_reference(
        layout: &pango::Layout,
        p: &Placed,
        cfg: &LayoutConfig,
        k: f64,
        stages: &mut RasterStages,
    ) -> Option<Raster> {
        let mut mark = Instant::now();
        let (outline, shadow) = danmaku::ass::border_values(cfg);
        let outline = outline * k;
        let shadow = shadow * k;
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
        let (ink, logical) = layout.pixel_extents();
        let min_x = ink.x().min(logical.x());
        let min_y = ink.y().min(logical.y());
        let max_x = (ink.x() + ink.width()).max(logical.x() + logical.width());
        let max_y = (ink.y() + ink.height()).max(logical.y() + logical.height());
        stages.layout_us = lap(&mut mark);
        let n = phase_count(p.kind);
        let pad = (outline.ceil() + shadow.ceil()) as i32 + 1;
        let w = max_x - min_x + 2 * pad + i32::from(n > 1);
        let h = max_y - min_y + 2 * pad;
        let nx = i32::try_from(n).ok()?;
        if w <= 0 || h <= 0 || w > 16384 / nx || h > 16384 {
            return None;
        }
        let ox = f64::from(pad - min_x);
        let oy = f64::from(pad - min_y);
        let path = {
            let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).ok()?;
            let cr = cairo::Context::new(&surface).ok()?;
            pangocairo::functions::update_layout(&cr, layout);
            cr.move_to(ox, oy);
            pangocairo::functions::layout_path(&cr, layout);
            cr.copy_path().ok()?
        };
        stages.path_us = lap(&mut mark);
        let c = |shift: u32| f64::from((p.color >> shift) & 0xff) / 255.0;
        let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w * nx, h).ok()?;
        {
            let cr = cairo::Context::new(&surface).ok()?;
            cr.scale(n as f64, 1.0);
            cr.push_group();
            stages.surface_us = lap(&mut mark);
            if shadow > 0.0 {
                cr.save().ok()?;
                cr.translate(shadow, shadow);
                cr.append_path(&path);
                cr.set_source_rgb(0.0, 0.0, 0.0);
                cr.fill().ok()?;
                cr.restore().ok()?;
            }
            stages.shadow_us = lap(&mut mark);
            if outline > 0.0 {
                cr.append_path(&path);
                cr.set_source_rgb(0.0, 0.0, 0.0);
                cr.set_line_width(2.0 * outline);
                cr.set_line_join(cairo::LineJoin::Round);
                cr.stroke().ok()?;
            }
            stages.outline_us = lap(&mut mark);
            cr.append_path(&path);
            cr.set_source_rgb(c(16), c(8), c(0));
            cr.fill().ok()?;
            stages.fill_us = lap(&mut mark);
            cr.pop_group_to_source().ok()?;
            cr.paint_with_alpha(cfg.opacity.clamp(0.0, 1.0)).ok()?;
        }
        surface.flush();
        stages.composite_us = lap(&mut mark);
        let src_stride = usize::try_from(surface.stride()).ok()?;
        let (wu, hu) = (usize::try_from(w).ok()?, usize::try_from(h).ok()?);
        let phases = if n == 1 {
            let data = surface.take_data().ok()?;
            vec![glib::Bytes::from(&data[..])]
        } else {
            let data = surface.data().ok()?;
            (0..n)
                .map(|i| {
                    glib::Bytes::from_owned(downsample_phase_ref(&data, src_stride, wu, hu, n, i))
                })
                .collect()
        };
        let stride = if n == 1 { src_stride } else { 4 * wu };
        stages.downsample_us = lap(&mut mark);
        stages.n = u32::try_from(n).unwrap_or(u32::MAX);
        stages.w = w;
        stages.h = h;
        Some(Raster {
            phases,
            stride,
            w,
            h,
            box_x: pad - min_x + logical.x(),
            box_y: pad - min_y + logical.y(),
            box_w: logical.width(),
            box_h: logical.height(),
        })
    }

    #[test]
    fn downsample_phases_match_reference() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut byte = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 24) as u8
        };
        for n in 1..=4usize {
            for w in [1usize, 2, 3, 7, 33] {
                for h in [1usize, 3] {
                    let stride = 4 * w * n + 4 * (w % 3) + 12;
                    let src: Vec<u8> = (0..stride * h).map(|_| byte()).collect();
                    let got = downsample_phases(&src, stride, w, h, n);
                    assert_eq!(got.len(), n);
                    for (i, plane) in got.iter().enumerate() {
                        let want = downsample_phase_ref(&src, stride, w, h, n, i);
                        assert_eq!(plane, &want, "n {n} w {w} h {h} phase {i}");
                    }
                }
            }
        }
    }

    /// Representative comments: CJK + latin, two sizes, scroll and fixed.
    fn sample_comments() -> Vec<Placed> {
        let base_fs = LayoutConfig::default().base_fs;
        let mut out = Vec::new();
        for (i, text) in [
            "这是一条比较长的测试弹幕 233333 hhhh",
            "awsl 前排",
            "高能预警!!",
            "wwwiii ||| 測試 Ag",
        ]
        .iter()
        .enumerate()
        {
            for size in [25.0, 36.0] {
                for kind in [Kind::Scroll, Kind::Top] {
                    let mut p = placed(i as u64, 0, kind, 6000);
                    p.text = (*text).into();
                    p.fs = size / 25.0 * base_fs;
                    p.color = [0xffffff, 0xff6699, 0x66ccff, 0xffe14d][i];
                    out.push(p);
                }
            }
        }
        out
    }

    /// Largest per-channel difference between two rasterizations, which
    /// must have identical geometry.
    fn max_channel_diff(a: &Raster, b: &Raster) -> u8 {
        assert_eq!(
            (a.w, a.h, a.stride, a.phases.len()),
            (b.w, b.h, b.stride, b.phases.len())
        );
        assert_eq!(
            (a.box_x, a.box_y, a.box_w, a.box_h),
            (b.box_x, b.box_y, b.box_w, b.box_h)
        );
        let row = 4 * a.w as usize;
        let mut max = 0;
        for (pa, pb) in a.phases.iter().zip(&b.phases) {
            for y in 0..a.h as usize {
                let ra = &pa[y * a.stride..][..row];
                let rb = &pb[y * b.stride..][..row];
                for (u, v) in ra.iter().zip(rb) {
                    max = max.max(u.abs_diff(*v));
                }
            }
        }
        max
    }

    #[test]
    fn rasterize_matches_reference_within_one() {
        let font_map = pangocairo::FontMap::new();
        let layout = pango::Layout::new(&font_map.create_context());
        for bold in [false, true] {
            for border in [
                danmaku::BorderStyle::Outline,
                danmaku::BorderStyle::Heavy,
                danmaku::BorderStyle::Shadow,
            ] {
                for opacity in [0.75, 0.3, 1.0] {
                    let cfg = LayoutConfig {
                        bold,
                        border,
                        opacity,
                        ..LayoutConfig::default()
                    };
                    for k in [1.0, 1.5, 2.0] {
                        for p in sample_comments() {
                            let mut st = RasterStages::default();
                            let got = rasterize(&layout, &p, &cfg, k, &mut st).expect("raster");
                            let want = rasterize_reference(&layout, &p, &cfg, k, &mut st)
                                .expect("reference");
                            let d = max_channel_diff(&got, &want);
                            assert!(
                                d <= 1,
                                "{:?} {} k {k} bold {bold} {border:?} a {opacity}: {d}",
                                p.kind,
                                p.text
                            );
                        }
                    }
                }
            }
        }
    }

    /// Fixture-like comments (`scripts/measure/dm_fixture.py` mix: ~90 %
    /// scroll, 70 % of them at size 25).
    pub(crate) fn bench_comments(count: usize) -> Vec<Placed> {
        const PHRASES: [&str; 15] = [
            "弹幕测试",
            "哈哈哈哈",
            "前排",
            "awsl",
            "这个好",
            "补标",
            "来了来了",
            "高能预警",
            "课代表",
            "三连了",
            "hello",
            "2333",
            "草",
            "好活",
            "已阅",
        ];
        const COLORS: [u32; 7] = [
            0xffffff, 0xffffff, 0xffffff, 0xff6699, 0x66ccff, 0xffe14d, 0x9bff9b,
        ];
        let base_fs = LayoutConfig::default().base_fs;
        let mut seed = 20_261_022u64;
        let mut next = move || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (seed >> 33) as usize
        };
        (0..count)
            .map(|i| {
                let kind = match next() % 100 {
                    0..6 => Kind::Top,
                    6..10 => Kind::Bottom,
                    _ => Kind::Scroll,
                };
                let phrase = PHRASES[next() % PHRASES.len()];
                let (size, text) = if kind == Kind::Scroll {
                    let size = if next() % 10 < 7 { 25.0 } else { 36.0 };
                    (size, format!("{phrase}{}", i % 10))
                } else {
                    (36.0, phrase.to_string())
                };
                let mut p = placed(i as u64, 0, kind, 6000);
                p.text = text;
                p.fs = size / 25.0 * base_fs;
                p.color = COLORS[next() % COLORS.len()];
                p
            })
            .collect()
    }

    type RasterFn<'a> = &'a dyn Fn(
        &pango::Layout,
        &Placed,
        &LayoutConfig,
        f64,
        &mut RasterStages,
    ) -> Option<Raster>;

    /// Prints p50 of the total and of each stage over `rounds` passes, for
    /// scroll and fixed comments separately.
    fn bench_run(
        label: &str,
        layout: &pango::Layout,
        items: &[Placed],
        cfg: &LayoutConfig,
        k: f64,
        rounds: usize,
        f: RasterFn,
    ) {
        let mut groups: [Vec<[u32; 9]>; 2] = [Vec::new(), Vec::new()];
        for _ in 0..rounds {
            for p in items {
                let mut st = RasterStages::default();
                let t = Instant::now();
                let r = f(layout, p, cfg, k, &mut st);
                // Total in 0.1 µs.
                let total = u32::try_from(t.elapsed().as_nanos() / 100).unwrap_or(u32::MAX);
                std::hint::black_box(&r);
                groups[usize::from(p.kind != Kind::Scroll)].push([
                    total,
                    st.layout_us,
                    st.path_us,
                    st.surface_us,
                    st.shadow_us,
                    st.outline_us,
                    st.fill_us,
                    st.composite_us,
                    st.downsample_us,
                ]);
            }
        }
        for (g, name) in groups.iter().zip(["scroll", "fixed"]) {
            if g.is_empty() {
                continue;
            }
            let p50 = |c: usize| {
                let mut v: Vec<u32> = g.iter().map(|r| r[c]).collect();
                v.sort_unstable();
                v[v.len() / 2]
            };
            println!(
                "{label:<10} {name:<6} n={:<5} total {:>6.1} | layout {:>4} path {:>4} \
                 surface {:>4} shadow {:>3} outline {:>4} fill {:>4} composite {:>4} \
                 downsample {:>4}",
                g.len(),
                f64::from(p50(0)) / 10.0,
                p50(1),
                p50(2),
                p50(3),
                p50(4),
                p50(5),
                p50(6),
                p50(7),
                p50(8),
            );
        }
    }

    /// Offline before/after of the raster stages (step 8). Run with
    /// `cargo test --release -p bilinux raster_bench -- --ignored --nocapture`
    /// (`BENCH_K` overrides the scale, default 2).
    #[test]
    #[ignore = "benchmark"]
    fn raster_bench() {
        let font_map = pangocairo::FontMap::new();
        let layout = pango::Layout::new(&font_map.create_context());
        let items = bench_comments(200);
        let cfg = LayoutConfig::default();
        let k = std::env::var("BENCH_K")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2.0);
        println!(
            "k = {k}, {} comments x 5 rounds; total p50 in µs, stage p50 in whole µs",
            items.len()
        );
        // Font loading and allocator warm-up.
        bench_run("warmup", &layout, &items, &cfg, k, 1, &rasterize_reference);
        for _ in 0..2 {
            bench_run(
                "reference",
                &layout,
                &items,
                &cfg,
                k,
                5,
                &rasterize_reference,
            );
            bench_run("optimised", &layout, &items, &cfg, k, 5, &rasterize);
        }
    }

    #[test]
    fn downsample_phase_shifts_right_by_quarters() {
        // One opaque source column at 1× x = 2, sub-column 0 (src column 8),
        // w = 4, one row, n = 4; stride with padding.
        let (w, n, stride) = (4usize, 4usize, 4 * 16 + 8);
        let mut src = vec![0u8; stride];
        src[4 * 8..4 * 8 + 4].copy_from_slice(&[40, 80, 120, 200]);
        let alpha = |i| -> Vec<u8> {
            downsample_phases(&src, stride, w, 1, n)
                .swap_remove(i)
                .chunks(4)
                .map(|px| px[3])
                .collect()
        };
        // Column 8 is the left quarter of pixel 2; shifting right by up to
        // 3/4 px keeps it inside pixel 2.
        for i in 0..n {
            assert_eq!(alpha(i), [0, 0, 50, 0], "phase {i}");
        }
        // Column 11 (right quarter of pixel 2) moves into pixel 3 from
        // phase 1 on: output pixel x reads columns 4x - i .. 4x - i + 4.
        let mut src2 = vec![0u8; stride];
        src2[4 * 11..4 * 11 + 4].copy_from_slice(&[0, 0, 0, 200]);
        let a2 = |i| -> Vec<u8> {
            downsample_phases(&src2, stride, w, 1, n)
                .swap_remove(i)
                .chunks(4)
                .map(|px| px[3])
                .collect()
        };
        assert_eq!(a2(0), [0, 0, 50, 0]);
        assert_eq!(a2(1), [0, 0, 0, 50]);
        assert_eq!(a2(3), [0, 0, 0, 50]);
        // Premultiplied colour channels average the same way.
        let px = downsample_phases(&src, stride, w, 1, n).swap_remove(0);
        assert_eq!(&px[8..12], &[10, 20, 30, 50]);
        // Left edge: phase 3 reads columns -3..1 as transparent + 0..1.
        let mut src3 = vec![0u8; stride];
        src3[0..4].copy_from_slice(&[0, 0, 0, 200]);
        let d = downsample_phases(&src3, stride, w, 1, n).swap_remove(3);
        assert_eq!(d[3], 50);
        assert_eq!(d[7], 0);
    }

    #[test]
    fn subpixel_split_picks_nearest_quarter() {
        let cases: &[(f64, f64, usize)] = &[
            (0.0, 0.0, 0),
            (2.1, 2.0, 0),
            (2.2, 2.0, 1),
            (2.5, 2.0, 2),
            (2.7, 2.0, 3),
            // Carry: nearest quarter is the next whole pixel.
            (2.9, 3.0, 0),
            (2.874, 2.0, 3),
            // Negative coordinates (comment leaving on the left).
            (-0.3, -1.0, 3),
            (-0.5, -1.0, 2),
            (-0.9, -1.0, 0),
            (-1.0, -1.0, 0),
            (-0.1, 0.0, 0),
            (-7.6, -8.0, 2),
        ];
        for &(x, base, phase) in cases {
            let got = subpixel_split(x, N_PHASES);
            assert_eq!(got, (base, phase), "x = {x}");
            assert!((got.0 + got.1 as f64 / 4.0 - x).abs() <= 0.125 + 1e-12);
        }
        // One phase: plain rounding, same as snap_device.
        assert_eq!(subpixel_split(2.5, 1), (3.0, 0));
        assert_eq!(subpixel_split(-2.4, 1), (-2.0, 0));
        assert_eq!(subpixel_split(4.49, 1), (4.0, 0));
    }

    #[test]
    fn quarter_phases_smooth_slow_scroll() {
        // 1.8 device px per frame leftwards (the measured slow comment at
        // 240 Hz, scale 1.5), many start offsets, crossing x = 0.
        let v = -1.8;
        for k in 0..64 {
            let x0 = 40.0 + f64::from(k) * 0.0371;
            let mut prev: Option<(f64, f64)> = None;
            for n in 0..60 {
                let xf = x0 + v * f64::from(n);
                let (base, phase) = subpixel_split(xf, N_PHASES);
                let xe = base + phase as f64 / N_PHASES as f64;
                assert!((xe - xf).abs() <= 0.125 + 1e-9, "residual at {xf}");
                if let Some((pe, _)) = prev {
                    let step = xe - pe;
                    // Only the two quarter steps around v: 1.75 or 2.0.
                    assert!(
                        (step + 1.75).abs() < 1e-9 || (step + 2.0).abs() < 1e-9,
                        "step {step}"
                    );
                    // |err| <= one quarter minus |v| mod 0.25 = 0.2, versus
                    // up to 0.8 with whole pixels (steps of 1 and 2).
                    assert!((step - v).abs() <= 0.2 + 1e-9);
                }
                prev = Some((xe, xf));
            }
        }
    }

    #[test]
    fn rasterize_with_emotes_handles_hit_and_miss() {
        use danmaku::{DanmakuEmote, DanmakuRich, DanmakuSegment};

        let layout = measure_layout().expect("pango layout");
        let bank = DmEmoteBank::new();
        let url = "https://i0.hdslb.com/bfs/live/ovl_big.png";
        let cfg = LayoutConfig::default();
        let p_big = Placed {
            width: 64.8,
            rich: Some(Arc::new(DanmakuRich::Big {
                emote: DanmakuEmote {
                    url: url.into(),
                    width: Some(162),
                    height: Some(162),
                },
                fallback: "[ovl]".into(),
            })),
            ..placed(1, 0, Kind::Top, 4000)
        };
        let (_, miss) = rasterize_with_emotes(
            &layout,
            &p_big,
            &cfg,
            1.0,
            Some(&bank),
            &mut RasterStages::default(),
        )
        .expect("fallback");
        assert!(miss);

        bank.insert_for_test(
            url,
            crate::gif_decode::DmEmoteImage {
                bgra: Arc::from([0, 0, 255, 255].repeat(8 * 8)),
                width: 8,
                height: 8,
            },
        );
        let (r, miss) = rasterize_with_emotes(
            &layout,
            &p_big,
            &cfg,
            1.0,
            Some(&bank),
            &mut RasterStages::default(),
        )
        .expect("big raster");
        assert!(!miss);
        assert!(r.w > 60 && r.h > 60);

        let url_in = "https://i0.hdslb.com/bfs/emote/ovl_in.png";
        bank.insert_for_test(
            url_in,
            crate::gif_decode::DmEmoteImage {
                bgra: Arc::from([0, 255, 0, 255].repeat(8 * 8)),
                width: 8,
                height: 8,
            },
        );
        let p_inline = Placed {
            rich: Some(Arc::new(DanmakuRich::Inline(vec![
                DanmakuSegment::Text("a".into()),
                DanmakuSegment::Emote {
                    text: "[e]".into(),
                    emote: DanmakuEmote {
                        url: url_in.into(),
                        width: Some(40),
                        height: Some(40),
                    },
                },
            ]))),
            ..placed(2, 0, Kind::Scroll, 6000)
        };
        let (ri, miss) = rasterize_with_emotes(
            &layout,
            &p_inline,
            &cfg,
            1.0,
            Some(&bank),
            &mut RasterStages::default(),
        )
        .expect("inline raster");
        assert!(!miss);
        assert_eq!(ri.phases.len(), N_PHASES);
    }
}
