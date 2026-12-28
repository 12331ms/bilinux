//! Render thread for video path 2 (own dmabuf + compositor offload).
//!
//! The thread owns an off-screen EGL context, mpv's render context and a
//! small pool of dmabuf-backed render targets ("slots"). Everything GL lives
//! and dies on this thread; the mpv render context is created, used and
//! freed here.
//!
//! ```text
//! mpv thread     update callback ─► set `update`, notify condvar (nothing else)
//! render thread  needs_frame()? ─false─► wait again
//!                └true─► sink.new_frame()
//!                        take a free slot (wait for a release if none; an
//!                        in-use buffer is never overwritten)
//!                        render(slot.fbo, w, h, flip_y=false, block_for_target=true)
//!                        EGL fence + eglClientWaitSync (never glFinish)
//!                        sink.deliver(Frame)
//! consumer       keeps the Frame (or its FrameRelease) while the buffer is
//!                in use; dropping it returns the slot
//! ```
//!
//! Resizing: [`RenderThread::resize`] sets the target size and requests one
//! redraw (the current frame is rendered again, also while paused). Slots
//! with the old size that are free are destroyed right away; slots still held
//! by the consumer are marked stale, never written again, and destroyed as
//! soon as their [`FrameRelease`] drops (which wakes the thread). Their fds
//! stay valid for the consumer through the `Arc` inside [`FrameRelease`].
//!
//! Shutdown never waits for the consumer: dropping [`RenderThread`] stops the
//! loop even while it waits for a free slot, frees mpv's render context, the
//! GL objects and the EGL context on the thread, and joins it. Releases that
//! arrive afterwards only clear a bit in the shared state.

use std::ffi::c_void;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;

use crate::dmabuf::DmabufSlot;
use crate::egl::{self, EglContext};
use crate::gl::{self, Gl};
use crate::{Error, Player, Result, VideoRenderer};

/// Maximum number of slots (they are tracked in a `u32` bitmask).
const MAX_SLOTS: usize = 32;

/// Receives frames on the render thread. Implementations must only hand off
/// (e.g. store the frame and wake the UI thread); blocking here stalls video.
pub trait FrameSink: Send + 'static {
    /// mpv announced a new video frame (`MPV_RENDER_UPDATE_FRAME`), before it
    /// is rendered.
    fn new_frame(&mut self) {}

    /// First slot allocation error since the last successful render.
    fn slot_error(&self, _err: String) {}

    /// A rendered frame whose GPU work has completed. Dropping it (or the
    /// [`FrameRelease`] taken from it) returns the slot to the pool.
    fn deliver(&mut self, frame: Frame);
}

/// Options for [`RenderThread::spawn`].
#[derive(Debug, Clone)]
pub struct RenderThreadOptions {
    /// Number of render targets: one on screen, one committed, one being
    /// drawn, plus one spare. Clamped to `2..=32`.
    pub slots: usize,
    /// Initial buffer size in pixels; `None` renders nothing until
    /// [`RenderThread::resize`] is called.
    pub size: Option<(u32, u32)>,
    /// DRM render node to prefer when no device has `EGL_NV_device_cuda`.
    pub preferred_render_node: Option<String>,
}

impl Default for RenderThreadOptions {
    fn default() -> Self {
        Self {
            slots: 4,
            size: None,
            preferred_render_node: None,
        }
    }
}

/// A `struct wl_display*` that may be handed to the render thread (libwayland
/// display objects are thread-safe).
#[derive(Debug, Clone, Copy)]
pub struct WlDisplay(NonNull<c_void>);

// SAFETY: see the type docs; the pointer is only passed on to mpv.
unsafe impl Send for WlDisplay {}

impl WlDisplay {
    /// # Safety
    /// `ptr` must be a `struct wl_display*` that outlives the render thread.
    pub unsafe fn new(ptr: NonNull<c_void>) -> Self {
        Self(ptr)
    }
}

/// One rendered frame: a single-plane dmabuf, complete on the GPU.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// DRM fourcc, already the opaque variant (`XB24` on NVIDIA).
    pub fourcc: u32,
    pub modifier: u64,
    pub stride: u32,
    pub offset: u32,
    release: FrameRelease,
}

impl Frame {
    /// The dmabuf fd; valid while this frame or its [`FrameRelease`] lives.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.release.fd.as_fd()
    }

    /// Splits off the token that keeps the buffer reserved (and its fd open).
    pub fn into_release(self) -> FrameRelease {
        self.release
    }
}

/// Keeps one slot reserved for the consumer. `Send`; dropping it (on any
/// thread) returns the slot to the render thread.
pub struct FrameRelease {
    slot: usize,
    buffer_id: u64,
    fd: Arc<OwnedFd>,
    shared: Arc<Shared>,
}

impl FrameRelease {
    /// The dmabuf fd; valid while this token lives.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    /// Index of the slot this buffer lives in (`0..slots`).
    pub fn slot(&self) -> usize {
        self.slot
    }

    /// Unique id of the underlying allocation: changes when the slot is
    /// reallocated (resize), never reused within the process. Lets a
    /// consumer key per-buffer objects (e.g. a `wl_buffer`) safely.
    pub fn buffer_id(&self) -> u64 {
        self.buffer_id
    }
}

impl Drop for FrameRelease {
    fn drop(&mut self) {
        let mut st = self.shared.lock();
        st.in_use &= !(1u32 << self.slot);
        drop(st);
        self.shared.cond.notify_one();
    }
}

#[derive(Default)]
struct State {
    /// mpv's update callback fired since the last `needs_frame()`.
    update: bool,
    /// Render the current frame once even without a new one (resize).
    redraw: bool,
    shutdown: bool,
    size: Option<(u32, u32)>,
    /// Bit i set = slot i is held by the consumer or being rendered.
    in_use: u32,
    /// Bit i set = slot i has an outdated size and is destroyed once free.
    stale: u32,
    /// Bit i set = slot i must be destroyed and reallocated before next write
    /// (e.g. after the own Wayland subsurface was torn down while mapped).
    retire: u32,
}

impl State {
    /// Stale slots that are no longer in use: ready to be destroyed.
    fn reclaimable(&self) -> u32 {
        self.stale & !self.in_use
    }

    /// Reserves the lowest free slot among the first `n`. A reserved slot is
    /// rendered into next, so it is no longer stale (the caller re-creates
    /// it at the current size).
    fn reserve(&mut self, n: usize) -> Option<usize> {
        let all = if n >= 32 { u32::MAX } else { (1u32 << n) - 1 };
        let free = !self.in_use & all;
        if free == 0 {
            return None;
        }
        let idx = free.trailing_zeros() as usize;
        self.in_use |= 1 << idx;
        self.stale &= !(1 << idx);
        Some(idx)
    }

    /// The target size changed. `allocated` holds the size of each existing
    /// slot (`None` = no buffer). Slots of another size that are in use
    /// become stale; the returned mask lists those that are free and may be
    /// destroyed immediately.
    fn retarget(&mut self, allocated: &[Option<(u32, u32)>], size: (u32, u32)) -> u32 {
        let mut outdated = 0u32;
        for (i, s) in allocated.iter().enumerate().take(MAX_SLOTS) {
            if s.is_some_and(|s| s != size) {
                outdated |= 1 << i;
            }
        }
        self.stale |= outdated & self.in_use;
        outdated & !self.in_use
    }

    fn should_wake(&self) -> bool {
        self.update || self.redraw || self.shutdown || self.reclaimable() != 0
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    cond: Condvar,
}

impl Shared {
    /// Poisoning only means another thread panicked while holding the lock;
    /// the flags inside are still meaningful, so keep going.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn update(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.lock());
        self.cond.notify_one();
    }
}

/// Handle to the render thread. Dropping it stops playback (mpv `stop`; video
/// cannot continue without the render context anyway), stops the thread and
/// joins it; frames already delivered stay valid (their fds are reference
/// counted).
pub struct RenderThread {
    shared: Arc<Shared>,
    player: Arc<Player>,
    handle: Option<JoinHandle<()>>,
    description: String,
    format: (u32, u64),
}

impl RenderThread {
    /// Starts the thread, creates the EGL context and mpv's render context
    /// on it, and returns once both exist (so `loadfile` may follow). Pass
    /// `wl_display` for `hwdec=vaapi`.
    pub fn spawn(
        player: &Arc<Player>,
        opts: RenderThreadOptions,
        wl_display: Option<WlDisplay>,
        sink: impl FrameSink,
    ) -> Result<Self> {
        let shared = Arc::new(Shared::default());
        shared.lock().size = opts.size.filter(|&(w, h)| w > 0 && h > 0);
        let (tx, rx) = sync_channel::<Result<(String, (u32, u64))>>(1);
        let thread_shared = Arc::clone(&shared);
        let thread_player = Arc::clone(player);
        let handle = std::thread::Builder::new()
            .name("player-render".to_owned())
            .spawn(move || {
                let mut sink = sink;
                let mut ctx = match Context::new(&thread_player, &opts, wl_display, &thread_shared)
                {
                    Ok(ctx) => ctx,
                    Err(e) => {
                        // The receiver only disappears if spawn() itself is gone.
                        let _ = tx.send(Err(e));
                        return;
                    }
                };
                let _ = tx.send(Ok((ctx.description.clone(), ctx.format)));
                drop(tx);
                ctx.run(&thread_shared, &mut sink);
                tracing::debug!("video render loop left");
                ctx.teardown();
            })
            .map_err(|_| Error::RenderThread("cannot spawn thread"))?;
        let (description, format) = match rx.recv() {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                let _ = handle.join(); // already finished
                return Err(e);
            }
            Err(_) => {
                let _ = handle.join(); // panicked during setup
                return Err(Error::RenderThread("render thread died during setup"));
            }
        };
        tracing::info!(
            context = %description,
            fourcc = %fourcc_str(format.0),
            modifier = format_args!("{:#x}", format.1),
            "video render thread started"
        );
        Ok(Self {
            shared,
            player: Arc::clone(player),
            handle: Some(handle),
            description,
            format,
        })
    }

    /// EGL device / GL renderer in use, for logs.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// `(fourcc, modifier)` of a test buffer exported during startup, i.e.
    /// what frames will (very likely) carry; lets the consumer check that it
    /// can import them before relying on this path.
    pub fn format(&self) -> (u32, u64) {
        self.format
    }

    /// Sets the buffer size in pixels; if it changed, the current frame is
    /// rendered once more at the new size (also while paused).
    pub fn resize(&self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.shared.update(|st| {
            if st.size != Some((width, height)) {
                st.size = Some((width, height));
                st.redraw = true;
            }
        });
    }

    /// Renders the current frame once more at the last size (also while
    /// paused). No-op until [`resize`] has set a size.
    pub fn request_redraw(&self) {
        self.shared.update(|st| {
            if st.size.is_some() {
                st.redraw = true;
            }
        });
    }

    /// Marks every slot to be destroyed and reallocated before the render
    /// thread writes to it again (used when tearing down a Wayland subsurface
    /// whose compositor may still be reading the previous buffers).
    pub fn retire_slots(&self) {
        self.shared.update(|st| {
            st.retire = u32::MAX;
        });
    }

    /// Stops playback (mpv `stop`) and waits, bounded, until mpv has torn
    /// down its video output, while the render thread keeps consuming
    /// frames.
    ///
    /// Freeing the render context with video active disables video anyway,
    /// but then mpv's VO thread first waits up to 200 ms in `flip_page` for
    /// a queued frame that nobody renders anymore ("mpv_render_context_render()
    /// not being called or stuck"). Measured with nvdec: ~315 ms to join
    /// without this, ~20 ms + ~80 ms with it.
    fn stop_video(&self) {
        let configured = || self.player.get::<bool>("vo-configured").unwrap_or(false);
        if !configured() {
            return;
        }
        if let Err(e) = self.player.command("stop", &[]) {
            tracing::debug!(error = %e, "cannot stop playback before render shutdown");
            return;
        }
        let deadline = std::time::Instant::now() + STOP_VIDEO_TIMEOUT;
        while configured() {
            if std::time::Instant::now() >= deadline {
                tracing::debug!("video output still configured; freeing render context anyway");
                return;
            }
            // Shutdown only, never per frame.
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}

/// Upper bound for [`RenderThread::stop_video`].
const STOP_VIDEO_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

impl Drop for RenderThread {
    /// Stops playback (see [`RenderThread::stop_video`]), then the thread:
    /// mpv's render context, the buffers and the EGL context are freed
    /// there, in that order, and the thread is joined. Never waits for the
    /// consumer to release buffers.
    fn drop(&mut self) {
        let started = std::time::Instant::now();
        self.stop_video();
        self.shared.lock().shutdown = true;
        self.shared.cond.notify_all();
        if let Some(handle) = self.handle.take() {
            if handle.join().is_err() {
                tracing::error!("video render thread panicked");
            }
            // info, like "started": this is the acceptance anchor proving the
            // thread really stopped (once per player release, never per frame).
            tracing::info!(
                ms = started.elapsed().as_secs_f64() * 1e3,
                "video render thread joined"
            );
        }
    }
}

/// Size of the test buffer exported during startup when no size is known.
const PROBE_SIZE: (u32, u32) = (1920, 1080);

#[derive(Default)]
struct SlotFailures {
    reported: bool,
}

impl SlotFailures {
    fn report(&mut self, sink: &impl FrameSink, error: &impl std::fmt::Display, w: u32, h: u32) {
        if !std::mem::replace(&mut self.reported, true) {
            tracing::error!(error = %error, width = w, height = h, "cannot create video buffer");
            sink.slot_error(error.to_string());
        }
    }

    fn rendered(&mut self) {
        self.reported = false;
    }
}

/// Everything owned by the render thread. Field drop order is irrelevant:
/// `teardown` destroys things explicitly in the required order.
struct Context {
    renderer: Option<VideoRenderer>,
    slots: Vec<Option<DmabufSlot>>,
    /// Size the slots are being (re)created at; `None` before the first.
    target: Option<(u32, u32)>,
    gl: Gl,
    egl: EglContext,
    description: String,
    /// `(fourcc, modifier)` of the startup test export.
    format: (u32, u64),
    fence_warned: bool,
    slot_failures: SlotFailures,
    render_errors: u64,
}

impl Context {
    fn new(
        player: &Arc<Player>,
        opts: &RenderThreadOptions,
        wl_display: Option<WlDisplay>,
        shared: &Arc<Shared>,
    ) -> Result<Self> {
        let egl = EglContext::new(opts.preferred_render_node.as_deref())?;
        if !egl.is_nv_cuda()
            && player.get::<String>("hwdec").ok().as_deref() == Some(crate::DEFAULT_HWDEC)
            && let Err(e) = player.set_hwdec("vaapi,nvdec")
        {
            tracing::debug!(error = %e, "cannot switch default hwdec to vaapi,nvdec");
        }
        let gl = Gl::load()?;
        let description = format!(
            "{} GL_RENDERER={:?} GL_VERSION={:?}",
            egl.description(),
            gl.string(gl::RENDERER),
            gl.string(gl::VERSION)
        );
        tracing::debug!(vendor = %gl.string(gl::VENDOR), "render thread GL context");
        // Fail here, where the caller can still pick another video path,
        // rather than at the first frame: allocate and export one buffer.
        let (pw, ph) = opts
            .size
            .filter(|&(w, h)| w > 0 && h > 0)
            .unwrap_or(PROBE_SIZE);
        let probe = DmabufSlot::new(&egl, &gl, pw, ph)?;
        let format = (probe.fourcc, probe.modifier);
        probe.destroy(&egl, &gl);
        // SAFETY: the EGL context is current on this thread and stays current
        // for the renderer's whole life (it is dropped in `teardown`, before
        // the context). The wl_display outlives the thread (WlDisplay::new).
        let mut renderer =
            unsafe { VideoRenderer::new(player, egl::get_proc_address, wl_display.map(|d| d.0)) }?;
        let cb_shared = Arc::clone(shared);
        renderer.set_update_callback(move || cb_shared.update(|st| st.update = true));
        let n = opts.slots.clamp(2, MAX_SLOTS);
        Ok(Self {
            renderer: Some(renderer),
            slots: (0..n).map(|_| None).collect(),
            target: None,
            gl,
            egl,
            description,
            format,
            fence_warned: false,
            slot_failures: SlotFailures::default(),
            render_errors: 0,
        })
    }

    fn run(&mut self, shared: &Arc<Shared>, sink: &mut impl FrameSink) {
        let Some(renderer) = self.renderer.take() else {
            return;
        };
        loop {
            let (update, redraw, size, reclaim) = {
                let mut st = shared.lock();
                while !st.should_wake() {
                    st = shared.cond.wait(st).unwrap_or_else(|p| p.into_inner());
                }
                if st.shutdown {
                    break;
                }
                let reclaim = st.reclaimable();
                st.stale &= !reclaim;
                let r = (st.update, st.redraw, st.size, reclaim);
                // resize() sets the size together with `redraw`, so clearing
                // it here never loses a redraw.
                st.update = false;
                st.redraw = false;
                r
            };
            // Released stale slots: free and only reachable from this thread.
            self.destroy_slots(reclaim);
            if let Some(size) = size
                && self.target != Some(size)
            {
                self.retarget(shared, size);
            }
            // needs_frame() must follow every update callback.
            let new_frame = update && renderer.needs_frame();
            if new_frame {
                sink.new_frame();
            }
            if !(new_frame || redraw) {
                continue;
            }
            // Without a size there is nothing to draw into; the first
            // resize() requests a redraw.
            let Some((w, h)) = size else { continue };
            let Some(idx) = acquire_slot(shared, self.slots.len()) else {
                break; // shutdown while waiting
            };
            let force_realloc = {
                let mut st = shared.lock();
                let bit = 1u32 << idx;
                let retired = st.retire & bit != 0;
                st.retire &= !bit;
                retired
            };
            let release = |shared: &Arc<Shared>| {
                shared.update(|st| st.in_use &= !(1u32 << idx));
            };
            if let Err(e) = self.ensure_slot(idx, w, h, force_realloc) {
                self.slot_failures.report(sink, &e, w, h);
                release(shared);
                continue;
            }
            let Some(slot) = self.slots[idx].as_ref() else {
                release(shared);
                continue;
            };
            // Paced by mpv only on regular playback frames (`new_frame && !redraw`).
            // Explicit redraws (resize, presentation handoff) render immediately
            // without waiting for the next video frame's presentation time.
            // The dmabuf's first row is the image top: no flip.
            let block_for_target = block_for_target_time(new_frame, redraw);
            if let Err(e) =
                renderer.render(slot.fbo as i32, w as i32, h as i32, false, block_for_target)
            {
                self.render_errors += 1;
                if self.render_errors == 1 {
                    tracing::warn!(error = %e, "mpv render failed (further failures at debug)");
                } else {
                    tracing::debug!(error = %e, count = self.render_errors, "mpv render failed");
                }
                release(shared);
                continue;
            }
            if let Err(e) = self.egl.fence_wait() {
                // Correct but costly fallback; should never happen.
                if !std::mem::replace(&mut self.fence_warned, true) {
                    tracing::warn!(error = %e, "EGL fence failed; falling back to glFinish");
                }
                // SAFETY: the context is current on this thread.
                unsafe { (self.gl.finish)() };
            }
            tracing::trace!(slot = idx, "video frame rendered");
            self.slot_failures.rendered();
            sink.deliver(Frame {
                width: slot.width,
                height: slot.height,
                fourcc: slot.fourcc,
                modifier: slot.modifier,
                stride: slot.stride,
                offset: slot.offset,
                release: FrameRelease {
                    slot: idx,
                    buffer_id: slot.id,
                    fd: Arc::clone(&slot.fd),
                    shared: Arc::clone(shared),
                },
            });
        }
        // Back in place so teardown frees it with the context current.
        self.renderer = Some(renderer);
    }

    /// The target size changed: destroy free slots of the old size now, mark
    /// those the consumer still holds as stale (destroyed once released).
    fn retarget(&mut self, shared: &Shared, size: (u32, u32)) {
        self.target = Some(size);
        let allocated: Vec<Option<(u32, u32)>> = self
            .slots
            .iter()
            .map(|s| s.as_ref().map(|s| (s.width, s.height)))
            .collect();
        let free_now = shared.lock().retarget(&allocated, size);
        tracing::debug!(
            width = size.0,
            height = size.1,
            freed = free_now.count_ones(),
            "video buffer size changed"
        );
        self.destroy_slots(free_now);
    }

    /// Destroys the slots in `mask`. They must not be in use.
    fn destroy_slots(&mut self, mask: u32) {
        if mask == 0 {
            return;
        }
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if mask & (1 << i) != 0
                && let Some(old) = slot.take()
            {
                tracing::debug!(
                    slot = i,
                    width = old.width,
                    height = old.height,
                    "video buffer freed"
                );
                old.destroy(&self.egl, &self.gl);
            }
        }
    }

    /// Makes slot `idx` (reserved by the caller) match `w`x`h`. When
    /// `force_realloc` is true, destroys and reallocates the slot even if the
    /// size matches so a retired dmabuf is never overwritten.
    fn ensure_slot(&mut self, idx: usize, w: u32, h: u32, force_realloc: bool) -> Result<()> {
        if !force_realloc
            && let Some(slot) = &self.slots[idx]
            && slot.width == w
            && slot.height == h
        {
            return Ok(());
        }
        if let Some(old) = self.slots[idx].take() {
            old.destroy(&self.egl, &self.gl);
        }
        let slot = DmabufSlot::new(&self.egl, &self.gl, w, h)?;
        tracing::debug!(
            slot = idx,
            width = w,
            height = h,
            fourcc = %fourcc_str(slot.fourcc),
            modifier = format_args!("{:#x}", slot.modifier),
            stride = slot.stride,
            "video buffer created"
        );
        self.slots[idx] = Some(slot);
        Ok(())
    }

    /// Order: mpv render context, then GL objects, then (on drop) EGL.
    ///
    /// Slots the consumer still holds are destroyed too: it only holds the
    /// dmabuf fd (kept open by the `Arc` in its [`FrameRelease`]), never GL
    /// names, and the dmabuf memory lives on while any fd references it.
    fn teardown(mut self) {
        let t0 = std::time::Instant::now();
        drop(self.renderer.take());
        let t1 = std::time::Instant::now();
        for slot in self.slots.drain(..).flatten() {
            slot.destroy(&self.egl, &self.gl);
        }
        drop(self.egl);
        let ms = |a: std::time::Instant, b: std::time::Instant| (b - a).as_secs_f64() * 1e3;
        tracing::debug!(
            render_context_ms = ms(t0, t1),
            buffers_egl_ms = ms(t1, std::time::Instant::now()),
            "video render thread stopped"
        );
    }
}

/// Reserves a free slot, waiting for a release if all are in use. `None` on
/// shutdown, also while waiting (a consumer that never releases its buffers
/// cannot block shutdown).
fn acquire_slot(shared: &Shared, n: usize) -> Option<usize> {
    let mut st = shared.lock();
    let mut waited = false;
    loop {
        if st.shutdown {
            return None;
        }
        if let Some(idx) = st.reserve(n) {
            return Some(idx);
        }
        if !waited {
            waited = true;
            tracing::trace!("all video buffers in use; waiting for a release");
        }
        st = shared.cond.wait(st).unwrap_or_else(|p| p.into_inner());
    }
}

/// Whether `mpv_render_context_render` should block until the frame's target
/// presentation time (`MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME`).
///
/// Regular mpv-driven frames (`new_frame && !redraw`) stay paced by mpv;
/// explicit redraws (presentation switch, resize) render the current frame
/// immediately instead of waiting for the next video frame interval.
fn block_for_target_time(new_frame: bool, redraw: bool) -> bool {
    new_frame && !redraw
}

fn fourcc_str(code: u32) -> String {
    code.to_le_bytes()
        .iter()
        .map(|&b| if b.is_ascii_graphic() { b as char } else { '?' })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_error_is_optional_for_frame_consumers() {
        struct Sink;
        impl FrameSink for Sink {
            fn deliver(&mut self, _: Frame) {
                unreachable!()
            }
        }
        Sink.slot_error("no buffer".into());
    }

    #[test]
    fn slot_error_is_reported_once_until_a_clean_render_even_across_resizes() {
        #[derive(Default)]
        struct Sink(Mutex<Vec<String>>);
        impl FrameSink for Sink {
            fn deliver(&mut self, _: Frame) {
                unreachable!()
            }

            fn slot_error(&self, err: String) {
                self.0.lock().unwrap().push(err);
            }
        }
        let sink = Sink::default();
        let mut failures = SlotFailures::default();
        failures.report(&sink, &"first", 640, 480);
        failures.report(&sink, &"same size", 640, 480);
        failures.report(&sink, &"resize", 800, 600);
        failures.rendered();
        failures.report(&sink, &"new streak", 800, 600);
        assert_eq!(sink.0.into_inner().unwrap(), ["first", "new streak"]);
    }

    #[test]
    fn block_for_target_time_skips_wait_on_redraw() {
        assert!(block_for_target_time(true, false));
        assert!(!block_for_target_time(false, true));
        assert!(!block_for_target_time(true, true));
        assert!(!block_for_target_time(false, false));
    }

    #[test]
    fn reserve_takes_lowest_free_and_clears_stale() {
        let mut st = State::default();
        assert_eq!(st.reserve(4), Some(0));
        assert_eq!(st.reserve(4), Some(1));
        st.stale = 0b0100;
        assert_eq!(st.reserve(4), Some(2));
        assert_eq!(st.stale, 0, "a reserved slot is re-created, not stale");
        assert_eq!(st.reserve(4), Some(3));
        assert_eq!(st.reserve(4), None, "all four in use");
        st.in_use &= !0b0010;
        assert_eq!(st.reserve(4), Some(1));
    }

    #[test]
    fn reserve_handles_32_slots() {
        let mut st = State::default();
        for i in 0..32 {
            assert_eq!(st.reserve(32), Some(i));
        }
        assert_eq!(st.reserve(32), None);
    }

    #[test]
    fn retarget_frees_idle_and_marks_held_buffers() {
        let old = Some((100, 50));
        let new = (200, 100);
        let mut st = State {
            in_use: 0b0011, // slots 0, 1 held by the consumer
            ..Default::default()
        };
        // slot 2: old size, free; slot 3: already new size; slot 4: empty
        let allocated = [old, old, old, Some(new), None];
        let free_now = st.retarget(&allocated, new);
        assert_eq!(free_now, 0b0100, "only the idle old-size slot goes now");
        assert_eq!(st.stale, 0b0011, "held old-size slots are never reused");
        assert_eq!(st.reclaimable(), 0);
        assert!(!st.should_wake());

        // The consumer releases slot 1: the render thread must wake for it.
        st.in_use &= !0b0010;
        assert_eq!(st.reclaimable(), 0b0010);
        assert!(st.should_wake());
    }

    #[test]
    fn stale_slot_is_not_handed_out_while_held() {
        let mut st = State {
            in_use: 0b1111,
            stale: 0b0001,
            ..Default::default()
        };
        assert_eq!(st.reserve(4), None);
        st.in_use &= !0b1000; // a current-size slot comes back
        assert_eq!(st.reserve(4), Some(3));
        assert_eq!(st.stale, 0b0001, "slot 0 is still held and stale");
    }

    #[test]
    fn shutdown_wakes_and_aborts_acquire() {
        let shared = Arc::new(Shared::default());
        shared.lock().in_use = 0b11; // consumer holds both buffers forever
        let waiter = {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || acquire_slot(&shared, 2))
        };
        std::thread::sleep(std::time::Duration::from_millis(20));
        shared.lock().shutdown = true;
        shared.cond.notify_all();
        assert_eq!(waiter.join().expect("no panic"), None);
    }

    #[test]
    fn release_wakes_acquire() {
        let shared = Arc::new(Shared::default());
        shared.lock().in_use = 0b11;
        let waiter = {
            let shared = Arc::clone(&shared);
            std::thread::spawn(move || acquire_slot(&shared, 2))
        };
        std::thread::sleep(std::time::Duration::from_millis(20));
        shared.update(|st| st.in_use &= !0b10);
        assert_eq!(waiter.join().expect("no panic"), Some(1));
    }
}
