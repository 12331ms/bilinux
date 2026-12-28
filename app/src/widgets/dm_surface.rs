//! The danmaku layer as a self-managed, desync `wl_subsurface` of GTK's
//! toplevel, drawn by a `dm-compose` thread (default `--video-path
//! surface`) in both presentations. GTK's main surface is not redrawn per
//! danmaku frame.
//!
//! ```text
//! own presentation:                 GTK presentation:
//!   danmaku subsurface                GTK main surface (OSD, toasts; a
//!   video subsurface (own)              transparent hole over the video)
//!   GTK main surface                  danmaku subsurface
//!                                     GTK's offloaded video subsurface ▽
//! ```
//!
//! The danmaku subsurface is AB24 premultiplied, viewport = picture rect, no
//! input. Its stacking ([`DmPlace`]) is parent state: `place_above(own video
//! surface)` in own presentation, `place_below(toplevel)` in GTK's; either
//! takes effect with GTK's next commit of the toplevel.
//!
//! Main thread ([`DmSurface`], owned by `DanmakuOverlay`): creates the
//! surface on its own event queue, positions and stacks the subsurface (the
//! overlay then queues one GTK draw so the toplevel commits) and forwards
//! state over a channel ([`Msg`]): a [`DmClock`] clone on every clock change,
//! items / config, picture geometry, run / stop (the overlay's gating
//! decision), show / hide (danmaku on / off) and the stacking (diagnostics).
//! The thread reports back through [`Event`]: an empty frame while running
//! (the overlay then decides about a gap stop as its snapshot does) and its
//! exit on an error (the page falls back to GTK presentation for good).
//!
//! `dm-compose` thread: owns the `wl_surface`, a [`DmCompositor`] (own EGL
//! context, same device as the video render thread) with [`SLOTS`] AB24
//! dmabuf targets, one fixed `wl_buffer` per target, and the distance-field
//! cache (atlas rectangles, [`crate::widgets::dm_sdf`]). While running, the
//! surface's own `wl_surface.frame` callbacks pace it: on each `done` it
//! places comments for
//! `now + refresh interval` with [`DmClock::pos_at`] (the callback only
//! decides *when*; frame-pacing hard rule 2), draws into a free target and
//! takes the GPU fence as a sync_file fd: the frame is pending until the fd
//! polls readable, then attach + damage + frame + commit (no new frame is
//! drawn meanwhile; without native fences it waits on the CPU and commits at
//! once). Stopped, it keeps the last buffer and draws once per state change
//! (pause, seek, re-anchor); hidden (danmaku off), it attaches null and drops
//! the cache. A presentation switch only restacks the subsurface: it keeps
//! drawing throughout.
//!
//! Each comment gets one signed distance field, generated once at the
//! generation scale `k_s` (the largest fullscreen picture over all outputs,
//! [`Msg::GenScale`]) on a pool of `dm-sdf` threads ([`SdfWorker`]; one
//! field takes milliseconds, longer than the slack between frames, and a
//! cold cache needs hundreds at once) and uploaded once
//! by `dm-compose` when the result arrives, whenever danmaku is on
//! ([`raster_allowed`]). A frame requests the live comments still lacking
//! a field (drawn once it has arrived; stopped, its arrival asks for a
//! redraw); between frames `dm-compose` requests comments starting within
//! [`LOOKAHEAD_MS`] (same lookahead / keep rules as the overlay). Frames
//! draw each field at the current scale `k_t <= k_s` with the threshold
//! shader, so resizing and fullscreen switches never regenerate anything:
//! the cache is keyed only by the glyph style (the config without the
//! opacity, which is a uniform) and `k_s`. A picture above `k_s` (an output
//! the hint did not know) regenerates at the larger scale, like a style
//! change.
//!
//! Reading the shared connection: libwayland's multi-reader protocol
//! (`prepare_read` → poll the connection fd and a wake eventfd → `read` or
//! cancel by dropping the guard), never holding the guard while drawing.
//! Events for our queue that another thread reads and dispatches (GTK's
//! main loop, the video surface) wake us through the queue's waker, which
//! writes the eventfd. No timers drive frames.
//!
//! With `BILINUX_STATS=1` the thread logs a per-second CPU split
//! (`dm compose split`) and resize diagnostics ([`DragStats`], `dm drag:
//! own`); otherwise it takes no timestamps for it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::JoinHandle;

use danmaku::{BorderStyle, Kind, LayoutConfig, Placed};
use gtk4::gdk::prelude::*;
use gtk4::{gdk, glib};
use player::{DmCompositor, DmQuad, DmTexture};
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_callback::{self, WlCallback},
    wl_compositor::WlCompositor,
    wl_region::WlRegion,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::WlSurface,
};
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, delegate_noop, event_created_child,
};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};

use crate::danmaku_clock::DmClock;
use crate::dm_emote_bank::DmEmoteBank;
use crate::stats::Stats;
use crate::widgets::danmaku_overlay::{
    InFlight, KEEP_AHEAD_MS, LOOKAHEAD_MS, Motion, Pic, drawable_pic, is_live, keep_cached, place,
    prefetch_candidates, snap_device, visible_range,
};
use crate::widgets::dm_sdf::{self, SdfEntry, SdfGen};
use crate::widgets::video_surface;

/// Targets: one on screen, one queued at the compositor, one being drawn,
/// one spare.
const SLOTS: usize = 4;
/// Lookahead requests are sent only while fewer requests than this are in
/// flight, so a live comment a frame requests waits behind at most this
/// many lookahead generations.
const AHEAD_IN_FLIGHT: usize = 4;
/// Maximum comments prewarmed from the pre-`FileLoaded` stash window so a
/// dense burst cannot saturate the atlas or queue.
const PREWARM_MAX: usize = 128;
/// Frame-callback intervals kept for the refresh estimate (median).
const INTERVALS: usize = 15;
/// After an atlas upload failed (atlas full), a frame requests the
/// comment again from this long (µs) later; the lookahead does not retry.
const UPLOAD_RETRY_US: i64 = 250_000;
/// Relative tolerance between the target and the generation scale (layout
/// rounding of a fullscreen picture), and between two generation scales.
const K_SLACK: f64 = 1e-3;

/// Stacking of the danmaku subsurface (parent state).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum DmPlace {
    /// Own presentation: directly above the own video subsurface.
    AboveVideo,
    /// GTK presentation: directly below GTK's main surface, so above GTK's
    /// offloaded video (lowered below the main surface, see
    /// `DanmakuOverlay`'s snapshot) and below the OSD / toasts.
    #[default]
    BelowMain,
}

impl DmPlace {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::AboveVideo => "above-video",
            Self::BelowMain => "below-main",
        }
    }
}

/// The video picture in toplevel surface coordinates (logical px; on the
/// device grid, as the offload alignment puts it) and the surface scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DmGeom {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub scale: f64,
}

impl DmGeom {
    fn buffer_size(&self) -> (u32, u32) {
        let d = |v: f64| (v * self.scale).round().max(0.0) as u32;
        (d(self.w), d(self.h))
    }

    /// Buffer origin in surface device pixels.
    fn origin_dev(&self) -> (f64, f64) {
        ((self.x * self.scale).round(), (self.y * self.scale).round())
    }

    fn position(&self) -> (i32, i32) {
        (self.x.round() as i32, self.y.round() as i32)
    }

    fn destination(&self) -> (i32, i32) {
        (
            (self.w.round() as i32).max(1),
            (self.h.round() as i32).max(1),
        )
    }

    fn pic(&self) -> Pic {
        Pic {
            x: self.x,
            y: self.y,
            w: self.w,
            h: self.h,
        }
    }
}

/// Main thread → `dm-compose`.
pub(crate) enum Msg {
    Clock(DmClock),
    Items {
        items: Arc<[Placed]>,
        cfg: LayoutConfig,
        max_dur_ms: u32,
    },
    Geometry(DmGeom),
    /// The overlay's gating decision (its tick condition).
    Run(bool),
    /// Danmaku on (attach buffers) / off (attach null, drop the cache).
    Show(bool),
    /// Generation scale `k_s` (device px per PlayRes px of the largest
    /// fullscreen picture, [`dm_sdf::k_s`]); a change drops the cache.
    GenScale(f64),
    /// The stacking the main thread requested (diagnostics only: drawing is
    /// the same in both; the main thread restacks and answers the switch).
    Place(DmPlace),
    /// Fallback refresh rate until callbacks give an estimate.
    DisplayHz(f64),
    /// Gap prefetch point: request the lookahead now (no draw).
    Prefetch,
    /// Pre-`FileLoaded` stash window: pre-generate and upload distance fields
    /// around `start_ms` without drawing or committing a frame.
    Prewarm {
        items: Arc<[Placed]>,
        cfg: LayoutConfig,
        max_dur_ms: u32,
        start_ms: f64,
    },
}

/// `dm-compose` → main thread (called on the thread; the receiver hops to
/// the main context).
#[derive(Debug)]
pub(crate) enum Event {
    /// A running frame had no live comment (once until a non-empty frame or
    /// a new run).
    Empty,
    /// The thread stopped on an error (reason); the surface is gone.
    Exited(String),
}

/// eventfd that wakes the thread's poll: control messages and our event
/// queue's waker.
struct WakeFd(OwnedFd);

impl WakeFd {
    fn new() -> Result<Self, String> {
        // SAFETY: plain syscall; the result is checked and owned below.
        let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if raw < 0 {
            return Err(format!("eventfd: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: `raw` is a fresh fd we own.
        Ok(Self(unsafe { OwnedFd::from_raw_fd(raw) }))
    }

    fn ring(&self) {
        let one: u64 = 1;
        // SAFETY: valid fd; writes 8 bytes from a local. EAGAIN (counter
        // saturated) still leaves it readable.
        let _ = unsafe { libc::write(self.0.as_raw_fd(), (&raw const one).cast(), 8) };
    }

    fn drain(&self) {
        let mut v: u64 = 0;
        // SAFETY: valid non-blocking fd; reads 8 bytes into a local.
        let _ = unsafe { libc::read(self.0.as_raw_fd(), (&raw mut v).cast(), 8) };
    }
}

impl Wake for WakeFd {
    fn wake(self: Arc<Self>) {
        self.ring();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.ring();
    }
}

/// Dispatch state of the thread's event queue.
#[derive(Default)]
struct DmState {
    /// Target held by the compositor (attached, not yet released).
    busy: [bool; SLOTS],
    /// Live `wl_buffer` → slot mapping (kept while the buffer exists so reuse works).
    held_buffers: Vec<(WlBuffer, usize)>,
    /// Async `zwp_linux_buffer_params_v1.created` completions `(slot, target_id, buffer)`.
    created: Vec<(usize, u64, WlBuffer)>,
    /// Generation of the last `wl_surface.frame` callback that fired.
    frame_done: Option<u64>,
    import_failed: bool,
}

impl Dispatch<WlBuffer, ()> for DmState {
    fn event(
        state: &mut Self,
        buffer: &WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event
            && let Some((_, slot)) = state.held_buffers.iter().find(|(b, _)| b == buffer)
            && let Some(b) = state.busy.get_mut(*slot)
        {
            *b = false;
        }
    }
}

impl Dispatch<WlCallback, u64> for DmState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        cb_gen: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            state.frame_done = Some(*cb_gen);
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, (usize, u64)> for DmState {
    fn event(
        state: &mut Self,
        params: &ZwpLinuxBufferParamsV1,
        event: zwp_linux_buffer_params_v1::Event,
        data: &(usize, u64),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_buffer_params_v1::Event::Created { buffer } => {
                params.destroy();
                state.created.push((data.0, data.1, buffer));
            }
            zwp_linux_buffer_params_v1::Event::Failed => {
                params.destroy();
                state.import_failed = true;
            }
            _ => {}
        }
    }

    event_created_child!(DmState, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, ()),
    ]);
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for DmState {
    fn event(
        _: &mut Self,
        _: &ZwpLinuxDmabufV1,
        _: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(DmState: ignore WlSurface);
delegate_noop!(DmState: WlCompositor);
delegate_noop!(DmState: WlRegion);
delegate_noop!(DmState: WlSubcompositor);
delegate_noop!(DmState: WlSubsurface);
delegate_noop!(DmState: WpViewporter);
delegate_noop!(DmState: WpViewport);

/// The danmaku subsurface and its thread. Main thread only; dropping it
/// removes the subsurface and joins the thread.
pub(crate) struct DmSurface {
    conn: Connection,
    tx: mpsc::Sender<Option<Msg>>,
    wake: Arc<WakeFd>,
    subsurface: Option<WlSubsurface>,
    /// GTK's toplevel `wl_surface` (the parent) and the own video
    /// subsurface's (outlives us: the overlay drops us first).
    parent: WlSurface,
    above: WlSurface,
    place: DmPlace,
    position: Option<(i32, i32)>,
    thread: Option<JoinHandle<()>>,
}

impl DmSurface {
    /// Creates the danmaku subsurface of `toplevel`, stacked as `place`
    /// says (`above` is the own video subsurface), and starts `dm-compose`
    /// (hidden until told otherwise). `on_event` runs on that thread.
    /// `Err` (to log and fall back) when not on Wayland, a global is
    /// missing or EGL fails.
    pub(crate) fn new(
        toplevel: &gdk::Surface,
        above: &WlSurface,
        place: DmPlace,
        stats: Arc<Stats>,
        emote_bank: Option<Arc<DmEmoteBank>>,
        on_event: Box<dyn Fn(Event) + Send>,
    ) -> Result<Self, String> {
        let started = std::time::Instant::now();
        let (conn, parent) = video_surface::toplevel_parts(toplevel)?;
        let queue = conn.new_event_queue::<DmState>();
        let qh = queue.handle();
        let g = video_surface::bind_globals(&toplevel.display(), &qh)?;
        let registry = started.elapsed();
        let probe = video_surface::probe_info(&toplevel.display());
        let preferred_node = probe
            .as_ref()
            .and_then(|p| p.preferred_render_node().map(ToOwned::to_owned));
        // Guard destroys created Wayland objects if `WakeFd::new` or thread spawn fails.
        struct InitGuard {
            conn: Connection,
            surface: Option<WlSurface>,
            subsurface: Option<WlSubsurface>,
            viewport: Option<WpViewport>,
            dmabuf: Option<ZwpLinuxDmabufV1>,
        }
        impl Drop for InitGuard {
            fn drop(&mut self) {
                let mut touched = false;
                if let Some(v) = self.viewport.take() {
                    v.destroy();
                    touched = true;
                }
                if let Some(s) = self.subsurface.take() {
                    s.destroy();
                    touched = true;
                }
                if let Some(s) = self.surface.take() {
                    s.destroy();
                    touched = true;
                }
                if let Some(d) = self.dmabuf.take() {
                    d.destroy();
                    touched = true;
                }
                if touched {
                    let _ = self.conn.flush();
                }
            }
        }
        let surface = g.compositor.create_surface(&qh, ());
        let empty = g.compositor.create_region(&qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        let subsurface = g.subcompositor.get_subsurface(&surface, &parent, &qh, ());
        subsurface.set_desync();
        stack(&subsurface, place, &parent, above);
        let viewport = g.viewporter.get_viewport(&surface, &qh, ());
        g.viewporter.destroy();
        g.subcompositor.destroy();
        let dmabuf = g.dmabuf;
        let mut init_guard = InitGuard {
            conn: conn.clone(),
            surface: Some(surface),
            subsurface: Some(subsurface),
            viewport: Some(viewport),
            dmabuf: Some(dmabuf),
        };
        let wake = Arc::new(WakeFd::new()?);
        if let Err(e) = conn.flush() {
            tracing::debug!(error = %e, "dm surface: wayland flush");
        }

        let (tx, rx) = mpsc::channel::<Option<Msg>>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<String, String>>(1);
        struct ThreadWlGuard {
            conn: Connection,
            surface: Option<WlSurface>,
            viewport: Option<WpViewport>,
            dmabuf: Option<ZwpLinuxDmabufV1>,
        }
        impl ThreadWlGuard {
            fn into_parts(mut self) -> (Connection, WlSurface, WpViewport, ZwpLinuxDmabufV1) {
                (
                    self.conn.clone(),
                    self.surface.take().expect("surface"),
                    self.viewport.take().expect("viewport"),
                    self.dmabuf.take().expect("dmabuf"),
                )
            }
        }
        impl Drop for ThreadWlGuard {
            fn drop(&mut self) {
                let mut touched = false;
                if let Some(v) = self.viewport.take() {
                    v.destroy();
                    touched = true;
                }
                if let Some(s) = self.surface.take() {
                    s.destroy();
                    touched = true;
                }
                if let Some(d) = self.dmabuf.take() {
                    d.destroy();
                    touched = true;
                }
                if touched {
                    let _ = self.conn.flush();
                }
            }
        }
        let thread_wake = Arc::clone(&wake);
        let thread_wl = ThreadWlGuard {
            conn: conn.clone(),
            surface: init_guard.surface.take().expect("surface").into(),
            viewport: init_guard.viewport.take().expect("viewport").into(),
            dmabuf: init_guard.dmabuf.take().expect("dmabuf").into(),
        };
        let spawned = std::thread::Builder::new()
            .name("dm-compose".into())
            .spawn(move || {
                let (thread_conn, surface, viewport, dmabuf) = thread_wl.into_parts();
                let wl = Wl {
                    conn: thread_conn,
                    queue,
                    st: DmState::default(),
                    probe: probe.clone(),
                    surface,
                    viewport,
                    dmabuf,
                    buffers: (0..SLOTS).map(|_| DmSlotBuffer::Empty).collect(),
                };
                let mut comp =
                    match DmCompositor::new_with_device(SLOTS, preferred_node.as_deref()) {
                        Ok(c) => c,
                        Err(e) => {
                            let _ = ready_tx.send(Err(format!("EGL: {e}")));
                            wl.destroy();
                            return;
                        }
                    };
                match comp.probe_format() {
                    Ok((fourcc, modifier)) => {
                        if probe
                            .as_ref()
                            .is_some_and(|p| !p.supports_dmabuf(fourcc, modifier))
                        {
                            let _ = ready_tx.send(Err(format!(
                                "compositor does not support danmaku dmabuf format {fourcc:#010x} modifier {modifier:#x}"
                            )));
                            drop(comp);
                            wl.destroy();
                            return;
                        }
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(format!("dmabuf probe: {e}")));
                        drop(comp);
                        wl.destroy();
                        return;
                    }
                }
                // Generates on its own thread with its own pango objects.
                let sdf = match SdfWorker::spawn(
                    Arc::clone(&thread_wake),
                    stats.enabled(),
                    emote_bank.clone(),
                ) {
                    Ok(w) => w,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        drop(comp);
                        wl.destroy();
                        return;
                    }
                };
                let _ = ready_tx.send(Ok(comp.description().to_owned()));
                drop(ready_tx);
                let mut c =
                    Compose::new(wl, comp, sdf, rx, thread_wake, stats, emote_bank, on_event);
                c.place = place;
                let exit = c.run();
                let on_event = c.teardown();
                if let Err(reason) = exit {
                    on_event(Event::Exited(reason));
                }
            });
        let thread = match spawned {
            Ok(h) => h,
            Err(e) => {
                // `thread_wl` drops here and destroys viewport/surface/dmabuf;
                // `init_guard` drops here and destroys subsurface.
                return Err(format!("cannot spawn dm-compose: {e}"));
            }
        };
        let subsurface = init_guard.subsurface.take().expect("subsurface");
        let waited = std::time::Instant::now();
        let ready = ready_rx
            .recv()
            .unwrap_or_else(|_| Err("dm-compose died during setup".to_owned()));
        match ready {
            Ok(desc) => {
                tracing::debug!(context = %desc, "danmaku surface created");
                crate::open_timing::mark_with(
                    "danmaku subsurface created",
                    &format!(
                        "registry={} egl_wait={} total={}",
                        crate::open_timing::ms(registry),
                        crate::open_timing::ms(waited.elapsed()),
                        crate::open_timing::ms(started.elapsed())
                    ),
                );
            }
            Err(e) => {
                subsurface.destroy();
                let _ = conn.flush();
                let _ = thread.join();
                return Err(e);
            }
        }
        Ok(Self {
            conn,
            tx,
            wake,
            subsurface: Some(subsurface),
            parent,
            above: above.clone(),
            place,
            position: None,
            thread: Some(thread),
        })
    }

    /// Restacks the subsurface for a presentation (takes effect with GTK's
    /// next toplevel commit: the caller queues a draw).
    pub(crate) fn set_place(&mut self, place: DmPlace) {
        self.place = place;
        if let Some(sub) = &self.subsurface {
            stack(sub, place, &self.parent, &self.above);
            if let Err(e) = self.conn.flush() {
                tracing::debug!(error = %e, "dm surface: wayland flush");
            }
        }
        self.send(Msg::Place(place));
    }

    /// After a GTK paint in GTK presentation: GTK restacks its own video
    /// subsurface directly below the main surface whenever its stacking
    /// changes (first attach, offload regained), which puts it above us.
    /// Asking for `place_below(toplevel)` again after every paint bounds
    /// that to one frame. A request only: no flush, no commit (it rides on
    /// GTK's next commit, which GTK flushes).
    pub(crate) fn restack_below_main(&self) {
        if self.place == DmPlace::BelowMain
            && let Some(sub) = &self.subsurface
        {
            sub.place_below(&self.parent);
        }
    }

    pub(crate) fn send(&self, msg: Msg) {
        if self.tx.send(Some(msg)).is_ok() {
            self.wake.ring();
        }
    }

    /// Moves the subsurface and hands the geometry to the thread. True when
    /// the position changed: the caller must get GTK to commit the toplevel
    /// (subsurface position is parent state).
    pub(crate) fn set_geometry(&mut self, g: DmGeom) -> bool {
        let pos = g.position();
        let moved = self.position != Some(pos);
        if moved && let Some(sub) = &self.subsurface {
            sub.set_position(pos.0, pos.1);
            if let Err(e) = self.conn.flush() {
                tracing::debug!(error = %e, "dm surface: wayland flush");
            }
            self.position = Some(pos);
        }
        self.send(Msg::Geometry(g));
        moved
    }
}

/// Stacking request for `place` (parent state).
fn stack(sub: &WlSubsurface, place: DmPlace, parent: &WlSurface, above: &WlSurface) {
    match place {
        DmPlace::AboveVideo => sub.place_above(above),
        DmPlace::BelowMain => sub.place_below(parent),
    }
}

impl Drop for DmSurface {
    fn drop(&mut self) {
        // Unmaps at once (desync: no parent commit needed).
        if let Some(sub) = self.subsurface.take() {
            sub.destroy();
            let _ = self.conn.flush();
        }
        let _ = self.tx.send(None);
        self.wake.ring();
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
        tracing::debug!("danmaku surface destroyed");
    }
}

enum DmSlotBuffer {
    Empty,
    Pending {
        id: u64,
        params: ZwpLinuxBufferParamsV1,
    },
    Ready {
        id: u64,
        buffer: WlBuffer,
    },
}

/// Protocol side of the thread.
struct Wl {
    conn: Connection,
    queue: EventQueue<DmState>,
    st: DmState,
    probe: Option<Arc<video_surface::ProbeInfo>>,
    surface: WlSurface,
    viewport: WpViewport,
    dmabuf: ZwpLinuxDmabufV1,
    /// Per target state.
    buffers: Vec<DmSlotBuffer>,
}

impl Wl {
    fn destroy(mut self) {
        self.viewport.destroy();
        self.surface.destroy();
        for entry in self.buffers.drain(..) {
            match entry {
                DmSlotBuffer::Ready { buffer, .. } => buffer.destroy(),
                DmSlotBuffer::Pending { params, .. } => params.destroy(),
                DmSlotBuffer::Empty => {}
            }
        }
        self.st.held_buffers.clear();
        self.dmabuf.destroy();
        let _ = self.conn.flush();
    }

    /// `wl_buffer` of target `idx` (created asynchronously once per allocation).
    fn buffer_for(&mut self, idx: usize, t: &player::DmTarget) -> Result<Option<WlBuffer>, String> {
        if self
            .probe
            .as_ref()
            .is_some_and(|p| !p.supports_dmabuf(t.fourcc, t.modifier))
        {
            return Err(format!(
                "compositor does not support danmaku dmabuf format {:#010x} modifier {:#x}",
                t.fourcc, t.modifier
            ));
        }
        match &self.buffers[idx] {
            DmSlotBuffer::Ready { id, buffer } if *id == t.id => {
                return Ok(Some(buffer.clone()));
            }
            DmSlotBuffer::Pending { id, .. } if *id == t.id => {
                return Ok(None);
            }
            _ => {}
        }
        // Reallocated: the old buffer was released (the target was free).
        match std::mem::replace(&mut self.buffers[idx], DmSlotBuffer::Empty) {
            DmSlotBuffer::Ready { buffer: old, .. } => {
                self.st.held_buffers.retain(|(b, _)| b != &old);
                old.destroy();
            }
            DmSlotBuffer::Pending { params, .. } => {
                params.destroy();
            }
            DmSlotBuffer::Empty => {}
        }
        let qh = self.queue.handle();
        let params = self.dmabuf.create_params(&qh, (idx, t.id));
        params.add(
            t.fd(),
            0,
            t.offset,
            t.stride,
            (t.modifier >> 32) as u32,
            t.modifier as u32,
        );
        params.create(
            i32::try_from(t.width).map_err(|_| "width")?,
            i32::try_from(t.height).map_err(|_| "height")?,
            t.fourcc,
            zwp_linux_buffer_params_v1::Flags::empty(),
        );
        let _ = self.conn.flush();
        tracing::debug!(
            slot = idx,
            width = t.width,
            height = t.height,
            "dm surface: wl_buffer creation requested"
        );
        self.buffers[idx] = DmSlotBuffer::Pending { id: t.id, params };
        Ok(None)
    }
}

/// A drawn frame waiting for its GPU fence and/or async `wl_buffer.created`
/// before the commit. Its target is marked busy from the draw on.
struct Pending {
    idx: usize,
    target_id: u64,
    buffer: Option<WlBuffer>,
    /// sync_file of the GPU work (`None` when already waited on CPU).
    fence: Option<OwnedFd>,
    /// Viewport destination of the geometry it was drawn for.
    dest: (i32, i32),
    /// The fence polled readable (or CPU-waited already).
    ready: bool,
    /// At least one comment is drawn (open timing).
    shows: bool,
}

/// A comment's distance field (and colour layer) on the atlas.
struct Tex {
    sdf: DmTexture,
    emoji: Option<DmTexture>,
    /// Texture size, texels.
    w: i32,
    h: i32,
    /// See [`SdfEntry`].
    spread: f32,
    k_s: f64,
    box_x: f64,
    box_y: f64,
    box_w: f64,
    box_h: f64,
}

/// One cached comment.
struct Entry {
    /// `None`: nothing to draw (the generator gave nothing, so it is not
    /// tried again, or the upload failed: see `retry_at_us`).
    tex: Option<Tex>,
    /// The atlas upload failed: a frame requests it again from this time
    /// (µs, `glib::monotonic_time`) on; the lookahead treats it as known.
    retry_at_us: Option<i64>,
    start_ms: u32,
    dur_ms: u32,
}

/// The glyph style a distance field depends on: font size (comment sizes
/// and border widths scale with it), weight and border. Opacity is a shader
/// uniform; speed, area and spacing only move the boxes.
fn glyph_style(cfg: &LayoutConfig) -> (u64, bool, BorderStyle) {
    (cfg.base_fs.to_bits(), cfg.bold, cfg.border)
}

/// Why the field cache was cleared (the `dm clear:` stats line).
#[derive(Clone, Copy)]
enum Clear {
    /// Outline, bold or size changed.
    Style,
    /// Danmaku turned off.
    Hidden,
    /// `Msg::GenScale` grew past the generation scale.
    HintGrew(f64),
    /// The picture's target scale outgrew the generation scale.
    Outgrew {
        k_t: f64,
        new: f64,
    },
    /// The item list was cleared (new file, cid switch).
    Emptied,
    Teardown,
}

impl std::fmt::Display for Clear {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Style => f.write_str("reason=style"),
            Self::Hidden => f.write_str("reason=hidden"),
            Self::HintGrew(k) => write!(f, "reason=hint-grew hint={k:.4}"),
            Self::Outgrew { k_t, new } => write!(f, "reason=outgrew k_t={k_t:.4} new={new:.4}"),
            Self::Emptied => f.write_str("reason=emptied"),
            Self::Teardown => f.write_str("reason=teardown"),
        }
    }
}

/// Whether two scales are the same within [`K_SLACK`].
fn same_scale(a: f64, b: f64) -> bool {
    (a - b).abs() <= K_SLACK * a.abs().max(b.abs())
}

/// The generation scale for a frame at target scale `k_t`: the current one
/// (`current`) while it covers `k_t` (drawing only shrinks), whatever the
/// hint (a smaller hint keeps it, see [`hint_regenerates`]); otherwise the
/// larger of hint and `k_t`, which always exceeds `current` (the caller
/// then clears the cache). Returns `(k_s, changed)`.
fn next_gen_scale(current: Option<f64>, hint: Option<f64>, k_t: f64) -> (f64, bool) {
    if let Some(k) = current
        && k_t <= k * (1.0 + K_SLACK)
    {
        return (k, false);
    }
    (hint.map_or(k_t, |h| h.max(k_t)), true)
}

/// Whether a new generation-scale hint `hint` regenerates the fields
/// cached at `current`: only a larger one. Fields of a larger scale draw
/// every picture up to it (drawing only shrinks), so a smaller hint (a
/// fit mode that stops cropping, an output gone) keeps them, and a hint
/// toggling between two aspects regenerates at most once.
fn hint_regenerates(current: Option<f64>, hint: f64) -> bool {
    current.is_some_and(|k| hint > k * (1.0 + K_SLACK))
}

/// Generation scale used for pre-`FileLoaded` prewarming: reuses the current
/// `k_gen` (never shrinks it), otherwise falls back to a valid `k_hint`, or
/// skips when no scale is known yet.
fn prewarm_gen_scale(k_gen: Option<f64>, k_hint: Option<f64>) -> Option<f64> {
    let valid = |k: &f64| k.is_finite() && *k > 0.0;
    k_gen.filter(valid).or_else(|| k_hint.filter(valid))
}

/// Candidate indices to prewarm at `start_ms`: live comments first, then those
/// starting within `(start_ms, start_ms + LOOKAHEAD_MS]`, capped at `limit`.
fn prewarm_candidates(
    items: &[Placed],
    start_ms: f64,
    max_dur_ms: u32,
    known: impl Fn(u64) -> bool,
    limit: usize,
) -> Vec<usize> {
    let start_ms = if start_ms.is_finite() {
        start_ms.max(0.0)
    } else {
        0.0
    };
    prefetch_candidates(
        items,
        start_ms,
        max_dur_ms,
        LOOKAHEAD_MS,
        true,
        known,
        limit,
    )
}

/// Whether receiving an empty `Msg::Items` should clear the field cache and
/// bump the generation: covers both replacing active items and cancelling a
/// prewarm-only window (rapid cid switch before `FileLoaded`).
fn should_clear_on_empty(had_items: bool, had_prewarm: bool) -> bool {
    had_items || had_prewarm
}

/// Whether an arriving distance field while stopped should schedule a redraw:
/// never while `items` is empty (prewarm window).
fn should_redraw_on_field_ready(
    run: bool,
    has_items: bool,
    drawn_t_ms: f64,
    start_ms: u32,
    dur_ms: u32,
) -> bool {
    !run && has_items
        && f64::from(start_ms) <= drawn_t_ms
        && drawn_t_ms < f64::from(start_ms) + f64::from(dur_ms)
}

/// Whether `draw()` should advance `drawn_t_ms` / `SdfShared::now_ms` and run
/// time-based eviction: skipped when drawing an empty clear frame while a new
/// cid's prewarm is in progress, so an old video clock cannot skip or evict
/// the prewarmed fields.
fn should_track_draw_time(has_items: bool, has_prewarm: bool) -> bool {
    has_items || !has_prewarm
}

/// Upper bound of [`sdf_threads`].
const MAX_SDF_THREADS: usize = 4;

/// Number of `dm-sdf` threads for `cores` available cores: one core is left
/// to the rest of the player, at least one thread, at most
/// [`MAX_SDF_THREADS`] (a cold cache of a few hundred comments fills in
/// about 20 frames at 4; more threads mostly compete with mpv and the
/// compositor during the burst).
fn sdf_threads(cores: Option<usize>) -> usize {
    cores
        .map_or(1, |n| n.saturating_sub(1))
        .clamp(1, MAX_SDF_THREADS)
}

/// One request to the `dm-sdf` threads.
struct SdfJob {
    generation: u64,
    bank_ver: u64,
    p: Placed,
    cfg: Arc<LayoutConfig>,
    k_s: f64,
}

/// One result of a `dm-sdf` thread.
struct SdfDone {
    generation: u64,
    bank_ver: u64,
    id: u64,
    start_ms: u32,
    dur_ms: u32,
    /// Not generated: out of the keep window when its turn came (seek).
    skipped: bool,
    /// Generated with fallback text because an emote missed `DmEmoteBank`.
    missing_emote: bool,
    /// `None` also when the generator gave nothing.
    entry: Option<SdfEntry>,
    /// Thread CPU (ns) and wall time (µs) of the generation (0 untimed).
    cpu_ns: i64,
    wall_us: i64,
}

/// State the `dm-sdf` threads read without a round trip to `dm-compose`.
struct SdfShared {
    /// Current [`InFlight`] generation; queued requests of older ones are
    /// skipped without a result.
    generation: AtomicU64,
    /// Latest drawn / looked-ahead video time (ms, `f64` bits).
    now_ms: AtomicU64,
    /// Some `dm-sdf` thread has exited ([`ExitGuard`]). The others may
    /// still run, but the requests it had taken never return: `dm-compose`
    /// treats this like a disconnected result channel.
    exited: AtomicBool,
}

/// Handle of the `dm-sdf` thread pool, owned by `dm-compose`: [`sdf_threads`]
/// threads take requests from one shared queue, each with its own
/// [`SdfGen`], and results may arrive out of order. Dropping it closes the
/// request channel and joins every thread (after the comment each is
/// generating).
struct SdfWorker {
    tx: Option<mpsc::Sender<SdfJob>>,
    rx: mpsc::Receiver<SdfDone>,
    shared: Arc<SdfShared>,
    threads: Vec<JoinHandle<()>>,
}

impl SdfWorker {
    /// Starts the threads; each rings `wake` after each result and times
    /// the generations if `timed`. `Err` when one cannot start or pango has
    /// no cairo font options (the ones already started are joined).
    fn spawn(
        wake: Arc<WakeFd>,
        timed: bool,
        emote_bank: Option<Arc<DmEmoteBank>>,
    ) -> Result<Self, String> {
        let n = sdf_threads(std::thread::available_parallelism().ok().map(|n| n.get()));
        let (tx, jobs) = mpsc::channel::<SdfJob>();
        let jobs = Arc::new(Mutex::new(jobs));
        let (done_tx, rx) = mpsc::channel::<SdfDone>();
        let shared = Arc::new(SdfShared {
            generation: AtomicU64::new(0),
            now_ms: AtomicU64::new(0f64.to_bits()),
            exited: AtomicBool::new(false),
        });
        let mut worker = Self {
            tx: Some(tx),
            rx,
            shared,
            threads: Vec::with_capacity(n),
        };
        for i in 0..n {
            let (ready_tx, ready_rx) = mpsc::sync_channel::<bool>(1);
            let jobs = Arc::clone(&jobs);
            let done_tx = done_tx.clone();
            let shared = Arc::clone(&worker.shared);
            let wake = Arc::clone(&wake);
            let bank = emote_bank.clone();
            let thread = std::thread::Builder::new()
                .name(format!("dm-sdf-{i}"))
                .spawn(move || {
                    // On any exit (also a panic while generating) `done_tx`
                    // drops first, then the guard flags the exit and wakes
                    // `dm-compose`, even while stopped with requests in
                    // flight.
                    let _guard = ExitGuard {
                        shared: Arc::clone(&shared),
                        wake: Arc::clone(&wake),
                    };
                    let done_tx = done_tx;
                    // pango objects of this thread (not thread-safe; never
                    // shared).
                    let Some(mut sdf) = SdfGen::new() else {
                        let _ = ready_tx.send(false);
                        return;
                    };
                    let _ = ready_tx.send(true);
                    drop(ready_tx);
                    sdf_thread(
                        &mut sdf,
                        &jobs,
                        &done_tx,
                        &shared,
                        &wake,
                        bank.as_deref(),
                        timed,
                    );
                });
            // Dropping `worker` on failure closes the queue and joins the
            // threads already started.
            let thread = thread.map_err(|e| format!("cannot spawn dm-sdf-{i}: {e}"))?;
            worker.threads.push(thread);
            if ready_rx.recv() != Ok(true) {
                return Err("pango: no cairo font options".to_owned());
            }
        }
        Ok(worker)
    }

    /// Queues a request; `false` when the threads are gone.
    fn send(&self, job: SdfJob) -> bool {
        self.tx.as_ref().is_some_and(|tx| tx.send(job).is_ok())
    }

    /// Whether any thread has exited (see [`SdfShared::exited`]).
    fn exited(&self) -> bool {
        self.shared.exited.load(Ordering::Acquire)
    }

    fn set_generation(&self, generation: u64) {
        self.shared.generation.store(generation, Ordering::Release);
    }

    fn set_now_ms(&self, t_ms: f64) {
        self.shared.now_ms.store(t_ms.to_bits(), Ordering::Relaxed);
    }
}

/// Held by each `dm-sdf` thread: on drop (any exit, also a panic) flags
/// [`SdfShared::exited`] and rings the eventfd.
struct ExitGuard {
    shared: Arc<SdfShared>,
    wake: Arc<WakeFd>,
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        self.shared.exited.store(true, Ordering::Release);
        self.wake.ring();
    }
}

impl Drop for SdfWorker {
    fn drop(&mut self) {
        self.tx = None;
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// `dm-sdf` thread body: one request at a time from the shared queue, until
/// the channel closes. The queue lock is held only while taking a request
/// (an idle thread blocks in `recv` holding it, the others block on the
/// lock), never while generating.
fn sdf_thread(
    sdf: &mut SdfGen,
    jobs: &Mutex<mpsc::Receiver<SdfJob>>,
    done: &mpsc::Sender<SdfDone>,
    shared: &SdfShared,
    wake: &WakeFd,
    bank: Option<&DmEmoteBank>,
    timed: bool,
) {
    let clocks = || {
        if timed {
            (glib::monotonic_time(), Split::cpu_ns())
        } else {
            (0, 0)
        }
    };
    loop {
        // A poisoned lock (cannot happen: nothing panics while holding it)
        // ends the thread like a closed queue.
        let Ok(job) = jobs
            .lock()
            .map_err(drop)
            .and_then(|q| q.recv().map_err(drop))
        else {
            return;
        };
        if shared.generation.load(Ordering::Acquire) != job.generation {
            // `dm-compose` forgot this id; nothing to report.
            continue;
        }
        let p = &job.p;
        let now_ms = f64::from_bits(shared.now_ms.load(Ordering::Relaxed));
        let skipped = !keep_cached(p.time_ms, p.duration_ms, now_ms, KEEP_AHEAD_MS);
        let (w0, c0) = clocks();
        let (entry, missing_emote) = if skipped {
            (None, false)
        } else {
            match sdf.generate_with_emotes(p, &job.cfg, job.k_s, bank) {
                Some((e, miss)) => (Some(e), miss),
                None => (None, false),
            }
        };
        let (w1, c1) = clocks();
        let sent = done.send(SdfDone {
            generation: job.generation,
            bank_ver: job.bank_ver,
            id: p.id,
            start_ms: p.time_ms,
            dur_ms: p.duration_ms,
            skipped,
            missing_emote,
            entry,
            cpu_ns: c1 - c0,
            wall_us: w1 - w0,
        });
        if sent.is_err() {
            return;
        }
        wake.ring();
    }
}

/// The `dm-compose` thread's state.
struct Compose {
    wl: Wl,
    comp: DmCompositor,
    rx: mpsc::Receiver<Option<Msg>>,
    wake: Arc<WakeFd>,
    stats: Arc<Stats>,
    on_event: Box<dyn Fn(Event) + Send>,
    /// Distance-field generator threads.
    sdf: SdfWorker,
    /// Ids requested from it, tagged with the cache generation (bumped by
    /// every cache clear).
    in_flight: InFlight,
    /// A request could not be sent (`dm-sdf` is gone): the loop stops.
    sdf_gone: bool,
    /// Video time (ms) of the last drawn frame (NaN: none yet).
    drawn_t_ms: f64,
    /// Active pre-`FileLoaded` prewarm start time (ms); `Some` while `items`
    /// is empty and distance fields for the upcoming cid are being prewarmed.
    prewarm_t_ms: Option<f64>,

    clock: DmClock,
    items: Arc<[Placed]>,
    cfg: Arc<LayoutConfig>,
    max_dur_ms: u32,
    geom: Option<DmGeom>,
    run: bool,
    show: bool,
    /// Requested stacking ([`Msg::Place`]; diagnostics only).
    place: DmPlace,
    hz_hint: f64,
    /// Generation scale from the main thread ([`Msg::GenScale`]).
    k_hint: Option<f64>,
    /// Scale the cached fields were generated at (`None`: not yet decided,
    /// set by the first frame or lookahead).
    k_gen: Option<f64>,

    /// Distance fields by comment id, all of one glyph style and `k_gen`.
    cache: HashMap<u64, Entry>,
    /// Ids currently showing fallback text waiting for `emote_bank` updates.
    fallback_ids: HashSet<u64>,
    emote_bank: Option<Arc<DmEmoteBank>>,
    emote_ver: u64,
    emote_waker_id: Option<u64>,
    /// Ids generated since the cache was last cleared (duplicate count).
    seen: HashSet<u64>,
    /// A frame with a comment was committed (open timing).
    first_shown: bool,
    /// A state change to show while stopped.
    dirty: bool,
    /// A buffer is attached (the surface is mapped).
    attached: bool,
    /// A `wl_surface.frame` callback was requested and has not fired.
    cb_pending: bool,
    /// Generation of the requested callback; bumped when it is abandoned
    /// (null attach: an unmapped surface may never get it), so a late
    /// `done` of an old one cannot start a second callback chain.
    cb_gen: u64,
    last_cb_us: i64,
    intervals: VecDeque<i64>,
    destination: Option<(i32, i32)>,
    /// An empty running frame was reported; reset by a non-empty frame or
    /// a new run.
    empty_posted: bool,
    quads: Vec<DmQuad>,
    pending: Option<Pending>,
    split: Split,
    drag: DragStats,
    /// `dm stall: own` diagnostics.
    motion: Motion,
    /// `dm late:` diagnostics.
    late: LateTrace,
}

/// Late-commit attribution (`BILINUX_STATS=1` only): wall-clock times
/// (µs, `glib::monotonic_time`) of one callback → draw → fence → commit
/// cycle. A commit more than 1.5 refresh intervals after the previous one
/// logs `dm late:` with where the time went (at most [`LateTrace::MAX_LINES`]
/// a second; the rest are counted in the next line).
#[derive(Default)]
struct LateTrace {
    on: bool,
    last_commit_us: i64,
    /// Last frame callback handled (any cycle).
    last_cb_us: i64,
    /// This cycle's frame callback and the one before it (0: none).
    cb_us: i64,
    prev_cb_us: i64,
    draw_start_us: i64,
    draw_end_us: i64,
    fence_us: i64,
    /// Field uploads since the last commit, wall µs.
    upload_n: u32,
    upload_us: i64,
    since_us: i64,
    lines: u32,
    dropped: u32,
}

impl LateTrace {
    const MAX_LINES: u32 = 10;

    fn new(on: bool) -> Self {
        Self {
            on,
            ..Self::default()
        }
    }

    fn callback(&mut self, now_us: i64) {
        if self.on {
            self.prev_cb_us = std::mem::replace(&mut self.last_cb_us, now_us);
            self.cb_us = now_us;
        }
    }

    /// One field upload took `wall_us`.
    fn uploaded(&mut self, wall_us: i64) {
        if self.on {
            self.upload_n += 1;
            self.upload_us += wall_us;
        }
    }

    fn committed(&mut self, now_us: i64, interval_us: f64) {
        if !self.on {
            return;
        }
        if now_us - self.since_us >= 1_000_000 {
            self.since_us = now_us;
            self.lines = 0;
        }
        // Only cycles a frame callback drove (not the first frame of a run).
        let gap = now_us - self.last_commit_us;
        if self.last_commit_us > 0 && self.cb_us > 0 && gap as f64 > 1.5 * interval_us {
            if self.lines < Self::MAX_LINES {
                self.lines += 1;
                let ms = |us: i64| us as f64 / 1000.0;
                let since = |a: i64, b: i64| if a > 0 && b > 0 { ms(b - a) } else { -1.0 };
                tracing::info!(
                    "dm late: gap={:.2}ms interval={:.2}ms cb_gap={:.2}ms cb_to_draw={:.2}ms draw={:.2}ms upload n={} {:.2}ms gpu={:.2}ms fence_to_commit={:.2}ms dropped={}",
                    ms(gap),
                    interval_us / 1000.0,
                    since(self.prev_cb_us, self.cb_us),
                    since(self.cb_us, self.draw_start_us),
                    since(self.draw_start_us, self.draw_end_us),
                    self.upload_n,
                    ms(self.upload_us),
                    since(self.draw_end_us, self.fence_us),
                    since(self.fence_us, now_us),
                    std::mem::take(&mut self.dropped),
                );
            } else {
                self.dropped += 1;
            }
        }
        *self = Self {
            on: true,
            last_commit_us: now_us,
            last_cb_us: self.last_cb_us,
            since_us: self.since_us,
            lines: self.lines,
            dropped: self.dropped,
            ..Self::default()
        };
    }
}

/// Per-second resize diagnostics of the own presentation (`BILINUX_STATS=1`
/// only; logged as `dm drag: own frames= geoms=` in seconds where the
/// picture geometry changed): drawn frames and geometry changes. Fields
/// never regenerate on a resize, so there is nothing else to count.
#[derive(Default)]
struct DragStats {
    on: bool,
    since_us: i64,
    frames: u32,
    geoms: u32,
}

impl DragStats {
    fn new(on: bool) -> Self {
        Self {
            on,
            ..Self::default()
        }
    }

    /// Logs and resets once a second (only seconds with a geometry change).
    fn tick(&mut self) {
        if !self.on {
            return;
        }
        let now = glib::monotonic_time();
        if self.since_us == 0 {
            self.since_us = now;
            return;
        }
        if now - self.since_us < 1_000_000 {
            return;
        }
        if self.geoms > 0 {
            tracing::info!("dm drag: own frames={} geoms={}", self.frames, self.geoms);
        }
        *self = Self {
            on: true,
            since_us: now,
            ..Self::default()
        };
    }
}

/// Per-second CPU split of the thread (`BILINUX_STATS=1` only, logged at
/// info; otherwise [`Split::now`] reads no clock and nothing is logged).
/// Sections: `gl` records the frame; `fence` is the CPU of taking the GPU
/// fence (sync + flush + fd, or the whole blocking wait in the fallback);
/// waiting for a fence fd happens in `poll`, so it is part of `wait`
/// (`wake fence=` counts those wakes); `raster` is requesting distance
/// fields and uploading the returned ones (the `dm-sdf` threads generate
/// them, reported as `sdf`).
#[derive(Default)]
struct Split {
    on: bool,
    /// Thread CPU ns per section, see [`Split::NAMES`].
    ns: [i64; 7],
    loops: u32,
    frames: u32,
    wake_fd: u32,
    wake_event: u32,
    wake_fence: u32,
    wake_none: u32,
    /// Frames whose fence was waited on the CPU (no / failed fence fd).
    cpu_waits: u32,
    /// Requests (any outcome), those of an id already requested since the
    /// last cache clear, and clears of a non-empty cache.
    rasters: u32,
    dup_rasters: u32,
    clears: u32,
    /// Fields generated, the generating `dm-sdf` thread's CPU (ns) and wall
    /// time (µs) summed per field (generation only; fields generated in
    /// parallel each count in full), and the longest wall time.
    sdf_n: u32,
    sdf_ns: i64,
    sdf_wall_us: i64,
    sdf_wall_max_us: i64,
    /// Field uploads and their wall time (µs).
    upload_n: u32,
    upload_us: i64,
    /// Of the fields, with a colour (emoji) layer.
    emoji_n: u32,
    /// Atlas uploads that failed (the comment is retried later).
    upload_fail: u32,
    /// Live comments left out of a frame (field still in flight), summed
    /// over frames, and the frames with any.
    missing: u32,
    missing_frames: u32,
    since_us: i64,
    cpu0: i64,
}

impl Split {
    const DISPATCH: usize = 0;
    const PLACE: usize = 1;
    const RASTER: usize = 2;
    const GL: usize = 3;
    const FENCE: usize = 4;
    const COMMIT: usize = 5;
    const WAIT: usize = 6;
    const NAMES: [&str; 7] = [
        "dispatch", "place", "raster", "gl", "fence", "commit", "wait",
    ];

    fn new(on: bool) -> Self {
        Self {
            on,
            ..Self::default()
        }
    }

    /// Thread CPU time in ns (0 when off).
    fn now(&self) -> i64 {
        if !self.on {
            return 0;
        }
        Self::cpu_ns()
    }

    fn cpu_ns() -> i64 {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: valid out pointer.
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
        t.tv_sec * 1_000_000_000 + t.tv_nsec
    }

    /// Adds the CPU since `t0` to `sec` and returns the current time.
    fn add(&mut self, sec: usize, t0: i64) -> i64 {
        if !self.on {
            return 0;
        }
        let t = Self::cpu_ns();
        self.ns[sec] += t - t0;
        t
    }

    /// Logs and resets once a second; `place` is the current stacking.
    fn tick(&mut self, place: DmPlace) {
        if !self.on {
            return;
        }
        let place = place.label();
        let wall = glib::monotonic_time();
        if self.since_us == 0 {
            self.since_us = wall;
            self.cpu0 = Self::cpu_ns();
            return;
        }
        let dt = wall - self.since_us;
        if dt < 1_000_000 {
            return;
        }
        let cpu = Self::cpu_ns();
        let total = cpu - self.cpu0;
        let f = f64::from(self.frames.max(1));
        let parts: Vec<String> = Self::NAMES
            .iter()
            .zip(self.ns)
            .map(|(n, ns)| format!("{n}={:.0}us/f", ns as f64 / 1e3 / f))
            .collect();
        tracing::info!(
            "dm compose split: place={} cpu={:.1}% frames={} loops={} wake fd={} ev={} fence={} none={} cpu_waits={} raster n={} dup={} clears={} sdf n={} us={:.0} wall={:.2}ms max={:.2}ms upload n={} us={:.0} emoji n={} upload_fail={} missing={} in {} frames total={:.0}us/f unaccounted={:.0}us/f {}",
            place,
            total as f64 / (dt as f64 * 1e3) * 100.0,
            self.frames,
            self.loops,
            self.wake_fd,
            self.wake_event,
            self.wake_fence,
            self.wake_none,
            self.cpu_waits,
            self.rasters,
            self.dup_rasters,
            self.clears,
            self.sdf_n,
            self.sdf_ns as f64 / 1e3 / f64::from(self.sdf_n.max(1)),
            self.sdf_wall_us as f64 / 1e3 / f64::from(self.sdf_n.max(1)),
            self.sdf_wall_max_us as f64 / 1e3,
            self.upload_n,
            self.upload_us as f64 / f64::from(self.upload_n.max(1)),
            self.emoji_n,
            self.upload_fail,
            self.missing,
            self.missing_frames,
            total as f64 / 1e3 / f,
            (total - self.ns.iter().sum::<i64>()) as f64 / 1e3 / f,
            parts.join(" ")
        );
        *self = Self {
            on: true,
            since_us: wall,
            cpu0: cpu,
            ..Self::default()
        };
    }
}

enum Flow {
    Continue,
    Quit,
}

/// Whether the thread may generate at all (lookahead or in a frame):
/// whenever danmaku is on. The subsurface draws in both presentations (own:
/// above the own video; GTK: below GTK's main surface), so there is no
/// withdrawn state any more in which GTK's layer would rasterize instead.
fn raster_allowed(show: bool) -> bool {
    show
}

/// Frees an entry's atlas rectangles.
fn free_entry(comp: &mut DmCompositor, e: Entry) {
    if let Some(t) = e.tex {
        comp.delete(t.sdf);
        if let Some(em) = t.emoji {
            comp.delete(em);
        }
    }
}

/// Uploads a generated field (and its colour layer) into the atlas; on
/// failure nothing stays allocated.
fn upload_entry(comp: &mut DmCompositor, e: &SdfEntry) -> Result<Tex, player::Error> {
    let stride = usize::try_from(e.w).unwrap_or(0);
    let sdf = comp.upload_r8(e.w, e.h, stride, &e.sdf)?;
    let emoji = match &e.emoji {
        Some(layer) => match comp.upload(e.w, e.h, 4 * stride, layer) {
            Ok(t) => Some(t),
            Err(err) => {
                comp.delete(sdf);
                return Err(err);
            }
        },
        None => None,
    };
    Ok(Tex {
        sdf,
        emoji,
        w: e.w,
        h: e.h,
        spread: e.spread,
        k_s: e.k_s,
        box_x: e.box_x,
        box_y: e.box_y,
        box_w: e.box_w,
        box_h: e.box_h,
    })
}

impl Compose {
    #[allow(clippy::too_many_arguments)]
    fn new(
        wl: Wl,
        comp: DmCompositor,
        sdf: SdfWorker,
        rx: mpsc::Receiver<Option<Msg>>,
        wake: Arc<WakeFd>,
        stats: Arc<Stats>,
        emote_bank: Option<Arc<DmEmoteBank>>,
        on_event: Box<dyn Fn(Event) + Send>,
    ) -> Self {
        let (emote_ver, emote_waker_id) = match &emote_bank {
            Some(bank) => {
                let w = Arc::clone(&wake);
                let id = bank.register_waker(Arc::new(move || w.ring()));
                (bank.version(), Some(id))
            }
            None => (0, None),
        };
        Self {
            wl,
            comp,
            rx,
            wake,
            split: Split::new(stats.enabled()),
            drag: DragStats::new(stats.enabled()),
            motion: Motion::new(stats.enabled()),
            late: LateTrace::new(stats.enabled()),
            stats,
            on_event,
            sdf,
            in_flight: InFlight::default(),
            sdf_gone: false,
            drawn_t_ms: f64::NAN,
            prewarm_t_ms: None,
            clock: DmClock::new(),
            items: Arc::from(Vec::new()),
            cfg: Arc::new(LayoutConfig::default()),
            max_dur_ms: 0,
            geom: None,
            run: false,
            show: false,
            place: DmPlace::default(),
            hz_hint: 0.0,
            k_hint: None,
            k_gen: None,
            cache: HashMap::new(),
            fallback_ids: HashSet::new(),
            emote_bank,
            emote_ver,
            emote_waker_id,
            seen: HashSet::new(),
            first_shown: false,
            dirty: false,
            attached: false,
            cb_pending: false,
            cb_gen: 0,
            last_cb_us: 0,
            intervals: VecDeque::with_capacity(INTERVALS),
            destination: None,
            empty_posted: false,
            quads: Vec::new(),
            pending: None,
        }
    }

    /// The thread's loop; `Err` (reason) when it stops on an error, `Ok`
    /// when the owner hung up.
    fn run(&mut self) -> Result<(), String> {
        let waker = Waker::from(Arc::clone(&self.wake));
        let mut cx = Context::from_waker(&waker);
        loop {
            self.split.tick(self.place);
            self.drag.tick();
            self.motion.tick(glib::monotonic_time(), "own");
            self.split.loops += 1;
            let t0 = self.split.now();
            // Consume wakes before looking at what they announce: a ring
            // for an event or message handled below then does not cost an
            // extra empty loop, and any ring after this point still makes
            // the next poll return (or `prepare_read` refuse).
            self.wake.drain();
            // Our events (also those another thread read for us; the waker
            // rings the eventfd when one is queued while we wait).
            if let Poll::Ready(Err(e)) = self
                .wl
                .queue
                .poll_dispatch_pending(&mut cx, &mut self.wl.st)
            {
                return Err(format!("wayland dispatch: {e}"));
            }
            if self.wl.st.import_failed {
                return Err("compositor rejected the dmabuf".to_owned());
            }
            for (slot, id, buffer) in std::mem::take(&mut self.wl.st.created) {
                if let Some(entry) = self.wl.buffers.get_mut(slot)
                    && matches!(entry, DmSlotBuffer::Pending { id: pending_id, .. } if *pending_id == id)
                {
                    self.wl.st.held_buffers.push((buffer.clone(), slot));
                    if let Some(p) = self.pending.as_mut()
                        && p.idx == slot
                        && p.target_id == id
                    {
                        p.buffer = Some(buffer.clone());
                    }
                    *entry = DmSlotBuffer::Ready { id, buffer };
                } else {
                    buffer.destroy();
                }
            }
            if let Flow::Quit = self.drain_messages() {
                return Ok(());
            }
            if let Some(bank) = &self.emote_bank {
                let ver = bank.version();
                if ver != self.emote_ver {
                    self.emote_ver = ver;
                    let mut evicted = false;
                    for id in self.fallback_ids.drain() {
                        if let Some(old) = self.cache.remove(&id) {
                            self.seen.remove(&id);
                            if should_redraw_on_field_ready(
                                self.run,
                                !self.items.is_empty(),
                                self.drawn_t_ms,
                                old.start_ms,
                                old.dur_ms,
                            ) {
                                evicted = true;
                            }
                            free_entry(&mut self.comp, old);
                        }
                    }
                    if evicted {
                        self.dirty = true;
                    }
                }
            }
            if let Some(done) = self.wl.st.frame_done.take()
                && done == self.cb_gen
            {
                self.cb_pending = false;
                let now = glib::monotonic_time();
                self.note_callback(now);
                self.motion.callback(now);
                self.late.callback(now);
            }
            self.split.add(Split::DISPATCH, t0);
            // Upload what `dm-sdf` finished before drawing with it.
            let t0 = self.split.now();
            self.accept_fields()?;
            self.split.add(Split::RASTER, t0);
            self.present().map_err(|e| format!("draw: {e}"))?;
            let t0 = self.split.now();
            if let Err(e) = self.wl.conn.flush() {
                tracing::debug!(error = %e, "dm surface: wayland flush");
            }
            let t0 = self.split.add(Split::COMMIT, t0);
            // No timeout: only frame callbacks, messages, events, fences
            // and generated fields wake the loop.
            self.request_ahead();
            let t0 = self.split.add(Split::RASTER, t0);
            let ok = self.wait(-1);
            self.split.add(Split::WAIT, t0);
            ok?;
        }
    }

    /// Applies queued control messages.
    fn drain_messages(&mut self) -> Flow {
        loop {
            match self.rx.try_recv() {
                Ok(Some(m)) => self.apply(m),
                Ok(None) | Err(mpsc::TryRecvError::Disconnected) => return Flow::Quit,
                Err(mpsc::TryRecvError::Empty) => return Flow::Continue,
            }
        }
    }

    fn apply(&mut self, m: Msg) {
        match m {
            Msg::Clock(c) => self.clock = c,
            Msg::Items {
                items,
                cfg,
                max_dur_ms,
            } => {
                // The opacity is a uniform: changing it keeps the fields.
                if glyph_style(&self.cfg) != glyph_style(&cfg) {
                    self.clear_cache(Clear::Style);
                }
                if *self.cfg != cfg {
                    self.cfg = Arc::new(cfg);
                }
                // Cleared (live: new file, whose clock may restart below
                // the old one, or cid switch while a prewarm is pending):
                // time-based eviction would keep fields of comments that
                // never come back, so drop them all now.
                if items.is_empty()
                    && should_clear_on_empty(!self.items.is_empty(), self.prewarm_t_ms.is_some())
                {
                    self.clear_cache(Clear::Emptied);
                }
                if !items.is_empty() {
                    self.prewarm_t_ms = None;
                }
                self.items = items;
                self.max_dur_ms = max_dur_ms;
            }
            Msg::Geometry(g) => {
                if self.geom != Some(g) {
                    self.drag.geoms += 1;
                }
                self.geom = Some(g);
            }
            Msg::Run(on) => {
                if on && !self.run {
                    self.empty_posted = false;
                }
                self.run = on;
            }
            Msg::Show(on) => {
                if !on {
                    self.clear_cache(Clear::Hidden);
                }
                self.show = on;
            }
            Msg::GenScale(k) => {
                if !(k.is_finite() && k > 0.0) || self.k_hint.is_some_and(|h| same_scale(h, k)) {
                    return;
                }
                self.k_hint = Some(k);
                if self.split.on {
                    tracing::info!("dm gen scale hint: {k:.4} k_gen={:?}", self.k_gen);
                }
                if hint_regenerates(self.k_gen, k) {
                    // A larger output or picture aspect: regenerate at the
                    // new scale (the first frame or lookahead decides it).
                    self.clear_cache(Clear::HintGrew(k));
                    self.k_gen = None;
                }
            }
            // None of these changes the picture: no redraw while stopped
            // (the gap prefetch / prewarm must not commit a frame).
            Msg::Place(place) => {
                self.place = place;
                return;
            }
            Msg::DisplayHz(hz) => {
                self.hz_hint = hz;
                return;
            }
            Msg::Prefetch => return,
            Msg::Prewarm {
                items,
                cfg,
                max_dur_ms,
                start_ms,
            } => {
                if !raster_allowed(self.show) || !self.items.is_empty() || items.is_empty() {
                    return;
                }
                if glyph_style(&self.cfg) != glyph_style(&cfg) {
                    self.clear_cache(Clear::Style);
                }
                if *self.cfg != cfg {
                    self.cfg = Arc::new(cfg);
                }
                let Some(k_s) = prewarm_gen_scale(self.k_gen, self.k_hint) else {
                    return;
                };
                let start_ms = if start_ms.is_finite() {
                    start_ms.max(0.0)
                } else {
                    0.0
                };
                let (cache, in_flight) = (&self.cache, &self.in_flight);
                let pick = prewarm_candidates(
                    &items,
                    start_ms,
                    max_dur_ms,
                    |id| cache.contains_key(&id) || in_flight.contains(id),
                    PREWARM_MAX,
                );
                if pick.is_empty() {
                    return;
                }
                if self.k_gen.is_none() {
                    self.k_gen = Some(k_s);
                }
                self.prewarm_t_ms = Some(start_ms);
                self.sdf.set_now_ms(start_ms);
                for &i in &pick {
                    self.request(&items[i], k_s);
                }
                tracing::debug!(n = pick.len(), start_ms, k_s, "danmaku sdf prewarm");
                crate::open_timing::mark_with(
                    "danmaku sdf prewarm",
                    &format!("n={} start_ms={:.0}", pick.len(), start_ms),
                );
                return;
            }
        }
        self.dirty = true;
    }

    /// Wall clock for [`LateTrace`] (0 when off).
    fn late_now(&self) -> i64 {
        if self.late.on {
            glib::monotonic_time()
        } else {
            0
        }
    }

    /// Records a frame callback for the refresh estimate.
    fn note_callback(&mut self, now: i64) {
        if self.last_cb_us > 0 {
            let dt = now - self.last_cb_us;
            if dt > 0 && dt < 100_000 {
                if self.intervals.len() == INTERVALS {
                    self.intervals.pop_front();
                }
                self.intervals.push_back(dt);
            }
        }
        self.last_cb_us = now;
    }

    /// Estimated refresh interval in µs: median of recent callback
    /// intervals, else the display rate hint, else 60 Hz.
    fn interval_us(&self) -> f64 {
        if self.intervals.len() >= 3 {
            let mut v: Vec<i64> = self.intervals.iter().copied().collect();
            v.sort_unstable();
            return v[v.len() / 2] as f64;
        }
        let hz = if self.hz_hint.is_finite() && self.hz_hint > 0.0 {
            self.hz_hint
        } else {
            60.0
        };
        1e6 / hz
    }

    /// Draws / commits what the state asks for.
    fn present(&mut self) -> Result<(), String> {
        if !self.show {
            // Never committed: drop it (and never commit after the null
            // attach below).
            if let Some(p) = self.pending.take() {
                self.wl.st.busy[p.idx] = false;
            }
            if std::mem::replace(&mut self.attached, false) {
                self.wl.surface.attach(None, 0, 0);
                self.wl.surface.commit();
                self.destination = None;
                self.cb_pending = false;
                self.cb_gen += 1;
            }
            self.dirty = false;
            return Ok(());
        }
        if let Some(p) = &self.pending {
            if !p.ready || p.buffer.is_none() {
                return Ok(());
            }
            if let Some(p) = self.pending.take()
                && let Some(buffer) = p.buffer
            {
                let t0 = self.split.now();
                self.commit(p.idx, &buffer, p.dest, p.shows);
                self.split.add(Split::COMMIT, t0);
            }
        }
        if self.run {
            if !self.cb_pending {
                self.draw()?;
            }
        } else if self.dirty {
            self.draw()?;
        }
        Ok(())
    }

    /// Attaches target `idx` and commits; requests the next frame callback
    /// while running unless one is outstanding.
    fn commit(&mut self, idx: usize, buffer: &WlBuffer, dest: (i32, i32), shows: bool) {
        let surface = &self.wl.surface;
        surface.attach(Some(buffer), 0, 0);
        surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        if self.destination != Some(dest) {
            self.wl.viewport.set_destination(dest.0, dest.1);
            self.destination = Some(dest);
        }
        if self.run && !self.cb_pending {
            surface.frame(&self.wl.queue.handle(), self.cb_gen);
            self.cb_pending = true;
        }
        surface.commit();
        self.wl.st.busy[idx] = true;
        self.attached = true;
        self.split.frames += 1;
        let now = glib::monotonic_time();
        self.motion.presented(now, self.interval_us());
        self.late.committed(now, self.interval_us());
        self.stats.count_dm_paint();
        if shows && !std::mem::replace(&mut self.first_shown, true) {
            crate::open_timing::mark_with(
                "first danmaku frame",
                &format!("presentation=dm-subsurface place={}", self.place.label()),
            );
        }
    }

    /// Device pixels per PlayRes pixel of the picture `g` (the target
    /// scale `k_t`).
    fn target_scale(&self, g: &DmGeom) -> Option<f64> {
        if g.h <= 0.0 || self.cfg.play_h <= 0.0 {
            return None;
        }
        Some(g.h / self.cfg.play_h * g.scale)
    }

    /// The generation scale for target scale `k_t`; regenerates (clears
    /// the cache) when the picture outgrew the cached fields.
    fn gen_scale(&mut self, k_t: f64) -> f64 {
        let (k, changed) = next_gen_scale(self.k_gen, self.k_hint, k_t);
        if changed {
            if let Some(old) = self.k_gen {
                tracing::debug!(
                    old,
                    new = k,
                    k_t,
                    "dm compose: picture above the generation scale; regenerating"
                );
                self.clear_cache(Clear::Outgrew { k_t, new: k });
            }
            self.k_gen = Some(k);
        }
        k
    }

    /// Drops every field and forgets every request (their results are
    /// dropped, queued ones skipped).
    fn clear_cache(&mut self, why: Clear) {
        if !self.cache.is_empty() {
            self.split.clears += 1;
            if self.split.on {
                tracing::info!(
                    "dm clear: {why} cached={} k_gen={:?} k_hint={:?}",
                    self.cache.len(),
                    self.k_gen,
                    self.k_hint
                );
            }
        }
        self.prewarm_t_ms = None;
        self.seen.clear();
        self.fallback_ids.clear();
        for (_, e) in self.cache.drain() {
            free_entry(&mut self.comp, e);
        }
        let generation = self.in_flight.bump();
        self.sdf.set_generation(generation);
    }

    /// Whether `id` needs requesting in a frame at `now_us`: not cached and
    /// not in flight, or its upload failed and the retry time has come.
    fn needs_generate(&self, id: u64, now_us: i64) -> bool {
        !self.in_flight.contains(id)
            && self
                .cache
                .get(&id)
                .is_none_or(|e| e.retry_at_us.is_some_and(|t| now_us >= t))
    }

    /// Asks `dm-sdf` for `p` at `k_s`.
    fn request(&mut self, p: &Placed, k_s: f64) {
        self.split.rasters += 1;
        if self.split.on && !self.seen.insert(p.id) {
            self.split.dup_rasters += 1;
        }
        self.in_flight.insert(p.id);
        let job = SdfJob {
            generation: self.in_flight.generation(),
            bank_ver: self.emote_bank.as_ref().map_or(0, |b| b.version()),
            p: p.clone(),
            cfg: Arc::clone(&self.cfg),
            k_s,
        };
        if !self.sdf.send(job) {
            self.sdf_gone = true;
        }
    }

    /// Uploads and caches the fields `dm-sdf` returned (replacing what was
    /// cached for the id); results of a cleared cache are dropped. A failed
    /// upload caches no rectangle and asks for a retry ([`UPLOAD_RETRY_US`]).
    /// Stopped, a field of a comment live in the last frame asks for a new
    /// one. `Err` when any `dm-sdf` thread is gone (its requests would stay
    /// in flight forever).
    fn accept_fields(&mut self) -> Result<(), String> {
        if self.sdf_gone || self.sdf.exited() {
            return Err("dm-sdf exited".to_owned());
        }
        loop {
            let d = match self.sdf.rx.try_recv() {
                Ok(d) => d,
                Err(mpsc::TryRecvError::Empty) => return Ok(()),
                Err(mpsc::TryRecvError::Disconnected) => return Err("dm-sdf exited".to_owned()),
            };
            if !self.in_flight.complete(d.generation, d.id) || d.skipped {
                continue;
            }
            let mut entry = Entry {
                tex: None,
                retry_at_us: None,
                start_ms: d.start_ms,
                dur_ms: d.dur_ms,
            };
            if let Some(e) = d.entry {
                self.split.sdf_n += 1;
                self.split.sdf_ns += d.cpu_ns;
                self.split.sdf_wall_us += d.wall_us;
                self.split.sdf_wall_max_us = self.split.sdf_wall_max_us.max(d.wall_us);
                self.split.emoji_n += u32::from(e.emoji.is_some());
                let w0 = self.late_now();
                let uploaded = upload_entry(&mut self.comp, &e);
                let wall = self.late_now() - w0;
                self.split.upload_n += 1;
                self.split.upload_us += wall;
                self.late.uploaded(wall);
                match uploaded {
                    Ok(t) => entry.tex = Some(t),
                    Err(err) => {
                        self.split.upload_fail += 1;
                        tracing::debug!(error = %err, id = d.id, "dm surface: upload failed; retrying later");
                        entry.retry_at_us = Some(glib::monotonic_time() + UPLOAD_RETRY_US);
                    }
                }
            }
            if should_redraw_on_field_ready(
                self.run,
                !self.items.is_empty(),
                self.drawn_t_ms,
                d.start_ms,
                d.dur_ms,
            ) {
                self.dirty = true;
            }
            if let Some(old) = self.cache.insert(d.id, entry) {
                free_entry(&mut self.comp, old);
            }
            if d.missing_emote {
                let stale_bank = self
                    .emote_bank
                    .as_ref()
                    .is_some_and(|b| b.version() != d.bank_ver);
                if stale_bank {
                    if let Some(old) = self.cache.remove(&d.id) {
                        self.seen.remove(&d.id);
                        free_entry(&mut self.comp, old);
                    }
                    if should_redraw_on_field_ready(
                        self.run,
                        !self.items.is_empty(),
                        self.drawn_t_ms,
                        d.start_ms,
                        d.dur_ms,
                    ) {
                        self.dirty = true;
                    }
                } else {
                    self.fallback_ids.insert(d.id);
                }
            } else {
                self.fallback_ids.remove(&d.id);
            }
        }
    }

    /// One frame: places live comments for the predicted presentation time
    /// (the overlay snapshot's rules: `place()`, text box top on the device
    /// grid, x continuous), draws their fields into a free target and
    /// leaves it pending on its fence (committed at once after a CPU wait).
    /// Returns without drawing when a frame is pending, no target is free
    /// (a release wakes us) or there is no geometry.
    fn draw(&mut self) -> Result<(), String> {
        if self.pending.is_some() || !raster_allowed(self.show) {
            return Ok(());
        }
        let Some(g) = self.geom.filter(|g| {
            let (bw, bh) = g.buffer_size();
            bw > 0 && bh > 0
        }) else {
            return Ok(());
        };
        let (bw, bh) = g.buffer_size();
        let Some(idx) = (0..SLOTS).find(|&i| !self.wl.st.busy[i]) else {
            return Ok(());
        };
        let t_place = self.split.now();
        let now = glib::monotonic_time();
        self.late.draw_start_us = now;
        let draw_us = now + self.interval_us() as i64;
        let pos = self.clock.pos_at(draw_us);
        let t_ms = pos * 1000.0;
        let track_time =
            should_track_draw_time(!self.items.is_empty(), self.prewarm_t_ms.is_some());
        if track_time {
            self.drawn_t_ms = t_ms;
            self.sdf.set_now_ms(t_ms);
        }
        let items = Arc::clone(&self.items);
        let cfg = Arc::clone(&self.cfg);
        let scale = g.scale;
        let (ox, oy) = g.origin_dev();
        let (bwf, bhf) = (f64::from(bw), f64::from(bh));
        self.quads.clear();
        let mut n_live = 0usize;
        let mut missing = 0u32;
        let pic = drawable_pic(Some(g.pic()), cfg.play_w, cfg.play_h);
        // Running: the clock moves and frame callbacks keep coming.
        let running = self.run && !self.clock.paused();
        self.motion
            .begin(draw_us, pos, self.clock.rate() + self.clock.slew(), running);
        if let (Some(pic), Some(k_t)) = (pic, self.target_scale(&g)) {
            let k_s = self.gen_scale(k_t);
            for p in &items[visible_range(&items, t_ms, self.max_dur_ms)] {
                if !is_live(p, t_ms) {
                    continue;
                }
                n_live += 1;
                if self.in_flight.contains(p.id) {
                    missing += 1;
                    continue;
                }
                if self.needs_generate(p.id, now) {
                    // Not requested ahead in time (or after a style change
                    // or seek): now; drawn once it arrived.
                    self.request(p, k_s);
                    missing += 1;
                    continue;
                }
                let Some(t) = self.cache.get(&p.id).and_then(|e| e.tex.as_ref()) else {
                    continue;
                };
                let sp = dm_sdf::shade_params(p, &cfg, t.k_s, k_t);
                let f = sp.f;
                let (bx, by) = place(p, &cfg, pic, pos, t.box_w * f / scale, t.box_h * f / scale);
                // Text box in surface device pixels: x continuous (the
                // shader resamples), its top on the device grid (the
                // baseline stays put); `pic` is in surface coordinates.
                let x_box = bx * scale;
                let y_box = snap_device(by, 0.0, scale);
                let x = x_box - t.box_x * f - ox;
                let y = y_box - t.box_y * f - oy;
                let (w, h) = (f64::from(t.w) * f, f64::from(t.h) * f);
                if x + w <= 0.0 || x >= bwf || y + h <= 0.0 || y >= bhf {
                    continue;
                }
                if p.kind == Kind::Scroll {
                    self.motion.comment(p.id, x_box, false);
                }
                self.quads.push(DmQuad {
                    sdf: t.sdf,
                    emoji: t.emoji,
                    x,
                    y,
                    f,
                    spread: t.spread,
                    outline_px: sp.outline_px as f32,
                    shadow_tex: sp.shadow_tex as f32,
                    color: sp.color,
                    size: None,
                });
                // The viewer's own comment: a 1 device pixel frame just
                // outside its text box, from the solid entry on the same
                // atlas page when it has room (same draw call; else another
                // R8 page). That page keeps this live comment, so `evict`
                // below does not reset it.
                if p.own
                    && let Some(solid) = self.comp.solid_for(t.sdf)
                {
                    let text_box = (x_box - ox, y_box - oy, t.box_w * f, t.box_h * f);
                    self.quads
                        .extend(DmQuad::frame(solid, text_box, 1.0, danmaku::OWN_BORDER_RGB));
                }
            }
        }
        if track_time {
            self.evict(t_ms);
        }
        if self.drag.on {
            self.drag.frames += 1;
        }

        let t0 = self.split.add(Split::PLACE, t_place);
        let target = self.comp.target(idx, bw, bh).map_err(|e| e.to_string())?;
        let buffer = self.wl.buffer_for(idx, &target)?;
        self.comp
            .record(idx, &self.quads, dm_sdf::frame_opacity(&cfg) as f32)
            .map_err(|e| e.to_string())?;
        let t0 = self.split.add(Split::GL, t0);
        let fence = self.comp.fence().map_err(|e| e.to_string())?;
        let t0 = self.split.add(Split::FENCE, t0);
        self.late.draw_end_us = self.late_now();
        // Thread CPU of the whole frame (0 with stats off).
        self.motion.end((t0 - t_place) / 1000);
        // State changes from here on need another frame. Live comments
        // still missing their fields are in flight: stopped, their arrival
        // asks for the frame that shows them (`accept_fields`).
        if missing > 0 {
            self.split.missing += missing;
            self.split.missing_frames += 1;
        }
        let shows = !self.quads.is_empty();
        self.dirty = false;
        let dest = g.destination();
        match (fence, buffer) {
            (Some(fence), buf) => {
                self.wl.st.busy[idx] = true;
                self.pending = Some(Pending {
                    idx,
                    target_id: target.id,
                    buffer: buf,
                    fence: Some(fence),
                    dest,
                    ready: false,
                    shows,
                });
            }
            (None, Some(buf)) => {
                self.split.cpu_waits += 1;
                self.commit(idx, &buf, dest, shows);
                self.split.add(Split::COMMIT, t0);
            }
            (None, None) => {
                self.split.cpu_waits += 1;
                self.wl.st.busy[idx] = true;
                self.pending = Some(Pending {
                    idx,
                    target_id: target.id,
                    buffer: None,
                    fence: None,
                    dest,
                    ready: true,
                    shows,
                });
            }
        }
        if self.run {
            if n_live == 0 {
                if !std::mem::replace(&mut self.empty_posted, true) {
                    (self.on_event)(Event::Empty);
                }
            } else {
                self.empty_posted = false;
            }
        }
        Ok(())
    }

    /// Drops ended / seeked-away fields at video time `t_ms`.
    fn evict(&mut self, t_ms: f64) {
        for (id, e) in self
            .cache
            .extract_if(|_, e| !keep_cached(e.start_ms, e.dur_ms, t_ms, KEEP_AHEAD_MS))
        {
            self.fallback_ids.remove(&id);
            free_entry(&mut self.comp, e);
        }
    }

    /// Requests comments starting within [`LOOKAHEAD_MS`] (and live ones
    /// still lacking a field) while fewer than [`AHEAD_IN_FLIGHT`] requests
    /// are in flight. Only while danmaku is on ([`raster_allowed`]).
    fn request_ahead(&mut self) {
        if !raster_allowed(self.show)
            || self.items.is_empty()
            || self.in_flight.len() >= AHEAD_IN_FLIGHT
        {
            return;
        }
        let Some(g) = self.geom else {
            return;
        };
        if drawable_pic(Some(g.pic()), self.cfg.play_w, self.cfg.play_h).is_none() {
            return;
        }
        let Some(k_t) = self.target_scale(&g) else {
            return;
        };
        let k_s = self.gen_scale(k_t);
        // Same time base as `draw` (the predicted presentation): from `now`
        // a comment that the last frame already evicted (ended between now
        // and that frame's time) would still look live and be requested
        // again, once per comment.
        let now = glib::monotonic_time();
        let t_ms = self.clock.pos_at(now + self.interval_us() as i64) * 1000.0;
        self.sdf.set_now_ms(t_ms);
        let items = Arc::clone(&self.items);
        let (cache, in_flight) = (&self.cache, &self.in_flight);
        // Failed uploads count as known: only frames retry them.
        let pick = prefetch_candidates(
            &items,
            t_ms,
            self.max_dur_ms,
            LOOKAHEAD_MS,
            true,
            |id| cache.contains_key(&id) || in_flight.contains(id),
            AHEAD_IN_FLIGHT - in_flight.len(),
        );
        for i in pick {
            self.request(&items[i], k_s);
        }
    }

    /// Waits for socket data or a wake (`timeout_ms` −1: forever) with the
    /// multi-reader protocol. `Err` on a fatal connection error.
    fn wait(&mut self, timeout_ms: i32) -> Result<(), String> {
        // `None`: events already queued; the caller dispatches them.
        let Some(guard) = self.wl.queue.prepare_read() else {
            return Ok(());
        };
        // The fence of a pending frame, if not yet seen readable (a
        // signalled sync_file stays readable).
        let fence = self
            .pending
            .as_ref()
            .filter(|p| !p.ready)
            .and_then(|p| p.fence.as_ref())
            .map(AsRawFd::as_raw_fd);
        let mut fds = [
            libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: self.wake.0.as_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: fence.unwrap_or(-1),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        let nfds: libc::nfds_t = if fence.is_some() { 3 } else { 2 };
        // SAFETY: `nfds` valid pollfd entries on the stack.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), nfds, timeout_ms) };
        if n < 0 {
            drop(guard);
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                return Ok(());
            }
            return Err(format!("poll: {e}"));
        }
        if fds[0].revents != 0 {
            self.split.wake_fd += 1;
        }
        if fds[1].revents != 0 {
            self.split.wake_event += 1;
        }
        if fds[2].revents != 0 {
            self.split.wake_fence += 1;
            if fds[2].revents & (libc::POLLERR | libc::POLLNVAL) != 0
                && fds[2].revents & libc::POLLIN == 0
            {
                drop(guard);
                return Err("danmaku GPU fence error (POLLERR/POLLNVAL)".to_owned());
            }
            if let Some(p) = self.pending.as_mut() {
                p.ready = true;
                if self.late.on {
                    self.late.fence_us = glib::monotonic_time();
                }
            }
        }
        if n == 0 {
            self.split.wake_none += 1;
        }
        if fds[0].revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) != 0 {
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(e))
                    if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(format!("wayland read: {e}")),
            }
        } else {
            // Cancels our read so other readers are not held up.
            drop(guard);
        }
        Ok(())
    }

    /// Frees everything on this thread; returns the event callback for a
    /// last [`Event::Exited`].
    fn teardown(mut self) -> Box<dyn Fn(Event) + Send> {
        self.clear_cache(Clear::Teardown);
        if let (Some(bank), Some(id)) = (self.emote_bank.take(), self.emote_waker_id.take()) {
            bank.unregister_waker(id);
        }
        // `comp` (EGL context and targets) drops on this thread after the
        // protocol objects are gone.
        let Self {
            wl, comp, on_event, ..
        } = self;
        wl.destroy();
        drop(comp);
        tracing::debug!("dm-compose thread stopped");
        on_event
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DmPlace, ExitGuard, MAX_SDF_THREADS, PREWARM_MAX, SdfJob, SdfShared, SdfWorker, WakeFd,
        glyph_style, hint_regenerates, next_gen_scale, prewarm_candidates, prewarm_gen_scale,
        raster_allowed, same_scale, sdf_threads, should_clear_on_empty,
        should_redraw_on_field_ready, should_track_draw_time,
    };
    use danmaku::{BorderStyle, Kind, LayoutConfig, Placed};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;

    const FULL: f64 = 1440.0 / 1080.0;

    #[test]
    fn sdf_pool_leaves_a_core_and_stays_small() {
        assert_eq!(sdf_threads(None), 1);
        assert_eq!(sdf_threads(Some(1)), 1);
        assert_eq!(sdf_threads(Some(2)), 1);
        assert_eq!(sdf_threads(Some(3)), 2);
        assert_eq!(sdf_threads(Some(5)), 4);
        assert_eq!(sdf_threads(Some(32)), MAX_SDF_THREADS);
    }

    #[test]
    fn a_panicking_sdf_thread_flags_the_exit_and_wakes() {
        // One thread of the pool dying must fail `dm-compose` even though
        // the others keep the result channel connected.
        let shared = Arc::new(SdfShared {
            generation: AtomicU64::new(0),
            now_ms: AtomicU64::new(0),
            exited: AtomicBool::new(false),
        });
        let wake = Arc::new(WakeFd::new().expect("eventfd"));
        let guard = ExitGuard {
            shared: Arc::clone(&shared),
            wake: Arc::clone(&wake),
        };
        let joined = std::thread::spawn(move || {
            let _guard = guard;
            panic!("generator panicked");
        })
        .join();
        assert!(joined.is_err());
        assert!(shared.exited.load(Ordering::Acquire));
        let mut v: u64 = 0;
        // SAFETY: valid non-blocking eventfd; reads 8 bytes into a local.
        let n = unsafe {
            libc::read(
                std::os::fd::AsRawFd::as_raw_fd(&wake.0),
                (&raw mut v).cast(),
                8,
            )
        };
        assert_eq!((n, v), (8, 1));
    }

    #[test]
    fn generation_scale_survives_resizes_below_it() {
        // Decided once from the hint, kept for every smaller picture
        // (windowed, split panes, a fullscreen switch back and forth).
        let (k, changed) = next_gen_scale(None, Some(FULL), 0.4);
        assert_eq!((k, changed), (FULL, true));
        for k_t in [0.25, 0.9, FULL, FULL * 1.0005, 0.5] {
            assert_eq!(next_gen_scale(Some(k), Some(FULL), k_t), (FULL, false));
        }
        // Without a hint the first picture decides.
        assert_eq!(next_gen_scale(None, None, 0.7), (0.7, true));
    }

    #[test]
    fn generation_scale_grows_when_the_picture_outgrows_it() {
        // An output the hint did not know: regenerate at the picture.
        assert_eq!(next_gen_scale(Some(FULL), Some(FULL), 1.6), (1.6, true));
        // A larger hint wins over the picture.
        assert_eq!(next_gen_scale(None, Some(2.0), 1.6), (2.0, true));
        assert!(same_scale(FULL, FULL * (1.0 + 1e-4)));
        assert!(!same_scale(FULL, 1600.0 / 1080.0));
    }

    #[test]
    fn generation_scale_hint_regenerates_only_when_it_grows() {
        // Landscape fit crop (whole output) and keep-aspect fit alternate
        // while a splitter is dragged: one regeneration, at the larger.
        const CROP: f64 = 1600.0 / 1080.0;
        assert!(hint_regenerates(Some(FULL), CROP));
        assert!(!hint_regenerates(Some(CROP), FULL));
        assert!(!hint_regenerates(Some(CROP), CROP * (1.0 + 1e-4)));
        // Kept fields cover the smaller hint's pictures.
        assert_eq!(next_gen_scale(Some(CROP), Some(FULL), FULL), (CROP, false));
        // Not decided yet: nothing to regenerate.
        assert!(!hint_regenerates(None, CROP));
    }

    #[test]
    fn only_size_weight_and_border_are_the_glyph_style() {
        let cfg = LayoutConfig::default();
        for same in [
            LayoutConfig {
                opacity: 0.2,
                ..cfg.clone()
            },
            LayoutConfig {
                scroll_ms: 9000,
                ..cfg.clone()
            },
            LayoutConfig {
                display_area: 0.5,
                ..cfg.clone()
            },
        ] {
            assert_eq!(glyph_style(&cfg), glyph_style(&same));
        }
        for other in [
            LayoutConfig {
                bold: true,
                ..cfg.clone()
            },
            LayoutConfig {
                base_fs: 48.0,
                ..cfg.clone()
            },
            LayoutConfig {
                border: BorderStyle::Shadow,
                ..cfg.clone()
            },
        ] {
            assert_ne!(glyph_style(&cfg), glyph_style(&other));
        }
    }

    #[test]
    fn rasterizes_whenever_shown_in_either_presentation() {
        // The subsurface draws in own and GTK presentation alike: only the
        // danmaku switch gates rasterizing.
        assert!(raster_allowed(true));
        assert!(!raster_allowed(false));
    }

    #[test]
    fn new_subsurface_stacks_for_gtk_presentation() {
        // A page starts in GTK presentation, and a subsurface created
        // before any switch request must not sit above the OSD.
        assert_eq!(DmPlace::default(), DmPlace::BelowMain);
        assert_ne!(DmPlace::AboveVideo.label(), DmPlace::BelowMain.label());
    }

    fn placed(id: u64, time_ms: u32, duration_ms: u32, text: &str) -> Placed {
        Placed {
            id,
            time_ms,
            kind: Kind::Scroll,
            color: 0xffffff,
            fs: 36.0,
            text: text.into(),
            y: 100.0,
            width: 180.0,
            duration_ms,
            own: false,
            rich: None,
        }
    }

    #[test]
    fn prewarm_gen_scale_reuses_k_gen_else_hint_else_none() {
        // Reuses established k_gen without shrinking when hint is smaller.
        assert_eq!(prewarm_gen_scale(Some(FULL), Some(0.5)), Some(FULL));
        assert_eq!(prewarm_gen_scale(Some(FULL), None), Some(FULL));
        // Falls back to a valid hint when k_gen is not yet established.
        assert_eq!(prewarm_gen_scale(None, Some(FULL)), Some(FULL));
        // Missing or invalid scales skip prewarming.
        assert_eq!(prewarm_gen_scale(None, None), None);
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(prewarm_gen_scale(None, Some(bad)), None);
        }
    }

    #[test]
    fn prewarm_candidates_picks_live_then_lookahead_bounded_and_deduped() {
        // At 83_000 ms:
        // 1: ended before 83_000; 2, 3: live; 4, 5: within LOOKAHEAD_MS (1000 ms); 6: beyond.
        let items = vec![
            placed(1, 70_000, 6_000, "ended"),
            placed(2, 80_000, 6_000, "live-a"),
            placed(3, 83_000, 6_000, "live-b"),
            placed(4, 83_400, 6_000, "ahead-a"),
            placed(5, 84_000, 6_000, "ahead-b"),
            placed(6, 84_001, 6_000, "later"),
        ];
        let ids = |start_ms: f64, known: &dyn Fn(u64) -> bool, limit: usize| -> Vec<u64> {
            prewarm_candidates(&items, start_ms, 6_000, known, limit)
                .into_iter()
                .map(|i| items[i].id)
                .collect()
        };
        assert_eq!(ids(83_000.0, &|_| false, PREWARM_MAX), [2, 3, 4, 5]);
        // Known (cached / in-flight) ids are skipped.
        assert_eq!(ids(83_000.0, &|id| id == 2 || id == 4, PREWARM_MAX), [3, 5]);
        // Limit caps the burst while preserving live-first start order.
        assert_eq!(ids(83_000.0, &|_| false, 2), [2, 3]);
        assert!(ids(83_000.0, &|_| false, 0).is_empty());

        // Invalid / negative start_ms normalizes to 0 ms.
        let at_zero = vec![
            placed(10, 0, 6_000, "t0"),
            placed(11, 500, 6_000, "t500"),
            placed(12, 1_000, 6_000, "t1000"),
            placed(13, 1_500, 6_000, "t1500"),
        ];
        for start in [-500.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let got: Vec<u64> = prewarm_candidates(&at_zero, start, 6_000, |_| false, PREWARM_MAX)
                .into_iter()
                .map(|i| at_zero[i].id)
                .collect();
            assert_eq!(got, [10, 11, 12], "start={start}");
        }

        // Dense burst above PREWARM_MAX is capped at PREWARM_MAX.
        let dense: Vec<Placed> = (0..(PREWARM_MAX + 32))
            .map(|i| placed(i as u64 + 1, 200, 6_000, "dense"))
            .collect();
        let got = prewarm_candidates(&dense, 200.0, 6_000, |_| false, PREWARM_MAX);
        assert_eq!(got.len(), PREWARM_MAX);
    }

    #[test]
    fn empty_items_clears_active_items_or_pending_prewarm() {
        assert!(should_clear_on_empty(true, false));
        // Rapid part switch: previous cid was prewarming and never reached FileLoaded.
        assert!(should_clear_on_empty(false, true));
        assert!(should_clear_on_empty(true, true));
        assert!(!should_clear_on_empty(false, false));
    }

    #[test]
    fn prewarm_never_triggers_redraw_or_tracks_stale_draw_time() {
        // Stopped with empty items (prewarm window): arriving field must not schedule a draw.
        assert!(!should_redraw_on_field_ready(false, false, 500.0, 0, 6_000));
        // Stopped with active items and live field at drawn_t_ms: schedule redraw.
        assert!(should_redraw_on_field_ready(false, true, 500.0, 0, 6_000));
        // Running, no drawn frame yet, or outside live window: no redraw flag needed.
        assert!(!should_redraw_on_field_ready(true, true, 500.0, 0, 6_000));
        assert!(!should_redraw_on_field_ready(
            false,
            true,
            f64::NAN,
            0,
            6_000
        ));
        assert!(!should_redraw_on_field_ready(
            false, true, 6_000.0, 0, 6_000
        ));

        // Empty clear frame during active prewarm must not overwrite now_ms or evict.
        assert!(!should_track_draw_time(false, true));
        // Normal active items or idle empty frames track time normally.
        assert!(should_track_draw_time(true, true));
        assert!(should_track_draw_time(true, false));
        assert!(should_track_draw_time(false, false));
    }

    #[test]
    fn sdf_worker_prewarms_at_zero_and_resume_and_cancels_stale_generation() {
        let wake = Arc::new(WakeFd::new().expect("eventfd"));
        let worker = SdfWorker::spawn(Arc::clone(&wake), false, None).expect("spawn sdf worker");
        let cfg = Arc::new(LayoutConfig::default());

        // 1. Prewarm at 0 ms.
        worker.set_now_ms(0.0);
        assert!(worker.send(SdfJob {
            generation: 0,
            bank_ver: 0,
            p: placed(1, 500, 6_000, "prewarm 0ms"),
            cfg: Arc::clone(&cfg),
            k_s: 1.0,
        }));
        let d0 = worker
            .rx
            .recv_timeout(Duration::from_secs(5))
            .expect("0ms prewarm result");
        assert_eq!((d0.generation, d0.id, d0.skipped), (0, 1, false));
        let e0 = d0.entry.expect("generated sdf entry at 0ms");
        assert!(e0.w > 0 && e0.h > 0);

        // 2. Prewarm at a non-zero resume position (83 s).
        worker.set_now_ms(83_000.0);
        assert!(worker.send(SdfJob {
            generation: 0,
            bank_ver: 0,
            p: placed(2, 83_500, 6_000, "prewarm 83s"),
            cfg: Arc::clone(&cfg),
            k_s: 1.0,
        }));
        let d1 = worker
            .rx
            .recv_timeout(Duration::from_secs(5))
            .expect("resume prewarm result");
        assert_eq!((d1.generation, d1.id, d1.skipped), (0, 2, false));
        let e1 = d1.entry.expect("generated sdf entry at resume pos");
        assert!(e1.w > 0 && e1.h > 0);

        // 3. Generation bump drops stale jobs without blocking the new generation.
        worker.set_generation(2);
        assert!(worker.send(SdfJob {
            generation: 1,
            bank_ver: 0,
            p: placed(3, 83_550, 6_000, "stale gen"),
            cfg: Arc::clone(&cfg),
            k_s: 1.0,
        }));
        assert!(worker.send(SdfJob {
            generation: 2,
            bank_ver: 0,
            p: placed(4, 83_600, 6_000, "current gen"),
            cfg,
            k_s: 1.0,
        }));
        let d2 = worker
            .rx
            .recv_timeout(Duration::from_secs(5))
            .expect("current generation result");
        assert_eq!((d2.generation, d2.id, d2.skipped), (2, 4, false));
        assert!(d2.entry.is_some());
        assert!(!worker.exited());
    }
}
