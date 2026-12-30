//! The video's own `wl_subsurface` (default `--video-path surface`): mpv
//! frames bypass GTK and are attached to a desync subsurface of GTK's
//! toplevel `wl_surface` that this module manages, so neither GTK nor the
//! compositor handles a new buffer per frame (one fixed `wl_buffer` per
//! render-thread slot).
//!
//! ```text
//! toplevel wl_surface (GTK)
//!  └─ video subsurface: dmabuf wl_buffer (XB24, opaque), viewport = the
//!     aligned offload geometry (picture rect, or aligned cell when
//!     `cover_letterbox` is active)
//!      └─ danmaku subsurface (crate::widgets::dm_surface)
//! ```
//!
//! The subsurface is placed above the main surface (so the compositor can
//! cull what it covers) with an empty input region (pointer and touch still
//! reach GTK). Anything GTK draws over the video is therefore hidden while a
//! buffer is attached: `VideoView` switches to GTK presentation (and
//! attaches null here) whenever GTK content covers the video
//! (`crate::presentation`).
//!
//! Buffers: one `wl_buffer` per render-thread slot, created on the slot's
//! first frame (`zwp_linux_buffer_params_v1.create`) and reused. A
//! slot the render thread reallocated (new [`FrameRelease::buffer_id`]) gets
//! a new one and the old one is destroyed (it was released before the slot
//! could be reused). The [`FrameRelease`] of an attached buffer is kept until
//! the compositor sends `wl_buffer.release`.
//!
//! Events: our own [`EventQueue`] on GTK's connection, dispatched from a
//! glib fd watch on the connection fd (`prepare_read` → `read` →
//! `dispatch_pending`; GTK's own source reads in its `check` phase, so there
//! is never a second pending reader on this thread; the `dm-compose` thread
//! can be one, so `read` only after a zero-timeout poll says the socket has
//! data), after every GTK paint (WSI reads there bypass the poll) and before
//! every attach. No timers. The video is attached and committed only when
//! the mailbox hands over a new mpv frame (frame-pacing hard rule 1).
//!
//! Subsurface position and stacking are state of the parent: they apply on
//! GTK's next commit of the toplevel, which the caller triggers with one
//! `queue_draw` per geometry change.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::Arc;

use gdk4_wayland::prelude::*;
use gtk4::{gdk, glib};
use player::{Frame, FrameRelease};
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_compositor::WlCompositor,
    wl_region::WlRegion,
    wl_registry::WlRegistry,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop};
use wayland_client::{event_created_child, globals::BindError};
use wayland_protocols::wp::linux_dmabuf::zv1::client::{
    zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
    zwp_linux_dmabuf_feedback_v1::{self, ZwpLinuxDmabufFeedbackV1},
    zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};

/// `DRM_FORMAT_MOD_INVALID` (implicit modifier accepted by legacy compositors).
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
/// Upper bound on reading a compositor's dmabuf format table fd (4 MiB).
const MAX_FORMAT_TABLE_BYTES: usize = 4 * 1024 * 1024;

/// Cached compositor dmabuf capabilities collected once per display.
#[derive(Debug, Clone)]
pub(crate) struct ProbeInfo {
    formats: HashSet<(u32, u64)>,
    format_only: HashSet<u32>,
    dmabuf_version: u32,
    preferred_render_node: Option<String>,
}

impl ProbeInfo {
    pub(crate) fn supports_dmabuf(&self, fourcc: u32, modifier: u64) -> bool {
        if self.dmabuf_version >= 3 && !self.formats.is_empty() {
            self.formats.contains(&(fourcc, modifier))
                || (modifier == 0 && self.formats.contains(&(fourcc, DRM_FORMAT_MOD_INVALID)))
        } else {
            self.format_only.contains(&fourcc)
        }
    }

    pub(crate) fn preferred_render_node(&self) -> Option<&str> {
        self.preferred_render_node.as_deref()
    }
}

/// Parses a `zwp_linux_dmabuf_feedback_v1.format_table` payload into
/// `(fourcc, modifier)` pairs (16 bytes per entry: `u32 fourcc, u32 pad, u64 modifier`).
fn parse_format_table(bytes: &[u8]) -> Vec<(u32, u64)> {
    let (chunks, _) = bytes.as_chunks::<16>();
    let mut out = Vec::with_capacity(chunks.len());
    for chunk in chunks {
        let fourcc = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let modifier = u64::from_ne_bytes([
            chunk[8], chunk[9], chunk[10], chunk[11], chunk[12], chunk[13], chunk[14], chunk[15],
        ]);
        out.push((fourcc, modifier));
    }
    out
}

/// Applies `zwp_linux_dmabuf_feedback_v1.tranche_formats` `u16` indices onto `out`.
fn collect_tranche_formats(table: &[(u32, u64)], indices: &[u8], out: &mut HashSet<(u32, u64)>) {
    let (chunks, _) = indices.as_chunks::<2>();
    for chunk in chunks {
        let idx = usize::from(u16::from_ne_bytes([chunk[0], chunk[1]]));
        if let Some(&pair) = table.get(idx) {
            out.insert(pair);
        }
    }
}

fn parse_dev_t(bytes: &[u8]) -> Option<u64> {
    match bytes.len() {
        8 => Some(u64::from_ne_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])),
        4 => Some(u64::from(u32::from_ne_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3],
        ]))),
        _ => None,
    }
}

fn render_node_for_dev(dev: u64) -> Option<String> {
    let entries = std::fs::read_dir("/dev/dri").ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if !s.starts_with("renderD") {
            continue;
        }
        let path = entry.path();
        if let Ok(meta) = std::fs::metadata(&path)
            && meta.rdev() == dev
        {
            return path.to_str().map(ToOwned::to_owned);
        }
    }
    // Compositors frequently advertise a primary card node (`cardN`) as
    // `main_device`; map it to the sibling `renderD*` node via sysfs.
    let major = libc::major(dev);
    let minor = libc::minor(dev);
    let sys_drm = format!("/sys/dev/char/{major}:{minor}/device/drm");
    let drm_entries = std::fs::read_dir(sys_drm).ok()?;
    for entry in drm_entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if s.starts_with("renderD") {
            return Some(format!("/dev/dri/{s}"));
        }
    }
    None
}

/// Where the video subsurface goes, in toplevel surface coordinates
/// (logical px).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    fn is_empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }
}

/// Where the video goes and what a frame rendered for it looks like.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Placement {
    /// The whole view (toplevel surface coordinates, logical px).
    pub rect: Rect,
    /// Size of a buffer rendered for `rect` (device px).
    pub buffer: (u32, u32),
    /// Picture DAR; mpv letterboxes it inside the buffer (a buffer cropped
    /// to fill is within a grid step of it). `None`: fills the buffer.
    pub dar: Option<f64>,
}

/// Subsurface position, viewport destination and source (buffer px; `None`
/// = whole buffer) for one attached buffer.
#[derive(Debug, Clone, Copy, PartialEq)]
struct View {
    pos: (i32, i32),
    dest: (i32, i32),
    src: Option<[i32; 4]>,
}

/// What a view change needs from the parent (GTK's toplevel).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ViewChange {
    /// Hold our commits (synchronized mode) until GTK's next toplevel
    /// commit, so the view lands in the same frame as GTK's layout.
    sync: bool,
    /// GTK must commit its toplevel: the position is parent state, and a
    /// synchronized view waits for that commit.
    parent_commit: bool,
}

/// Decides how a change from `old` to `new` is applied. `layout`: the
/// placement changed (GTK's layout moved / resized the view, so GTK redraws
/// the neighbours in its next toplevel commit); otherwise a frame of
/// another size ended a stale view. `attached`: a buffer is on screen.
///
/// - A position change is parent state: always needs the parent commit;
///   synchronized while on screen (no frame of the buffer at the old
///   position).
/// - A layout resize (destination / source only) while on screen is held
///   for the same parent commit too: applied at once, a shrinking video
///   would show what is under it until GTK redraws the neighbours.
/// - A new frame's own view change (same position) goes with that frame's
///   commit, desync: nothing in GTK changed, and a plain frame must not
///   cost a toplevel commit.
fn view_change(old: Option<View>, new: View, attached: bool, layout: bool) -> ViewChange {
    if old == Some(new) {
        return ViewChange {
            sync: false,
            parent_commit: false,
        };
    }
    let moved = old.map(|o| o.pos) != Some(new.pos);
    let parent_commit = moved || (layout && attached);
    ViewChange {
        sync: attached && parent_commit,
        parent_commit,
    }
}

/// Frames attached while a synchronized view waits for GTK's toplevel
/// commit. One more and we stop waiting (back to desync): if GTK does not
/// paint (frozen frame clock), cached frames would hold render-thread
/// slots and stall the video.
const MAX_SYNCED_FRAMES: u8 = 2;

/// Determines the picture DAR baked into an incoming `frame` so [`view_for`]
/// knows whether that buffer contains mpv letterbox/pillarbox bars if it later
/// becomes stale after a resize or fill-crop change.
fn next_buf_dar(
    prev_buf: Option<(u32, u32)>,
    prev_buf_dar: Option<f64>,
    prev_placement: Option<((u32, u32), Option<f64>)>,
    frame: (u32, u32),
    placement: Option<&Placement>,
) -> Option<f64> {
    let p = placement?;
    if p.buffer == frame {
        p.dar
    } else if prev_buf == Some(frame) {
        prev_buf_dar
    } else if let Some((size, dar)) = prev_placement
        && size == frame
    {
        dar
    } else {
        p.dar
    }
}

/// How a `buf` buffer is shown for placement `p`. A buffer of the size
/// `p` renders (or of the same aspect within 1%) covers the whole rect.
/// A stale one (the frame of the new size is still being rendered after
/// a fullscreen / window-fill switch or resize) shows its picture at its
/// own aspect, centred in the rect: `buf_dar` (the DAR baked into `buf`,
/// not `p.dar`) crops mpv's bars off, and the destination keeps the aspect.
/// Never stretched.
fn view_for(p: &Placement, buf: Option<(u32, u32)>, buf_dar: Option<f64>) -> View {
    let r = p.rect;
    let full = View {
        pos: (r.x, r.y),
        dest: (r.width.max(1), r.height.max(1)),
        src: None,
    };
    let Some((bw, bh)) = buf.filter(|&b| b != p.buffer && b.0 > 0 && b.1 > 0) else {
        return full;
    };
    let (bw, bh) = (f64::from(bw), f64::from(bh));
    // The picture inside the old buffer, on whole buffer pixels (exact in
    // wl_fixed, never past the buffer edge). A buffer already at `buf_dar`
    // (within 1%: cropped to fill, or a grid step off) is all picture.
    let dar = buf_dar.filter(|d| d.is_finite() && *d > 0.0 && ((bw / bh) / d - 1.0).abs() > 0.01);
    let (cw, ch) = match dar {
        Some(d) if bw / bh > d => ((bh * d).round().clamp(1.0, bw), bh),
        Some(d) => (bw, (bw / d).round().clamp(1.0, bh)),
        None => (bw, bh),
    };
    let src = ((cw, ch) != (bw, bh)).then(|| {
        let x = ((bw - cw) / 2.0).floor();
        let y = ((bh - ch) / 2.0).floor();
        [x as i32, y as i32, cw as i32, ch as i32]
    });
    let (rw, rh) = (f64::from(full.dest.0), f64::from(full.dest.1));
    let s = (rw / cw).min(rh / ch);
    let (mut w, mut h) = ((cw * s).round(), (ch * s).round());
    if ((cw / ch) / (rw / rh) - 1.0).abs() <= 0.01 {
        (w, h) = (rw, rh);
    }
    let (w, h) = (w.clamp(1.0, rw) as i32, h.clamp(1.0, rh) as i32);
    View {
        pos: (r.x + (full.dest.0 - w) / 2, r.y + (full.dest.1 - h) / 2),
        dest: (w, h),
        src,
    }
}

/// Whether the own-subsurface presentation can work on `display`: Wayland
/// with `wl_subcompositor`, `wp_viewporter` and `zwp_linux_dmabuf_v1` (v2+).
/// Checked once per display (registry roundtrip + dmabuf feedback); `Err`
/// carries the reason, logged by the caller once.
pub(crate) fn probe(display: &gdk::Display) -> Result<(), String> {
    probe_cached(display).map(|_| ())
}

pub(crate) fn probe_info(display: &gdk::Display) -> Option<Arc<ProbeInfo>> {
    probe_cached(display).ok()
}

pub(crate) fn preferred_render_node(display: &gdk::Display) -> Option<String> {
    probe_info(display).and_then(|p| p.preferred_render_node().map(ToOwned::to_owned))
}

pub(crate) fn supports_dmabuf(display: &gdk::Display, fourcc: u32, modifier: u64) -> bool {
    probe_info(display).is_some_and(|p| p.supports_dmabuf(fourcc, modifier))
}

struct DisplayRegistry {
    globals: GlobalList,
    queue: EventQueue<ProbeState>,
    probe: Arc<ProbeInfo>,
}

// A core wl_registry has no destructor. Share it for the lifetime of the
// GDK connection, including across reparenting and separate player windows.
fn with_registry<T>(
    display: &gdk::Display,
    f: impl FnOnce(&mut DisplayRegistry) -> Result<T, String>,
) -> Result<T, String> {
    thread_local! {
        static REGISTRIES: RefCell<HashMap<NonNull<c_void>, Result<DisplayRegistry, String>>> =
            RefCell::new(HashMap::new());
    }
    if display.is_closed() {
        return Err("display closed".into());
    }
    let key = display
        .downcast_ref::<gdk4_wayland::WaylandDisplay>()
        .and_then(|d| d.wl_display_raw())
        .ok_or("no Wayland display")?;
    REGISTRIES.with_borrow_mut(|registries| {
        let entry = registries.entry(key).or_insert_with(|| {
            display.connect_closed(move |_, _| {
                REGISTRIES.with_borrow_mut(|registries| {
                    registries.remove(&key);
                });
            });
            probe_uncached(display)
        });
        f(entry.as_mut().map_err(|e| e.clone())?)
    })
}

fn probe_cached(display: &gdk::Display) -> Result<Arc<ProbeInfo>, String> {
    with_registry(display, |entry| Ok(Arc::clone(&entry.probe)))
}

#[derive(Default)]
struct ProbeState {
    formats: HashSet<(u32, u64)>,
    format_only: HashSet<u32>,
    table: Vec<(u32, u64)>,
    main_device: Option<u64>,
    fb_done: bool,
}

impl Dispatch<WlRegistry, GlobalListContents> for ProbeState {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wayland_client::protocol::wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufV1,
        event: zwp_linux_dmabuf_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_dmabuf_v1::Event::Format { format } => {
                state.format_only.insert(format);
            }
            zwp_linux_dmabuf_v1::Event::Modifier {
                format,
                modifier_hi,
                modifier_lo,
            } => {
                let modifier = (u64::from(modifier_hi) << 32) | u64::from(modifier_lo);
                state.formats.insert((format, modifier));
                state.format_only.insert(format);
            }
            _ => {}
        }
    }
}

/// Reads the compositor's dmabuf format table from offset 0 using `pread`
/// (`FileExt::read_exact_at`) so we neither depend on nor mutate the shared
/// open file description's cursor (compositors commonly hand out dup'd fds
/// of one memfd across clients).
fn read_format_table(file: &std::fs::File, size: u32) -> Result<Vec<(u32, u64)>, String> {
    let len = usize::try_from(size).unwrap_or(usize::MAX);
    if len > MAX_FORMAT_TABLE_BYTES {
        return Err(format!("format table too large ({len} bytes)"));
    }
    let mut buf = vec![0u8; len];
    file.read_exact_at(&mut buf, 0)
        .map_err(|e| format!("pread format table: {e}"))?;
    Ok(parse_format_table(&buf))
}

impl Dispatch<ZwpLinuxDmabufFeedbackV1, ()> for ProbeState {
    fn event(
        state: &mut Self,
        _: &ZwpLinuxDmabufFeedbackV1,
        event: zwp_linux_dmabuf_feedback_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwp_linux_dmabuf_feedback_v1::Event::MainDevice { device } => {
                state.main_device = parse_dev_t(&device);
            }
            zwp_linux_dmabuf_feedback_v1::Event::FormatTable { fd, size } => {
                let file = std::fs::File::from(fd);
                match read_format_table(&file, size) {
                    Ok(table) => state.table = table,
                    Err(error) => {
                        tracing::warn!(error, size, "failed to read dmabuf format table");
                    }
                }
            }
            zwp_linux_dmabuf_feedback_v1::Event::TrancheFormats { indices } => {
                collect_tranche_formats(&state.table, &indices, &mut state.formats);
            }
            zwp_linux_dmabuf_feedback_v1::Event::Done => {
                state.fb_done = true;
            }
            _ => {}
        }
    }
}

delegate_noop!(ProbeState: WlCompositor);
delegate_noop!(ProbeState: WlSubcompositor);
delegate_noop!(ProbeState: WpViewporter);

fn probe_uncached(display: &gdk::Display) -> Result<DisplayRegistry, String> {
    let conn = connection(display)?;
    let (globals, mut queue) =
        registry_queue_init::<ProbeState>(&conn).map_err(|e| format!("registry init: {e}"))?;
    let qh = queue.handle();
    let bound = bind_from_list(&globals, &qh)?;
    let dmabuf_version = bound.dmabuf.version();
    log_versions(&globals);

    let mut state = ProbeState::default();
    if dmabuf_version >= 4 {
        let fb = bound.dmabuf.get_default_feedback(&qh, ());
        for _ in 0..2 {
            if queue.roundtrip(&mut state).is_err() {
                break;
            }
            if state.fb_done {
                break;
            }
        }
        fb.destroy();
    } else {
        let _ = queue.roundtrip(&mut state);
    }
    bound.destroy();

    let preferred_render_node = state.main_device.and_then(render_node_for_dev);
    tracing::debug!(
        dmabuf_version,
        pairs = state.formats.len(),
        formats = state.format_only.len(),
        preferred_render_node = preferred_render_node.as_deref().unwrap_or("-"),
        "dmabuf capabilities probed"
    );
    let probe = Arc::new(ProbeInfo {
        formats: state.formats,
        format_only: state.format_only,
        dmabuf_version,
        preferred_render_node,
    });
    Ok(DisplayRegistry {
        globals,
        queue,
        probe,
    })
}

/// A connection object on GTK's own `wl_display`.
fn connection(display: &gdk::Display) -> Result<Connection, String> {
    let display = display
        .downcast_ref::<gdk4_wayland::WaylandDisplay>()
        .ok_or("GDK is not on Wayland")?;
    let wl_display = display.wl_display().ok_or("no wl_display")?;
    let backend = wl_display
        .backend()
        .upgrade()
        .ok_or("wayland backend gone")?;
    Ok(Connection::from_backend(backend))
}

/// The globals a subsurface layer needs, bound on one queue.
pub(crate) struct Globals {
    pub compositor: WlCompositor,
    pub subcompositor: WlSubcompositor,
    pub viewporter: WpViewporter,
    pub dmabuf: ZwpLinuxDmabufV1,
}

impl Globals {
    /// Drops the factories that are no longer needed once the surfaces exist
    /// (`dmabuf` stays with the caller when kept).
    fn destroy(self) {
        self.viewporter.destroy();
        self.subcompositor.destroy();
        self.dmabuf.destroy();
    }
}

/// Binds the four globals on `qh`; `Err` names the missing one.
pub(crate) fn bind_globals<S>(
    display: &gdk::Display,
    qh: &QueueHandle<S>,
) -> Result<Globals, String>
where
    S: Dispatch<WlCompositor, ()>
        + Dispatch<WlSubcompositor, ()>
        + Dispatch<WpViewporter, ()>
        + Dispatch<ZwpLinuxDmabufV1, ()>
        + 'static,
{
    with_registry(display, |entry| {
        entry
            .queue
            .dispatch_pending(&mut ProbeState::default())
            .map_err(|e| format!("registry dispatch: {e}"))?;
        bind_from_list(&entry.globals, qh)
    })
}

fn bind_from_list<S>(globals: &GlobalList, qh: &QueueHandle<S>) -> Result<Globals, String>
where
    S: Dispatch<WlCompositor, ()>
        + Dispatch<WlSubcompositor, ()>
        + Dispatch<WpViewporter, ()>
        + Dispatch<ZwpLinuxDmabufV1, ()>
        + 'static,
{
    let err = |name: &str, e: BindError| format!("{name}: {e}");
    let compositor: WlCompositor = globals
        .bind(qh, 4..=6, ())
        .map_err(|e| err("wl_compositor", e))?;
    let subcompositor: WlSubcompositor = globals
        .bind(qh, 1..=1, ())
        .map_err(|e| err("wl_subcompositor", e))?;
    let viewporter: WpViewporter = match globals.bind(qh, 1..=1, ()) {
        Ok(v) => v,
        Err(e) => {
            subcompositor.destroy();
            return Err(err("wp_viewporter", e));
        }
    };
    let dmabuf: ZwpLinuxDmabufV1 = match globals.bind(qh, 2..=5, ()) {
        Ok(d) => d,
        Err(e) => {
            viewporter.destroy();
            subcompositor.destroy();
            return Err(err("zwp_linux_dmabuf_v1", e));
        }
    };
    Ok(Globals {
        compositor,
        subcompositor,
        viewporter,
        dmabuf,
    })
}

/// GTK's toplevel `wl_surface` and a connection object for it.
pub(crate) fn toplevel_parts(toplevel: &gdk::Surface) -> Result<(Connection, WlSurface), String> {
    let conn = connection(&toplevel.display())?;
    let parent = toplevel
        .downcast_ref::<gdk4_wayland::WaylandSurface>()
        .and_then(|s| s.wl_surface())
        .ok_or("no wl_surface for the toplevel")?;
    Ok((conn, parent))
}

/// Dispatch state of our event queue.
#[derive(Default)]
struct WlState {
    /// Attached video buffers the compositor still holds, with the token
    /// that keeps their render-thread slot reserved.
    held: Vec<(WlBuffer, FrameRelease)>,
    /// Async `zwp_linux_buffer_params_v1.created` completions `(slot, buffer_id, buffer)`.
    created: Vec<(usize, u64, WlBuffer)>,
    /// A `zwp_linux_buffer_params_v1.failed` arrived.
    import_failed: bool,
}

impl Dispatch<WlBuffer, ()> for WlState {
    fn event(
        state: &mut Self,
        buffer: &WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            // Dropping the token returns the slot to the render thread.
            state.held.retain(|(b, _)| b != buffer);
        }
    }
}

impl Dispatch<ZwpLinuxBufferParamsV1, (usize, u64)> for WlState {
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
                // The pending slot still owns the params. The failure path
                // destroys them together with the rest of the surface.
                state.import_failed = true;
            }
            _ => {}
        }
    }

    event_created_child!(WlState, ZwpLinuxBufferParamsV1, [
        zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, ()),
    ]);
}

impl Dispatch<ZwpLinuxDmabufV1, ()> for WlState {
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

delegate_noop!(WlState: ignore WlSurface);
delegate_noop!(WlState: WlCompositor);
delegate_noop!(WlState: WlRegion);
delegate_noop!(WlState: WlSubcompositor);
delegate_noop!(WlState: WlSubsurface);
delegate_noop!(WlState: WpViewporter);
delegate_noop!(WlState: WpViewport);

enum SlotBuffer {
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

/// Outcome of [`VideoSurface::attach`].
pub(crate) enum AttachOutcome {
    /// No placement yet; the frame was dropped.
    NoPlacement,
    /// Async `zwp_linux_buffer_params_v1.create` is in flight; the frame will
    /// be committed when `created` arrives.
    PendingCreate,
    /// Committed immediately; `true` when GTK must commit its toplevel.
    Attached(bool),
}

type PendingCallback = Rc<dyn Fn(Result<bool, String>)>;
type PendingCompletion = (PendingCallback, Result<bool, String>);

/// Everything protocol-side; shared with the fd watch.
struct Inner {
    conn: Connection,
    queue: EventQueue<WlState>,
    state: WlState,
    probe: Option<Arc<ProbeInfo>>,
    surface: WlSurface,
    subsurface: WlSubsurface,
    viewport: WpViewport,
    dmabuf: ZwpLinuxDmabufV1,
    /// Per render-thread slot state.
    buffers: Vec<SlotBuffer>,
    /// Latest frame waiting for its slot's async `wl_buffer` creation.
    pending_attach: Option<(FrameDesc, FrameRelease)>,
    on_pending: Option<PendingCallback>,
    placement: Option<Placement>,
    /// Size of the attached buffer (`None` after attach null).
    buf: Option<(u32, u32)>,
    /// Picture DAR baked into the attached `buf` (`None`: fills `buf`, or no
    /// buffer attached). Kept across placement updates while `buf` stays on
    /// screen so stale-buffer cropping tracks `buf`'s actual bars even when
    /// the new placement sets `dar = None` (e.g. fill crop restored on exit).
    buf_dar: Option<f64>,
    /// Last `(buffer, dar)` before a placement buffer-size change, so an
    /// in-flight frame of that size keeps its DAR even on a fresh attach.
    prev_placement: Option<((u32, u32), Option<f64>)>,
    /// What [`Inner::apply_view`] last requested.
    view: Option<View>,
    /// Switched to synchronized mode for a view change ([`view_change`]);
    /// back to desync after the next GTK paint (its toplevel commit
    /// applied the view).
    sync: bool,
    /// Frames attached since `sync` was set ([`MAX_SYNCED_FRAMES`]).
    synced_frames: u8,
    /// A video buffer is attached (the subsurface is mapped).
    attached: bool,
}

impl Inner {
    /// Reads (if nothing is queued yet) and dispatches our events. Returns any
    /// deferred attach completion so callers invoke it without borrowing `Inner`.
    fn pump(&mut self) -> Result<Option<PendingCompletion>, String> {
        if let Some(guard) = self.queue.prepare_read() {
            // Read only when the socket has data: with the `dm-compose`
            // thread parked in poll as a second prepared reader, a read with
            // nothing to read would block this (main) thread in libwayland
            // until that thread reads or cancels. Once we are prepared,
            // nobody can consume the data before we read.
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd on the stack; zero timeout.
            let n = unsafe { libc::poll(&raw mut pfd, 1, 0) };
            if n <= 0 || pfd.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP) == 0 {
                drop(guard); // cancel
                return self.dispatch();
            }
            match guard.read() {
                Ok(_) => {}
                Err(wayland_client::backend::WaylandError::Io(e))
                    if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(format!("wayland read: {e}")),
            }
        }
        self.dispatch()
    }

    fn dispatch(&mut self) -> Result<Option<PendingCompletion>, String> {
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(|e| format!("wayland dispatch: {e}"))?;
        let created = std::mem::take(&mut self.state.created);
        for (slot, id, buffer) in created {
            if let Some(entry) = self.buffers.get_mut(slot)
                && matches!(entry, SlotBuffer::Pending { id: pending_id, .. } if *pending_id == id)
            {
                *entry = SlotBuffer::Ready { id, buffer };
            } else {
                buffer.destroy();
            }
        }
        if self.state.import_failed {
            self.pending_attach = None;
            return Err(
                "compositor rejected the dmabuf (zwp_linux_buffer_params_v1.failed)".into(),
            );
        }
        let mut completed = None;
        if let Some((desc, release)) = self.pending_attach.take() {
            let slot = release.slot();
            let id = release.buffer_id();
            if let Some(SlotBuffer::Ready {
                id: ready_id,
                buffer,
            }) = self.buffers.get(slot)
                && *ready_id == id
            {
                let buffer = buffer.clone();
                let needs_parent = self.commit_ready(desc, release, buffer);
                if let Some(cb) = self.on_pending.clone() {
                    completed = Some((cb, Ok(needs_parent)));
                }
            } else {
                // Still pending creation for this slot (keep latest frame).
                self.pending_attach = Some((desc, release));
            }
        }
        Ok(completed)
    }

    fn flush(&self) {
        if let Err(e) = self.conn.flush() {
            tracing::debug!(error = %e, "video surface: wayland flush");
        }
    }

    fn commit_ready(&mut self, desc: FrameDesc, release: FrameRelease, buffer: WlBuffer) -> bool {
        // The source rectangle must fit this buffer: recompute before the
        // attach, both go out in one commit.
        let frame_size = (desc.width, desc.height);
        self.buf_dar = next_buf_dar(
            self.buf,
            self.buf_dar,
            self.prev_placement,
            frame_size,
            self.placement.as_ref(),
        );
        self.buf = Some(frame_size);
        self.attached = true;
        // GTK has not committed the held view for a while (no paint):
        // stop holding frames rather than starve the render thread. The
        // commit below applies the cache.
        if self.sync && self.synced_frames >= MAX_SYNCED_FRAMES {
            tracing::debug!(
                frames = self.synced_frames,
                "video surface: no GTK commit for the held view; back to desync"
            );
            self.subsurface.set_desync();
            self.sync = false;
        }
        let needs_parent_commit = self.apply_view(false);
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.damage_buffer(0, 0, i32::MAX, i32::MAX);
        self.surface.commit();
        self.flush();
        if self.sync {
            self.synced_frames = self.synced_frames.saturating_add(1);
        }
        // At most one entry per buffer (a slot is never re-attached before
        // its release).
        self.state.held.retain(|(b, _)| *b != buffer);
        self.state.held.push((buffer, release));
        needs_parent_commit
    }

    fn buffer_for(
        &mut self,
        frame: &FrameDesc,
        release: &FrameRelease,
    ) -> Result<Option<WlBuffer>, String> {
        if self
            .probe
            .as_ref()
            .is_some_and(|p| !p.supports_dmabuf(frame.fourcc, frame.modifier))
        {
            return Err(format!(
                "compositor does not support video dmabuf format {:#010x} modifier {:#x}",
                frame.fourcc, frame.modifier
            ));
        }
        let slot = release.slot();
        let id = release.buffer_id();
        if self.buffers.len() <= slot {
            self.buffers.resize_with(slot + 1, || SlotBuffer::Empty);
        }
        match &self.buffers[slot] {
            SlotBuffer::Ready { id: cached, buffer } if *cached == id => {
                return Ok(Some(buffer.clone()));
            }
            SlotBuffer::Pending { id: pending_id, .. } if *pending_id == id => {
                return Ok(None);
            }
            _ => {}
        }
        // The slot was reallocated: destroy any old buffer or pending request.
        match std::mem::replace(&mut self.buffers[slot], SlotBuffer::Empty) {
            SlotBuffer::Ready { id: old_id, buffer } => {
                tracing::debug!(
                    slot,
                    old_id,
                    "video surface: wl_buffer destroyed (slot reallocated)"
                );
                buffer.destroy();
            }
            SlotBuffer::Pending { params, .. } => {
                params.destroy();
            }
            SlotBuffer::Empty => {}
        }
        let (w, h) = (
            i32::try_from(frame.width).map_err(|_| "frame width")?,
            i32::try_from(frame.height).map_err(|_| "frame height")?,
        );
        let qh = self.queue.handle();
        let params = self.dmabuf.create_params(&qh, (slot, id));
        params.add(
            release.fd(),
            0,
            frame.offset,
            frame.stride,
            (frame.modifier >> 32) as u32,
            frame.modifier as u32,
        );
        params.create(
            w,
            h,
            frame.fourcc,
            zwp_linux_buffer_params_v1::Flags::empty(),
        );
        self.flush();
        tracing::debug!(
            slot,
            buffer_id = id,
            width = w,
            height = h,
            "video surface: wl_buffer creation requested"
        );
        self.buffers[slot] = SlotBuffer::Pending { id, params };
        Ok(None)
    }

    /// Requests the view for the attached buffer (the caller commits).
    /// `layout`: the placement changed (see [`view_change`]). Returns
    /// whether GTK must commit its toplevel: a position change (parent
    /// state), or any layout change while a buffer is on screen. Then the
    /// subsurface goes synchronized until that commit, so position,
    /// viewport and buffer land with GTK's redraw of the neighbours (no
    /// frame of the buffer at the old position, no gap while shrinking).
    fn apply_view(&mut self, layout: bool) -> bool {
        let Some(p) = self.placement else {
            return false;
        };
        let v = view_for(&p, self.buf, self.buf_dar);
        let old = self.view.replace(v);
        let change = view_change(old, v, self.attached, layout);
        if old == Some(v) {
            return false;
        }
        if change.sync && !self.sync {
            self.subsurface.set_sync();
            self.sync = true;
            self.synced_frames = 0;
        }
        if old.map(|o| o.pos) != Some(v.pos) {
            self.subsurface.set_position(v.pos.0, v.pos.1);
        }
        if old.map(|o| o.src) != Some(v.src) {
            match v.src {
                Some([x, y, w, h]) => {
                    self.viewport
                        .set_source(f64::from(x), f64::from(y), f64::from(w), f64::from(h))
                }
                None => self.viewport.set_source(-1.0, -1.0, -1.0, -1.0),
            }
        }
        if old.map(|o| o.dest) != Some(v.dest) {
            self.viewport.set_destination(v.dest.0, v.dest.1);
        }
        if v.src.is_some() || v.dest != (p.rect.width.max(1), p.rect.height.max(1)) {
            tracing::debug!(?v, buf = ?self.buf, "video surface: stale buffer shown at its aspect");
        }
        change.parent_commit
    }

    /// After a GTK paint (its toplevel commit carried a pending view).
    /// The empty commit applies anything still cached (a paint that did
    /// not commit the toplevel: no damage and no force-commit): some
    /// compositors only apply the cache on the next child commit after
    /// `set_desync`, and the render thread may be waiting for a slot held
    /// in that cache.
    fn end_sync(&mut self) {
        if std::mem::replace(&mut self.sync, false) {
            self.subsurface.set_desync();
            self.surface.commit();
            self.flush();
        }
    }

    fn destroy(mut self) {
        self.pending_attach = None;
        self.on_pending = None;
        // Unmaps at once (desync: no parent commit needed).
        self.viewport.destroy();
        self.subsurface.destroy();
        self.surface.destroy();
        for entry in self.buffers.drain(..) {
            match entry {
                SlotBuffer::Ready { buffer, .. } => buffer.destroy(),
                SlotBuffer::Pending { params, .. } => params.destroy(),
                SlotBuffer::Empty => {}
            }
        }
        self.dmabuf.destroy();
        self.flush();
        // Returns every slot the compositor still held.
        self.state.held.clear();
    }
}

/// The video subsurface. Main thread only; dropping it removes it.
pub(crate) struct VideoSurface {
    inner: Rc<RefCell<Option<Inner>>>,
    wl_surface: WlSurface,
    watch: Option<glib::SourceId>,
    after_paint: Option<(gdk::FrameClock, glib::SignalHandlerId)>,
}

impl VideoSurface {
    /// Binds the globals on our own queue and creates the subsurface under
    /// `toplevel` (unmapped until the first [`Self::attach`]). `Err` (to
    /// log and fall back) when not on Wayland or a global is missing.
    pub(crate) fn new(toplevel: &gdk::Surface) -> Result<Self, String> {
        let started = std::time::Instant::now();
        let (conn, parent) = toplevel_parts(toplevel)?;
        let queue = conn.new_event_queue::<WlState>();
        let qh = queue.handle();
        let g = bind_globals(&toplevel.display(), &qh)?;
        let registry = started.elapsed();

        let surface = g.compositor.create_surface(&qh, ());
        let empty = g.compositor.create_region(&qh, ());
        surface.set_input_region(Some(&empty));
        empty.destroy();
        let subsurface = g.subcompositor.get_subsurface(&surface, &parent, &qh, ());
        subsurface.set_desync();
        subsurface.place_above(&parent);
        let viewport = g.viewporter.get_viewport(&surface, &qh, ());
        g.viewporter.destroy();
        g.subcompositor.destroy();
        let wl_surface = surface.clone();

        let inner = Rc::new(RefCell::new(Some(Inner {
            conn: conn.clone(),
            queue,
            state: WlState::default(),
            probe: probe_info(&toplevel.display()),
            surface,
            subsurface,
            viewport,
            dmabuf: g.dmabuf,
            buffers: Vec::new(),
            pending_attach: None,
            on_pending: None,
            placement: None,
            buf: None,
            buf_dar: None,
            prev_placement: None,
            view: None,
            sync: false,
            synced_frames: 0,
            attached: false,
        })));
        if let Some(i) = inner.borrow().as_ref() {
            i.flush();
        }
        let fd = conn.backend().poll_fd().as_raw_fd();
        let weak = Rc::downgrade(&inner);
        let warned = std::cell::Cell::new(false);
        let watch = glib_unix::unix_fd_add_local(fd, glib::IOCondition::IN, move |_, _| {
            let Some(inner) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            // Re-entrancy (a nested main loop during attach) just skips.
            // Extract callback / error before invoking so `inner` is not borrowed.
            let outcome = if let Ok(mut guard) = inner.try_borrow_mut()
                && let Some(i) = guard.as_mut()
            {
                let err_cb = i.on_pending.clone();
                match i.pump() {
                    Ok(done) => done,
                    Err(e) => {
                        if !warned.replace(true) {
                            tracing::warn!(error = %e, "video surface: event dispatch failed");
                        }
                        err_cb.map(|cb| (cb, Err(e)))
                    }
                }
            } else {
                None
            };
            if let Some((cb, res)) = outcome {
                cb(res);
            }
            glib::ControlFlow::Continue
        });
        // Reads that happen outside the main loop's poll (Vulkan / EGL WSI
        // waiting for a frame callback or buffer during GTK's paint) drain
        // the fd and leave our events queued with nothing readable, so the
        // watch never fires. Dispatch what is already queued after GTK
        // paints (no read; only when GTK draws, not per video frame).
        // GDK commits the toplevel in its paint / its own after-paint
        // handler (connected earlier), so a synchronized view is applied
        // by now: back to desync.
        let frame_clock = toplevel.frame_clock();
        let weak = Rc::downgrade(&inner);
        let after_paint = frame_clock.connect_after_paint(move |_| {
            let outcome = if let Some(inner) = weak.upgrade()
                && let Ok(mut guard) = inner.try_borrow_mut()
                && let Some(i) = guard.as_mut()
            {
                i.end_sync();
                let err_cb = i.on_pending.clone();
                match i.dispatch() {
                    Ok(done) => done,
                    Err(e) => {
                        tracing::debug!(error = %e, "video surface: after-paint dispatch");
                        err_cb.map(|cb| (cb, Err(e)))
                    }
                }
            } else {
                None
            };
            if let Some((cb, res)) = outcome {
                cb(res);
            }
        });
        tracing::debug!("video surface created");
        crate::open_timing::mark_with(
            "video subsurface created",
            &format!(
                "registry={} total={}",
                crate::open_timing::ms(registry),
                crate::open_timing::ms(started.elapsed())
            ),
        );
        Ok(Self {
            inner,
            wl_surface,
            watch: Some(watch),
            after_paint: Some((frame_clock, after_paint)),
        })
    }

    /// Moves / resizes the subsurface. Until a buffer of the new size is
    /// attached, the current one keeps its aspect ([`view_for`]). Returns
    /// true when the caller must get GTK to commit the toplevel: the
    /// position changed (parent state), or the view changed with a buffer
    /// on screen (held synchronized for that commit, [`view_change`]).
    pub(crate) fn set_placement(&self, p: Placement) -> bool {
        let mut guard = self.inner.borrow_mut();
        let Some(inner) = guard.as_mut() else {
            return false;
        };
        if inner.placement == Some(p) || p.rect.is_empty() {
            return false;
        }
        tracing::debug!(r = ?p.rect, buffer = ?p.buffer, "video surface: placement");
        if let Some(old) = inner.placement
            && old.buffer != p.buffer
        {
            inner.prev_placement = Some((old.buffer, old.dar));
        }
        if inner.buf == Some(p.buffer) && inner.buf_dar.is_none() {
            inner.buf_dar = p.dar;
        }
        inner.placement = Some(p);
        let needs_parent_commit = inner.apply_view(true);
        inner.surface.commit();
        inner.flush();
        needs_parent_commit
    }

    /// Registers a callback invoked when a deferred async `wl_buffer.created`
    /// attaches its pending frame (`Ok(needs_parent_commit)`) or when an async
    /// `failed` event arrives (`Err(reason)`).
    pub(crate) fn set_on_pending(&self, cb: impl Fn(Result<bool, String>) + 'static) {
        if let Some(inner) = self.inner.borrow_mut().as_mut() {
            inner.on_pending = Some(Rc::new(cb));
        }
    }

    /// Attaches a new mpv frame (only ever called from the mailbox), with
    /// the view for its size in the same commit (the first frame of a new
    /// size ends the stale view).
    pub(crate) fn attach(&self, frame: Frame) -> Result<AttachOutcome, String> {
        let completed = {
            let mut guard = self.inner.borrow_mut();
            let inner = guard.as_mut().ok_or("video surface torn down")?;
            // Returns released slots and promotes finished async creates.
            let done = inner.dispatch()?;
            if inner.placement.is_none() {
                return Ok(AttachOutcome::NoPlacement);
            }
            let desc = FrameDesc {
                fourcc: frame.fourcc,
                width: frame.width,
                height: frame.height,
                modifier: frame.modifier,
                stride: frame.stride,
                offset: frame.offset,
            };
            let release = frame.into_release();
            match inner.buffer_for(&desc, &release)? {
                Some(buffer) => {
                    inner.pending_attach = None;
                    let needs_parent = inner.commit_ready(desc, release, buffer);
                    return Ok(AttachOutcome::Attached(needs_parent));
                }
                None => {
                    inner.pending_attach = Some((desc, release));
                    done
                }
            }
        };
        if let Some((cb, res)) = completed {
            cb(res);
        }
        Ok(AttachOutcome::PendingCreate)
    }

    /// Cancel a deferred attach before pumping releases for the GTK handoff.
    /// A late created event can still populate the slot cache, but must not
    /// put the subsurface back above the OSD. Keep the last committed frame
    /// visible until GTK has painted its replacement.
    pub(crate) fn prepare_gtk_handoff(&self) -> Result<(), String> {
        let mut guard = self.inner.borrow_mut();
        if let Some(inner) = guard.as_mut() {
            inner.pending_attach = None;
            inner.pump()?;
        }
        Ok(())
    }

    /// Whether a buffer is attached (the subsurface is on screen).
    pub(crate) fn is_attached(&self) -> bool {
        self.inner.borrow().as_ref().is_some_and(|i| i.attached)
    }

    /// The video subsurface (the danmaku subsurface stacks above it).
    pub(crate) fn wl_surface(&self) -> WlSurface {
        self.wl_surface.clone()
    }

    /// Unmaps the subsurface (attach null); GTK's surface shows again.
    pub(crate) fn clear(&self) {
        let mut guard = self.inner.borrow_mut();
        let Some(inner) = guard.as_mut() else {
            return;
        };
        inner.pending_attach = None;
        if !std::mem::replace(&mut inner.attached, false) {
            return;
        }
        inner.buf = None;
        inner.buf_dar = None;
        // Unmapping takes effect at once, not with GTK's next paint (a
        // held view would cache the null attach; nothing to keep in step
        // with once the video is gone).
        if std::mem::replace(&mut inner.sync, false) {
            inner.subsurface.set_desync();
        }
        inner.surface.attach(None, 0, 0);
        inner.surface.commit();
        inner.flush();
    }
}

impl Drop for VideoSurface {
    fn drop(&mut self) {
        if let Some(id) = self.watch.take() {
            id.remove();
        }
        if let Some((clock, id)) = self.after_paint.take() {
            clock.disconnect(id);
        }
        if let Some(inner) = self.inner.borrow_mut().take() {
            inner.destroy();
        }
        tracing::debug!("video surface destroyed");
    }
}

/// Logs the advertised versions of the globals the own presentation relies
/// on, once per display (from [`probe`]).
fn log_versions(globals: &GlobalList) {
    let wanted = [
        "wl_compositor",
        "wl_subcompositor",
        "wp_viewporter",
        "zwp_linux_dmabuf_v1",
    ];
    let found: Vec<String> = globals.contents().with_list(|list| {
        list.iter()
            .filter(|g| wanted.contains(&g.interface.as_str()))
            .map(|g| format!("{}@v{}", g.interface, g.version))
            .collect()
    });
    tracing::info!(globals = %found.join(" "), "own video surface: compositor globals");
}

/// What [`Inner::buffer_for`] needs from a frame (kept after the frame is
/// split into its [`FrameRelease`]).
struct FrameDesc {
    fourcc: u32,
    width: u32,
    height: u32,
    modifier: u64,
    stride: u32,
    offset: u32,
}

#[cfg(test)]
mod tests {
    use super::{Placement, Rect, View, ViewChange, next_buf_dar, view_change, view_for};

    fn placement(
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        buffer: (u32, u32),
        dar: Option<f64>,
    ) -> Placement {
        Placement {
            rect: Rect {
                x,
                y,
                width: w,
                height: h,
            },
            buffer,
            dar,
        }
    }

    #[test]
    fn current_size_buffer_covers_the_view() {
        let p = placement(0, 0, 1707, 1067, (2561, 1601), Some(0.5625));
        let full = View {
            pos: (0, 0),
            dest: (1707, 1067),
            src: None,
        };
        assert_eq!(view_for(&p, Some((2561, 1601)), p.dar), full);
        assert_eq!(view_for(&p, None, None), full);
        // Same aspect within 1% (drag one step behind): stretched as before.
        let p = placement(100, 20, 832, 468, (1248, 702), Some(16.0 / 9.0));
        assert_eq!(view_for(&p, Some((1275, 717)), p.dar).dest, (832, 468));
    }

    #[test]
    fn portrait_enters_fullscreen_centred_not_stretched() {
        // Windowed portrait cell 560x996 (buffer = picture), now the whole
        // 1707x1067 screen: the old buffer stays 9:16, centred.
        let p = placement(0, 0, 1707, 1067, (2561, 1601), Some(0.5625));
        let v = view_for(&p, Some((840, 1494)), None);
        assert_eq!(v.src, None);
        assert_eq!(v.dest, (600, 1067));
        assert_eq!(v.pos, (553, 0));
    }

    #[test]
    fn portrait_leaves_fullscreen_cropped_to_the_picture() {
        // Fullscreen buffer with mpv's pillarbox bars, back to the 560x996
        // cell: only the picture part of the old buffer fills the cell.
        let p = placement(528, 20, 560, 996, (840, 1494), Some(0.5625));
        let v = view_for(&p, Some((2561, 1601)), Some(0.5625));
        assert_eq!(v.src, Some([830, 0, 901, 1601]));
        assert_eq!(v.dest, (560, 996));
        assert_eq!(v.pos, (528, 20));
    }

    #[test]
    fn unknown_dar_fits_the_whole_buffer() {
        let p = placement(10, 10, 1000, 400, (1000, 400), None);
        let v = view_for(&p, Some((800, 800)), None);
        assert_eq!(v.src, None);
        assert_eq!(v.dest, (400, 400));
        assert_eq!(v.pos, (310, 10));
    }

    #[test]
    fn picture_only_vs_full_cell_stale_buffer_scaling() {
        // Picture-only (`cover_letterbox = false`): `buf_dar = None` because the
        // buffer holds only the picture (no mpv bars). Switching aspect from
        // 16:9 to 4:3 fits the entire old 16:9 buffer centred without cropping.
        let pic_only = placement(200, 50, 800, 600, (1200, 900), None);
        let v = view_for(&pic_only, Some((1600, 900)), None);
        assert_eq!(v.src, None);
        assert_eq!(v.dest, (800, 450));
        assert_eq!(v.pos, (200, 125));

        // Full-cell (`cover_letterbox = true`): `buf_dar = Some(4/3)` crops mpv's
        // bars out of a stale wider cell buffer before fitting into the cell.
        let full_cell = placement(66, 48, 1200, 676, (1800, 1014), Some(4.0 / 3.0));
        let v = view_for(&full_cell, Some((1920, 1080)), Some(4.0 / 3.0));
        assert_eq!(v.src, Some([240, 0, 1440, 1080]));
        assert_eq!(v.dest, (901, 676));
        assert_eq!(v.pos, (215, 48));
    }

    #[test]
    fn window_fill_exit_keeps_cropping_stale_buffer_when_fill_crop_clears_p_dar() {
        // Window-fill rendered a 16:10 full-window buffer (2100x1350) with
        // 16:9 top/bottom letterbox bars (`buf_dar = Some(16/9)`). After
        // exiting window-fill back to a locked-fit 16:9 cell (860x484),
        // `refresh_fill_crop` sets `fills_cell = true` -> `p.dar = None`.
        // Until the new 1290x726 buffer arrives, `view_for` must keep cropping
        // the old buffer's letterbox bars instead of windowboxing it.
        let restored = placement(80, 48, 860, 484, (1290, 726), None);
        let v = view_for(&restored, Some((2100, 1350)), Some(16.0 / 9.0));
        assert_eq!(v.src, Some([0, 84, 2100, 1181]));
        assert_eq!(v.dest, (860, 484));
        assert_eq!(v.pos, (80, 48));
    }

    #[test]
    fn next_buf_dar_preserves_stale_dar_across_fill_crop_and_resizes() {
        let dar = Some(16.0 / 9.0);
        let restored = placement(80, 48, 860, 484, (1290, 726), None);
        // An in-flight full-window frame arriving after `p.dar` became `None`
        // keeps the letterboxed buffer's DAR.
        assert_eq!(
            next_buf_dar(
                Some((2100, 1350)),
                dar,
                Some(((2100, 1350), dar)),
                (2100, 1350),
                Some(&restored),
            ),
            dar
        );
        // Same if it lands on the first attach right after `clear()`.
        assert_eq!(
            next_buf_dar(
                None,
                None,
                Some(((2100, 1350), dar)),
                (2100, 1350),
                Some(&restored),
            ),
            dar
        );
        // Once a frame of the new cell size arrives, `buf_dar` takes `p.dar`.
        assert_eq!(
            next_buf_dar(
                Some((2100, 1350)),
                dar,
                Some(((2100, 1350), dar)),
                (1290, 726),
                Some(&restored),
            ),
            None
        );
    }

    fn view(x: i32, y: i32, w: i32, h: i32) -> View {
        View {
            pos: (x, y),
            dest: (w, h),
            src: None,
        }
    }

    const NONE: ViewChange = ViewChange {
        sync: false,
        parent_commit: false,
    };
    const HELD: ViewChange = ViewChange {
        sync: true,
        parent_commit: true,
    };

    #[test]
    fn layout_resize_on_screen_waits_for_the_parent_commit() {
        // Locked landscape drag: the position stays, only the size changes.
        let old = Some(view(100, 20, 848, 477));
        let new = view(100, 20, 832, 468);
        assert_eq!(view_change(old, new, true, true), HELD);
        // Source-only change from a layout (crop toggled) as well.
        let cropped = View {
            src: Some([0, 1, 1248, 702]),
            ..view(100, 20, 832, 468)
        };
        assert_eq!(view_change(Some(new), cropped, true, true), HELD);
        // Moves always did.
        assert_eq!(view_change(old, view(120, 20, 848, 477), true, true), HELD);
    }

    #[test]
    fn plain_frames_never_cost_a_parent_commit() {
        let v = view(100, 20, 832, 468);
        assert_eq!(view_change(Some(v), v, true, false), NONE);
        assert_eq!(view_change(Some(v), v, true, true), NONE);
        // A new-size frame ending a stale view at the same position: goes
        // with the frame's own commit, desync.
        let stale = view(100, 20, 832, 400);
        assert_eq!(view_change(Some(stale), v, true, false), NONE);
    }

    #[test]
    fn frame_that_moves_the_view_is_held() {
        // Fullscreen portrait: the stale view was centred, the new-size
        // frame covers the whole rect from its origin.
        let stale = view(553, 0, 600, 1067);
        let full = view(0, 0, 1707, 1067);
        assert_eq!(view_change(Some(stale), full, true, false), HELD);
    }

    #[test]
    fn nothing_on_screen_only_commits_a_move() {
        let old = Some(view(100, 20, 848, 477));
        assert_eq!(view_change(old, view(100, 20, 832, 468), false, true), NONE);
        assert_eq!(
            view_change(old, view(0, 0, 848, 477), false, true),
            ViewChange {
                sync: false,
                parent_commit: true,
            }
        );
        assert_eq!(
            view_change(None, view(0, 0, 848, 477), false, true),
            ViewChange {
                sync: false,
                parent_commit: true,
            }
        );
    }

    #[test]
    fn dmabuf_feedback_table_and_tranche_parsing() {
        use super::{
            DRM_FORMAT_MOD_INVALID, ProbeInfo, collect_tranche_formats, parse_format_table,
        };
        use std::collections::HashSet;

        let fourcc_xb24 = u32::from_le_bytes(*b"XB24");
        let mod_linear = 0u64;
        let mod_block = 0x0300_0000_00e0_8014u64;
        let mut raw = Vec::new();
        for (fourcc, modifier) in [(fourcc_xb24, mod_linear), (fourcc_xb24, mod_block)] {
            raw.extend_from_slice(&fourcc.to_ne_bytes());
            raw.extend_from_slice(&0u32.to_ne_bytes());
            raw.extend_from_slice(&modifier.to_ne_bytes());
        }
        let table = parse_format_table(&raw);
        assert_eq!(table.len(), 2);
        let mut set = HashSet::new();
        let mut indices = Vec::new();
        indices.extend_from_slice(&1u16.to_ne_bytes());
        indices.extend_from_slice(&99u16.to_ne_bytes()); // out of bounds ignored
        collect_tranche_formats(&table, &indices, &mut set);
        let info = ProbeInfo {
            formats: set,
            format_only: HashSet::new(),
            dmabuf_version: 4,
            preferred_render_node: None,
        };
        assert!(info.supports_dmabuf(fourcc_xb24, mod_block));
        assert!(!info.supports_dmabuf(fourcc_xb24, mod_linear));

        let mut legacy = HashSet::new();
        legacy.insert((fourcc_xb24, DRM_FORMAT_MOD_INVALID));
        let info_legacy = ProbeInfo {
            formats: legacy,
            format_only: HashSet::new(),
            dmabuf_version: 3,
            preferred_render_node: None,
        };
        assert!(info_legacy.supports_dmabuf(fourcc_xb24, 0));
    }

    #[test]
    fn read_format_table_ignores_and_preserves_shared_fd_offset() {
        use std::io::{Read, Seek};

        let fourcc_xb24 = u32::from_le_bytes(*b"XB24");
        let fourcc_ar24 = u32::from_le_bytes(*b"AR24");
        let mod_linear = 0u64;
        let mod_block = 0x0300_0000_00e0_8014u64;
        let expected = [(fourcc_xb24, mod_linear), (fourcc_ar24, mod_block)];
        let mut raw = Vec::new();
        for (fourcc, modifier) in expected {
            raw.extend_from_slice(&fourcc.to_ne_bytes());
            raw.extend_from_slice(&0u32.to_ne_bytes());
            raw.extend_from_slice(&modifier.to_ne_bytes());
        }
        assert_eq!(raw.len(), 32);

        let path =
            std::env::temp_dir().join(format!("bilinux-format-table-{}.bin", std::process::id()));
        std::fs::write(&path, &raw).unwrap();

        let mut orig = std::fs::File::open(&path).unwrap();
        let mut drain = [0u8; 32];
        orig.read_exact(&mut drain).unwrap();
        assert_eq!(orig.stream_position().unwrap(), 32);

        let dup = orig.try_clone().unwrap();
        let got = super::read_format_table(&dup, 32).unwrap();
        assert_eq!(got, expected);
        assert_eq!(orig.stream_position().unwrap(), 32);

        std::fs::remove_file(&path).unwrap();
    }
}
