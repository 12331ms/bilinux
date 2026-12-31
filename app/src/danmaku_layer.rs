//! Danmaku layer: VOD segment fetch (or live websocket events), worker
//! layout, and hand-off to the renderer.
//!
//! Not a GTK widget; nothing here drives video frames.
//!
//! A live source ([`DanmakuSource::Live`]) skips everything VOD-specific
//! (segments, prefetch, seek fetch, stash, libass) and feeds arrivals
//! through [`LiveFeed`] into an incremental [`Layouter`]; see [`LiveDm`].
//!
//! By default ([`DmRender::Overlay`]) the layout result goes to a
//! [`DanmakuOverlay`] widget above the video (no ASS, no fps filter), and this
//! layer keeps that widget's [`DmClock`] anchored to mpv. The libass fallback
//! (setting `ass` or `BILINUX_DM_RENDER=ass`, see [`resolve`]) writes an ASS
//! file for mpv `sub-add`/`sub-reload` and inserts the `@bilinux-dmfps` filter
//! from `fps_cap`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use bili_api::Client;
use bili_live::{EventQueue, LiveDanmaku, LiveDanmakuConfig, LiveDanmakuHandle, LiveScEvent};
use danmaku::{
    CachedMeasure, CompiledFilter, Danmaku, DanmakuStore, FilterCounts, Kind, LayoutConfig,
    Layouter, Placed, SEGMENT_MS, TextMeasure, WidthCache, segment_index,
};
use gtk4::glib;
use pango::prelude::FontMapExt;
use player::Player;

use crate::VideoPath;
use crate::danmaku_clock::{DmClock, SampleOutcome};
use crate::danmaku_feed;
use crate::danmaku_filter::{self, BlockRule};
use crate::danmaku_settings::{self, DanmakuSettings, FpsCap, RenderMode};
use crate::dm_emote_bank::DmEmoteBank;
use crate::live_danmaku::{
    ClockNow, FLOOD_TICKS_PER_SEC, LIVE_LEAD_US, LIVE_MIN_LEAD_US, LiveFeed, flood_batch,
    flood_count, layout_batch, parse_flood_rate,
};
use crate::runtime;
use crate::stats::Stats;
use crate::widgets::danmaku_overlay::{self, DanmakuOverlay, DmTrace, Pic};

const PREFETCH: Duration = Duration::from_secs(5);
const PREFETCH_LEAD_S: f64 = 60.0;
const FAIL_RETRY: Duration = Duration::from_secs(60);
/// Overlay mode: `time-pos` sampling period for the clock drift estimate.
const CLOCK_SAMPLE: Duration = Duration::from_millis(250);
/// Overlay mode: after a seek / stall end, anchor anyway when no video
/// frame arrives within this (audio only, decoder trouble).
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_millis(500);
/// While the seek bar is dragged, a target must stay unchanged this long
/// before its segment is requested (see [`SeekDebounce`]).
const SEEK_DWELL_MS: u64 = 150;
/// Live: after the queue wakes the drain loop, wait this long so one main
/// thread wake-up takes a batch (at most 10 per second).
const LIVE_BATCH: Duration = Duration::from_millis(100);
const _: () = {
    let lead_margin_us = LIVE_LEAD_US - LIVE_MIN_LEAD_US;
    assert!(
        lead_margin_us >= 0 && (lead_margin_us as u128) >= LIVE_BATCH.as_micros(),
        "LIVE_LEAD_US - LIVE_MIN_LEAD_US must cover LIVE_BATCH"
    );
    assert!(
        (LIVE_LEAD_US as f64) < danmaku_overlay::IDLE_PREFETCH_MS * 1000.0,
        "LIVE_LEAD_US must stay strictly below IDLE_PREFETCH_MS"
    );
    assert!(
        danmaku_overlay::IDLE_PREFETCH_MS < danmaku_overlay::LOOKAHEAD_MS,
        "IDLE_PREFETCH_MS must stay strictly below LOOKAHEAD_MS"
    );
    assert!(
        danmaku_overlay::LOOKAHEAD_MS < danmaku_overlay::KEEP_AHEAD_MS,
        "LOOKAHEAD_MS must stay strictly below KEEP_AHEAD_MS"
    );
};
/// Live: the width cache is replaced after this many comments, so distinct
/// texts of a long session cannot grow it without bound.
const LIVE_WIDTH_CACHE_SPAN: u64 = 4096;
/// Right-click hit test: extra logical pixels around each text box (a
/// scrolling comment moves while the pointer is pressed).
const HIT_SLOP_PX: f64 = 4.0;

pub(crate) const PLAY_W_DEFAULT: f64 = 1920.0;
const ASPECT_MIN: f64 = 0.25;
const ASPECT_MAX: f64 = 4.0;
const ASPECT_DEADBAND: f64 = 0.01;
const ASPECT_DEBOUNCE: Duration = Duration::from_millis(150);

pub(crate) fn play_w_for_aspect(aspect: f64, play_h: f64) -> f64 {
    if !(aspect.is_finite() && aspect > 0.0 && play_h.is_finite() && play_h > 0.0) {
        return PLAY_W_DEFAULT;
    }
    (play_h * aspect.clamp(ASPECT_MIN, ASPECT_MAX))
        .round()
        .max(1.0)
}

pub(crate) fn aspect_relayout_needed(cur: f64, next: f64) -> bool {
    cur <= 0.0 || ((next - cur) / cur).abs() > ASPECT_DEADBAND
}

fn same_non_aspect_cfg(a: &LayoutConfig, b: &LayoutConfig) -> bool {
    LayoutConfig {
        play_w: 0.0,
        ..a.clone()
    } == LayoutConfig {
        play_w: 0.0,
        ..b.clone()
    }
}

/// How danmaku reach the screen; fixed per page by [`resolve`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmRender {
    Ass,
    Overlay,
}

/// `BILINUX_DM_RENDER`: `ass`, `compat` or `auto` override the panel
/// setting; unset, empty or anything else follows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvRender {
    Unset,
    Auto,
    Compat,
    Ass,
}

impl EnvRender {
    /// Read once per page; an unknown value warns once per process.
    pub fn from_env() -> Self {
        let raw = std::env::var("BILINUX_DM_RENDER").ok();
        let env = Self::parse(raw.as_deref());
        if env == Self::Unset && raw.as_deref().is_some_and(|v| !v.is_empty()) {
            thread_local! {
                static WARNED: Cell<bool> = const { Cell::new(false) };
            }
            if !WARNED.with(|w| w.replace(true)) {
                tracing::warn!(
                    value = raw.as_deref().unwrap_or_default(),
                    "unknown BILINUX_DM_RENDER (ass|compat|auto); following the setting"
                );
            }
        }
        env
    }

    fn parse(v: Option<&str>) -> Self {
        match v {
            Some("ass") => Self::Ass,
            Some("compat") => Self::Compat,
            Some("auto") => Self::Auto,
            _ => Self::Unset,
        }
    }

    fn mode(self) -> Option<RenderMode> {
        match self {
            Self::Unset => None,
            Self::Auto => Some(RenderMode::Auto),
            Self::Compat => Some(RenderMode::Compat),
            Self::Ass => Some(RenderMode::Ass),
        }
    }
}

/// Why the page uses its path when that is not simply the setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathReason {
    /// The panel setting chose it.
    Setting,
    /// `BILINUX_DM_RENDER` chose the mode.
    Env,
    /// `--video-path offload|glarea`: no own video subsurface.
    VideoPathArg,
    /// The compositor lacks what the own subsurfaces need.
    Probe(String),
    /// `VideoView::new` failed; the page runs on the GLArea path.
    GlAreaFallback,
    /// libass was asked for on a live page; live always uses the overlay.
    LiveNoAss,
}

/// The danmaku / video path decision made once when a page is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderPlan {
    /// The panel setting at build time (the panel's "next video" hint
    /// compares against it).
    pub requested: RenderMode,
    pub env: EnvRender,
    /// The mode in effect: the environment variable, else the setting.
    pub mode: RenderMode,
    pub dm: DmRender,
    /// Whether the page asks for the own video subsurface.
    pub own_video: bool,
    pub reason: PathReason,
}

/// Decides a page's paths. `probe` checks the compositor for the own
/// subsurfaces; it is not called when the result cannot use them.
///
/// `live` pages have no libass path: `ass` (setting or environment) is
/// drawn as `auto` with [`PathReason::LiveNoAss`]; `mode` stays `ass`.
pub fn resolve(
    setting: RenderMode,
    env: EnvRender,
    video_path: VideoPath,
    live: bool,
    probe: impl FnOnce() -> Result<(), String>,
) -> RenderPlan {
    let (mode, mut reason) = match env.mode() {
        Some(mode) => (mode, PathReason::Env),
        None => (setting, PathReason::Setting),
    };
    let surface = video_path == VideoPath::Surface;
    let (dm, own_video) = match mode {
        RenderMode::Ass if live => {
            reason = PathReason::LiveNoAss;
            (DmRender::Overlay, surface && probe().is_ok())
        }
        // libass needs no danmaku layer: the video keeps its own subsurface.
        RenderMode::Ass => (DmRender::Ass, surface && probe().is_ok()),
        RenderMode::Compat => (DmRender::Overlay, false),
        RenderMode::Auto if !surface => {
            reason = PathReason::VideoPathArg;
            (DmRender::Overlay, false)
        }
        RenderMode::Auto => match probe() {
            Ok(()) => (DmRender::Overlay, true),
            Err(e) => {
                reason = PathReason::Probe(e);
                (DmRender::Overlay, false)
            }
        },
    };
    RenderPlan {
        requested: setting,
        env,
        mode,
        dm,
        own_video,
        reason,
    }
}

/// The path a page draws danmaku with when nothing covers the video (the
/// temporary GTK presentation while the OSD shows does not count).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivePath {
    Subsurface,
    GtkLayer,
    Libass,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusReason {
    Setting,
    Env,
    VideoPathArg,
    Probe,
    GlArea,
    RuntimeFailed,
    LiveNoAss,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathStatus {
    pub path: ActivePath,
    pub reason: StatusReason,
}

impl From<&PathReason> for StatusReason {
    fn from(r: &PathReason) -> Self {
        match r {
            PathReason::Setting => Self::Setting,
            PathReason::Env => Self::Env,
            PathReason::VideoPathArg => Self::VideoPathArg,
            PathReason::Probe(_) => Self::Probe,
            PathReason::GlAreaFallback => Self::GlArea,
            PathReason::LiveNoAss => Self::LiveNoAss,
        }
    }
}

/// `own_active`: the overlay still has its danmaku subsurface;
/// `own_lost`: it had one and lost it at runtime.
fn path_status(plan: &RenderPlan, overlay: Option<(bool, bool)>) -> PathStatus {
    let path = match (plan.dm, overlay) {
        (DmRender::Ass, _) => ActivePath::Libass,
        (DmRender::Overlay, Some((true, _))) => ActivePath::Subsurface,
        (DmRender::Overlay, Some((false, true))) => {
            return PathStatus {
                path: ActivePath::GtkLayer,
                reason: StatusReason::RuntimeFailed,
            };
        }
        (DmRender::Overlay, _) => ActivePath::GtkLayer,
    };
    PathStatus {
        path,
        reason: (&plan.reason).into(),
    }
}

pub enum DanmakuSource {
    Network {
        client: Client,
        cid: u64,
    },
    File(Vec<Danmaku>),
    /// A live room; `room_id` is the long id.
    Live {
        client: Client,
        room_id: u64,
    },
}

/// What a live layout job does with its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LiveJob {
    /// New arrivals: appended to the window.
    Batch,
    /// Every kept input again with a new config: replaces the window.
    Relayout,
}

/// Whether a finished live layout job may be applied: same generation (no
/// file change since it started). A job that lands while off still applies.
fn live_job_current(job_gen: u64, gen_now: u64) -> bool {
    job_gen == gen_now
}

/// Receives each drained live batch (arrival order) for the chat list.
pub type LiveChatSink = Rc<dyn Fn(&[bili_live::LiveDanmakuEvent])>;

/// Receives each drained Super Chat batch (arrival order). Attached and
/// detached together with the [`LiveChatSink`].
pub type LiveScSink = Rc<dyn Fn(&[LiveScEvent])>;

/// Resolves once either queue is non-empty or closed.
async fn wait_either(dm: &EventQueue, sc: &EventQueue<LiveScEvent>) {
    let dm = dm.wait();
    let sc = sc.wait();
    let mut dm = std::pin::pin!(dm);
    let mut sc = std::pin::pin!(sc);
    std::future::poll_fn(|cx| {
        if dm.as_mut().poll(cx).is_ready() || sc.as_mut().poll(cx).is_ready() {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
}

/// The live drain loop runs while on-video danmaku are on or a chat sink
/// is attached (and the layer is alive).
fn live_drain_wanted(alive: bool, enabled: bool, has_sink: bool) -> bool {
    alive && (enabled || has_sink)
}

/// What to do with the drain loop after `enabled` / the sink changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrainChange {
    /// Already in the wanted state: a running loop keeps its queue.
    Keep,
    /// Not running → running: discard the backlog, then start.
    Start,
    /// Running → not running: stop (zero wakeups).
    Stop,
}

fn live_drain_change(running: bool, wanted: bool) -> DrainChange {
    match (running, wanted) {
        (false, true) => DrainChange::Start,
        (true, false) => DrainChange::Stop,
        _ => DrainChange::Keep,
    }
}

/// Where one drained batch goes: `(sink, on-video layout)`. The sink sees
/// every batch; the layout only while on-video danmaku are on.
fn live_batch_route(enabled: bool, has_sink: bool) -> (bool, bool) {
    (has_sink, enabled)
}

/// Debug line per SC batch: counts and price tiers only (never the text,
/// name, uid or avatar).
fn log_sc_batch(batch: &[LiveScEvent], to_sink: bool) {
    if !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    let mut tiers = [0u32; 6];
    let mut deleted = 0usize;
    for ev in batch {
        match ev {
            LiveScEvent::Add(sc) => {
                tiers[usize::from(crate::live_sc::price_tier(sc.price)) - 1] += 1;
            }
            LiveScEvent::Delete(ids) => deleted += ids.len(),
        }
    }
    tracing::debug!(
        events = batch.len(),
        ?tiers,
        deleted,
        to_sink,
        "live super chat batch"
    );
}

/// Live source state (main thread). The websocket worker runs on tokio and
/// only fills `queue`; the drain loop takes it in batches while danmaku
/// are on or a chat sink is attached, and at most one layout job runs on
/// the blocking pool.
struct LiveDm {
    room_id: u64,
    /// Dropping it cancels the worker (closes the websocket and the queue).
    handle: RefCell<Option<LiveDanmakuHandle>>,
    /// `BILINUX_LIVE_DM_FLOOD` producer in place of the worker.
    flood: RefCell<Option<FloodTask>>,
    queue: EventQueue,
    /// Super Chats; drained in the same loop, only handed to `sc_sink`.
    sc_queue: EventQueue<LiveScEvent>,
    feed: RefCell<LiveFeed>,
    /// `None` while a batch job holds it.
    layouter: RefCell<Option<Layouter>>,
    /// Bumped by a new file and by toggling; older job results are dropped.
    gen_: Cell<u64>,
    busy: Cell<bool>,
    /// Settings changed: relayout the kept input before the next batch.
    relayout: Cell<bool>,
    /// Aspect-only changes seed new lanes without replacing the window.
    aspect_only: Cell<bool>,
    drain: RefCell<Option<glib::JoinHandle<()>>>,
    /// Bumped by every drain loop start / stop.
    drain_gen: Cell<u64>,
    /// Queued while the drain loop was stopped, discarded on its start.
    dropped_disabled: Cell<u64>,
    /// Chat list consumer; keeps the drain loop running while set.
    chat_sink: RefCell<Option<LiveChatSink>>,
    /// Super Chat consumer, set together with `chat_sink`.
    sc_sink: RefCell<Option<LiveScSink>>,
    /// SC events discarded: backlog on a drain start, or drained without a
    /// sink (on-video danmaku on, no chat panel).
    sc_dropped: Cell<u64>,
    /// Drained while on-video danmaku were off (sink only).
    chat_only: Cell<u64>,
    width_cache: RefCell<Arc<WidthCache>>,
    /// `received` count when `width_cache` was last replaced.
    width_cache_from: Cell<u64>,
    client: Client,
    emote_bank: Arc<DmEmoteBank>,
}

impl LiveDm {
    fn new(client: Client, room_id: u64, cfg: LayoutConfig) -> Self {
        // The viewer's echoed comments get the own frame (read once: an
        // identity switch pops the live page).
        let own_uid = client.viewer_mid().and_then(|m| u64::try_from(m).ok());
        let (handle, flood, queue, sc_queue) = if let Some(rate) = flood_rate_from_env() {
            let queue = EventQueue::new(bili_live::DEFAULT_CAPACITY);
            tracing::info!(rate, "live danmaku flood");
            // No SC producer in the flood; an empty queue keeps one code path.
            let sc_queue = EventQueue::with_capacity(bili_live::SC_CAPACITY);
            (
                None,
                Some(FloodTask::spawn(queue.clone(), rate)),
                queue,
                sc_queue,
            )
        } else {
            let (handle, queue, sc_queue) = LiveDanmaku::spawn(
                runtime::handle().handle(),
                client.clone(),
                room_id,
                LiveDanmakuConfig::default(),
            );
            tracing::info!(room_id, "live danmaku worker started");
            (Some(handle), None, queue, sc_queue)
        };
        Self {
            room_id,
            handle: RefCell::new(handle),
            flood: RefCell::new(flood),
            queue,
            sc_queue,
            feed: RefCell::new(LiveFeed::new(own_uid)),
            layouter: RefCell::new(Some(Layouter::new(cfg))),
            gen_: Cell::new(0),
            busy: Cell::new(false),
            relayout: Cell::new(false),
            aspect_only: Cell::new(false),
            drain: RefCell::new(None),
            drain_gen: Cell::new(0),
            dropped_disabled: Cell::new(0),
            chat_sink: RefCell::new(None),
            sc_sink: RefCell::new(None),
            sc_dropped: Cell::new(0),
            chat_only: Cell::new(0),
            width_cache: RefCell::new(Arc::new(WidthCache::default())),
            width_cache_from: Cell::new(0),
            client,
            emote_bank: Arc::new(DmEmoteBank::new()),
        }
    }

    fn stop_drain(&self) {
        self.drain_gen.set(self.drain_gen.get().wrapping_add(1));
        let handle = self.drain.borrow_mut().take();
        if let Some(h) = handle {
            h.abort();
        }
    }

    /// The width cache for the next job, replaced every
    /// [`LIVE_WIDTH_CACHE_SPAN`] comments.
    fn width_cache(&self) -> Arc<WidthCache> {
        let received = self.feed.borrow().counts().received;
        if received.saturating_sub(self.width_cache_from.get()) >= LIVE_WIDTH_CACHE_SPAN {
            self.width_cache_from.set(received);
            *self.width_cache.borrow_mut() = Arc::new(WidthCache::default());
        }
        Arc::clone(&self.width_cache.borrow())
    }
}

/// `BILINUX_LIVE_DM_FLOOD=<events per second>`, read once: a synthetic
/// producer replaces the websocket worker (diagnostics only).
fn flood_rate_from_env() -> Option<u32> {
    static RATE: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *RATE.get_or_init(|| {
        let value = std::env::var("BILINUX_LIVE_DM_FLOOD").ok()?;
        if value.trim().is_empty() {
            return None;
        }
        let rate = parse_flood_rate(&value);
        if rate.is_none() {
            tracing::warn!(
                max = crate::live_danmaku::FLOOD_MAX_RATE,
                "BILINUX_LIVE_DM_FLOOD is not a rate in 1..=max; ignored"
            );
        }
        rate
    })
}

/// Synthetic live danmaku on tokio: one [`flood_batch`] per tick into the
/// same kind of queue the worker fills. Dropping it stops the task and
/// closes the queue, like dropping the worker handle.
struct FloodTask {
    task: tokio::task::AbortHandle,
    queue: EventQueue,
}

impl FloodTask {
    fn spawn(queue: EventQueue, rate: u32) -> Self {
        let producer = queue.clone();
        let task = runtime::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1) / FLOOD_TICKS_PER_SEC);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut seq = 0u64;
            let mut n = 0u64;
            loop {
                tick.tick().await;
                let count = flood_count(rate, n);
                producer.push_batch(flood_batch(seq, count, Instant::now()));
                seq += count as u64;
                n += 1;
            }
        })
        .abort_handle();
        Self { task, queue }
    }
}

impl Drop for FloodTask {
    fn drop(&mut self) {
        self.task.abort();
        self.queue.close();
    }
}

/// A layout result held until the stream's `FileLoaded`.
struct Stash {
    seq: u64,
    out: Rendered,
}

/// What a finished layout hands to the renderer. Both keep the placed
/// items for [`DanmakuLayer::hit_test`].
enum Rendered {
    Overlay(Arc<[Placed]>, LayoutConfig),
    Ass(String, Vec<Placed>, LayoutConfig),
}

fn normalize_start_pos(pos: f64) -> f64 {
    if pos.is_finite() { pos.max(0.0) } else { 0.0 }
}

/// The layout result last handed to the renderer (what is on screen).
struct Shown {
    items: Arc<[Placed]>,
    cfg: LayoutConfig,
    max_dur_ms: u32,
}

/// What `FileLoaded` does with the layout state (see [`load_action`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoadAction {
    /// Hand the stashed layout to the renderer.
    ApplyStash,
    /// Lay out the stored items again.
    Layout,
    Nothing,
}

#[derive(Debug, Clone, Copy)]
struct LoadState {
    /// `FileLoaded` was already seen for this cid (same-cid reload).
    was_ready: bool,
    /// A stash exists and its generation is current.
    fresh_stash: bool,
    /// A layout (or apply) is in flight.
    busy: bool,
    has_items: bool,
    /// The fixture was just inserted into the store.
    inserted: bool,
    render: DmRender,
}

/// Decision on `FileLoaded` while danmaku are enabled.
fn load_action(s: LoadState) -> LoadAction {
    if s.fresh_stash && !s.busy {
        return LoadAction::ApplyStash;
    }
    if !s.has_items {
        return LoadAction::Nothing;
    }
    if !s.was_ready {
        // First `FileLoaded` of this cid. A layout in flight holds the
        // latest generation and applies itself now that the file is ready.
        return if s.busy {
            LoadAction::Nothing
        } else {
            LoadAction::Layout
        };
    }
    // Same-cid reload: libass lost its track with the old file; the overlay
    // keeps its items.
    if s.inserted || s.render == DmRender::Ass {
        LoadAction::Layout
    } else {
        LoadAction::Nothing
    }
}

pub struct DanmakuLayer {
    player: Arc<Player>,
    client: Option<Client>,
    cid: Cell<u64>,
    store: RefCell<DanmakuStore>,
    enabled: Cell<bool>,
    /// Playing / stall / first-frame state; drives the overlay clock
    /// through [`clock_step`].
    flags: Cell<ClockFlags>,
    /// Bumped whenever a first-frame wait starts or ends, so callbacks of
    /// an older wait do nothing.
    wait_gen: Cell<u64>,
    /// [`FIRST_FRAME_TIMEOUT`] fallback of the current wait.
    wait_timeout: RefCell<Option<glib::SourceId>>,
    sid: Cell<Option<i64>>,
    fetching: RefCell<HashSet<u32>>,
    failed: RefCell<HashMap<u32, Instant>>,
    layout_gen: Cell<u64>,
    layout_busy: Cell<bool>,
    layout_dirty: Cell<bool>,
    /// A queued VOD relayout only changed the virtual frame width.
    layout_preserve_live: Cell<bool>,
    /// mpv sent `FileLoaded` for the current cid's stream. Until then a
    /// finished layout goes to `stash` instead of the renderer: the clock
    /// still follows the previous file (part switch) or no video is shown
    /// yet (first open). Cleared only by [`Self::reset_cid`]; a same-cid
    /// reload (CDN fallback, quality) keeps it.
    file_ready: Cell<bool>,
    /// Layout finished before `file_ready`; applied on `FileLoaded` if its
    /// generation is still current.
    stash: RefCell<Option<Stash>>,
    /// Expected start position (s, >= 0) of the current VOD cid, used for
    /// pre-`FileLoaded` distance-field prewarm.
    start_pos_s: Cell<f64>,
    prefetch_id: RefCell<Option<glib::SourceId>>,
    /// Seek-command segment fetch state ([`Self::seek_target`]).
    seek: Cell<SeekDebounce>,
    /// [`SEEK_DWELL_MS`] timer of a deferred drag target.
    seek_timer: RefCell<Option<glib::SourceId>>,
    /// Currently inserted `@bilinux-dmfps:fps=N`, or `None` if no filter.
    fps_filter: Cell<Option<u32>>,
    settings: RefCell<DanmakuSettings>,
    /// Bottom band kept clear for a shown CC / AI subtitle (fraction of the
    /// video height, 0.0 = none); overlay path only ([`Self::set_subtitle_band`]).
    subtitle_band: Cell<f64>,
    /// Monitor refresh in Hz; `0.0` means unknown (headless / not yet mapped).
    display_hz: Cell<f64>,
    container_fps: Cell<f64>,
    ass_path: PathBuf,
    stats: Arc<Stats>,
    fixture: Option<Vec<Danmaku>>,
    alive: Arc<AtomicBool>,
    width_cache: Arc<WidthCache>,
    plan: RenderPlan,
    /// Overlay mode only.
    overlay: RefCell<Option<DanmakuOverlay>>,
    frame_play_w: Cell<Option<f64>>,
    pending_play_w: Cell<Option<f64>>,
    aspect_timer: RefCell<Option<glib::SourceId>>,
    clock: Rc<RefCell<DmClock>>,
    sample_id: RefCell<Option<glib::SourceId>>,
    trace: Option<Rc<DmTrace>>,
    /// Live source only.
    live: Option<LiveDm>,
    /// VOD block rules (the local list; see [`danmaku_filter`]). Empty for
    /// live.
    block_rules: RefCell<Vec<BlockRule>>,
    /// [`Self::block_rules`] plus the settings' type switches and level,
    /// applied before layout on the blocking pool.
    filter: RefCell<Arc<CompiledFilter>>,
    /// Last layout handed to the renderer, for [`Self::hit_test`].
    shown: RefCell<Option<Shown>>,
}

impl Drop for DanmakuLayer {
    fn drop(&mut self) {
        tracing::debug!("danmaku layer dropped");
    }
}

impl DanmakuLayer {
    pub fn new(
        player: Arc<Player>,
        stats: Arc<Stats>,
        source: DanmakuSource,
        plan: RenderPlan,
    ) -> Rc<Self> {
        let render = plan.dm;
        let (client, cid, fixture, live) = match source {
            DanmakuSource::Network { client, cid } => (Some(client), cid, None, None),
            DanmakuSource::File(items) => (None, 0, Some(items), None),
            DanmakuSource::Live { client, room_id } => (None, 0, None, Some((client, room_id))),
        };
        debug_assert!(
            live.is_none() || render == DmRender::Overlay,
            "live danmaku have no libass path"
        );
        // Live never writes one; the name only keeps teardown off another
        // page's file.
        let ass_path = match &live {
            Some((_, room_id)) => ass_dir().join(format!("dm-live-{room_id}.ass")),
            None => ass_path_for(cid),
        };
        if let Err(e) = std::fs::create_dir_all(ass_dir()) {
            tracing::warn!(error = %e, "cannot create danmaku runtime dir");
        }
        let settings = danmaku_settings::load(&danmaku_settings::settings_path());
        let enabled = settings.enabled;
        // Live danmaku are never filtered (not in scope); VOD reads the
        // local rule file once per page.
        let block_rules = if live.is_some() {
            Vec::new()
        } else {
            danmaku_filter::load(&danmaku_filter::rules_path())
        };
        let filter = Arc::new(CompiledFilter::new(&danmaku_filter::filter_rules(
            &block_rules,
            &settings,
        )));
        let live =
            live.map(|(client, room_id)| LiveDm::new(client, room_id, settings.layout_config()));
        stats.set_dm(enabled);
        stats.set_live_dm(live.is_some());
        let trace = if render == DmRender::Overlay {
            stats.set_dm_overlay(true);
            tracing::info!("danmaku render: overlay");
            DmTrace::from_env()
        } else {
            tracing::info!("danmaku render: libass fallback");
            None
        };
        let this = Rc::new(Self {
            player,
            client,
            cid: Cell::new(cid),
            store: RefCell::new(DanmakuStore::default()),
            enabled: Cell::new(enabled),
            flags: Cell::new(ClockFlags::default()),
            wait_gen: Cell::new(0),
            wait_timeout: RefCell::new(None),
            sid: Cell::new(None),
            fetching: RefCell::new(HashSet::new()),
            failed: RefCell::new(HashMap::new()),
            layout_gen: Cell::new(0),
            layout_busy: Cell::new(false),
            layout_dirty: Cell::new(false),
            layout_preserve_live: Cell::new(false),
            file_ready: Cell::new(false),
            stash: RefCell::new(None),
            start_pos_s: Cell::new(0.0),
            prefetch_id: RefCell::new(None),
            seek: Cell::new(SeekDebounce::default()),
            seek_timer: RefCell::new(None),
            fps_filter: Cell::new(None),
            display_hz: Cell::new(0.0),
            container_fps: Cell::new(0.0),
            ass_path,
            stats,
            fixture,
            alive: Arc::new(AtomicBool::new(true)),
            width_cache: Arc::new(WidthCache::default()),
            settings: RefCell::new(settings),
            subtitle_band: Cell::new(0.0),
            plan,
            overlay: RefCell::new(None),
            frame_play_w: Cell::new(None),
            pending_play_w: Cell::new(None),
            aspect_timer: RefCell::new(None),
            clock: Rc::new(RefCell::new(DmClock::new())),
            sample_id: RefCell::new(None),
            trace,
            live,
            block_rules: RefCell::new(block_rules),
            filter: RefCell::new(filter),
            shown: RefCell::new(None),
        });
        this.sync_live_drain();
        this
    }

    /// Overlay mode: the widget that draws the layout result.
    pub fn attach_overlay(self: &Rc<Self>, overlay: &DanmakuOverlay) {
        overlay.set_clock(Rc::clone(&self.clock));
        overlay.set_trace(self.trace.clone());
        if let Some(live) = &self.live {
            overlay.set_emote_bank(Some(Arc::clone(&live.emote_bank)));
        }
        overlay.set_enabled(self.enabled.get());
        overlay.set_playing(self.clock_running());
        let hz = self.display_hz.get();
        if hz > 0.0 {
            overlay.set_display_hz(hz);
        }
        *self.overlay.borrow_mut() = Some(overlay.clone());
        overlay.set_cover_letterbox(self.cover_letterbox_active());
        let weak = Rc::downgrade(self);
        overlay.set_on_aspect_changed(Some(Rc::new(move |aspect, discrete| {
            if let Some(this) = weak.upgrade() {
                this.set_frame_aspect(aspect, discrete);
            }
        })));
    }

    fn set_frame_aspect(self: &Rc<Self>, aspect: f64, discrete: bool) {
        if self.plan.dm != DmRender::Overlay
            || !self.alive.load(Ordering::Acquire)
            || !aspect.is_finite()
            || aspect <= 0.0
        {
            return;
        }
        let play_h = self.settings.borrow().layout_config().play_h;
        let next = play_w_for_aspect(aspect, play_h);
        let current = self.frame_play_w.get();
        if current.is_some_and(|cur| !aspect_relayout_needed(cur, next)) {
            self.cancel_aspect_timer();
            return;
        }
        if !discrete
            && current.is_some()
            && self.pending_play_w.get() == Some(next)
            && self.aspect_timer.borrow().is_some()
        {
            return;
        }
        self.cancel_aspect_timer();
        if discrete || current.is_none() {
            self.apply_frame_play_w(next);
            return;
        }
        self.pending_play_w.set(Some(next));
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(ASPECT_DEBOUNCE, move || {
            let Some(this) = weak.upgrade() else {
                return;
            };
            // This one-shot source is finishing; do not remove its id.
            this.aspect_timer.borrow_mut().take();
            if let Some(next) = this.pending_play_w.take()
                && this.alive.load(Ordering::Acquire)
            {
                this.apply_frame_play_w(next);
            }
        });
        *self.aspect_timer.borrow_mut() = Some(id);
    }

    fn apply_frame_play_w(self: &Rc<Self>, next: f64) {
        let old = self
            .frame_play_w
            .replace(Some(next))
            .unwrap_or(PLAY_W_DEFAULT);
        if aspect_relayout_needed(old, next)
            && (self.live.is_some()
                || self.layout_busy.get()
                || self.shown.borrow().is_some()
                || self.stash.borrow().is_some()
                || !self.store.borrow().items().is_empty())
        {
            self.request_aspect_relayout();
        }
    }

    fn cancel_aspect_timer(&self) {
        self.pending_play_w.set(None);
        let timer = self.aspect_timer.borrow_mut().take();
        if let Some(id) = timer {
            id.remove();
        }
    }

    fn overlay(&self) -> Option<DanmakuOverlay> {
        self.overlay.borrow().clone()
    }

    pub fn render(&self) -> DmRender {
        self.plan.dm
    }

    pub fn cover_letterbox_active(&self) -> bool {
        self.plan.dm == DmRender::Overlay && self.settings.borrow().cover_letterbox
    }

    pub fn plan(&self) -> &RenderPlan {
        &self.plan
    }

    /// The path in use now (read when the settings panel opens).
    pub fn path_status(&self) -> PathStatus {
        let overlay = self.overlay().map(|o| (o.own_supported(), o.own_lost()));
        path_status(&self.plan, overlay)
    }

    pub fn settings(&self) -> DanmakuSettings {
        self.settings.borrow().clone()
    }

    pub fn apply_settings(self: &Rc<Self>, new: DanmakuSettings) {
        let new = new.clamp();
        let old = self.settings.replace(new.clone());
        let block_changed =
            old.block_types() != new.block_types() || old.block_level != new.block_level;
        if block_changed {
            // Recompile before any relayout triggered below.
            self.compile_filter();
        }
        if old.cover_letterbox != new.cover_letterbox
            && self.plan.dm == DmRender::Overlay
            && let Some(overlay) = self.overlay()
        {
            overlay.set_cover_letterbox(new.cover_letterbox);
        }
        if old.enabled != new.enabled {
            self.apply_enabled(new.enabled);
        }
        if old.fps_cap != new.fps_cap {
            self.sync_fps_filter();
        }
        // A reset may change both the frame and appearance/filter. A full
        // relayout wins over an aspect-only job queued by the frame change.
        if block_changed
            || old.opacity_pct != new.opacity_pct
            || old.font_scale_pct != new.font_scale_pct
            || old.scroll_ms != new.scroll_ms
            || old.border != new.border
            || old.bold != new.bold
            || old.area != new.area
        {
            self.request_layout();
        }
    }

    /// The local block rules in effect.
    pub fn block_rules(&self) -> Vec<BlockRule> {
        self.block_rules.borrow().clone()
    }

    /// Subscribe to concurrent and cumulative viewer counts from the live websocket worker.
    pub fn live_audience(&self) -> Option<tokio::sync::watch::Receiver<bili_live::LiveAudience>> {
        self.live
            .as_ref()?
            .handle
            .borrow()
            .as_ref()
            .map(|h| h.audience())
    }

    /// Whether this layer shows live danmaku (never filtered).
    pub fn is_live(&self) -> bool {
        self.live.is_some()
    }

    /// The session client of a network VOD source (`None` for live and
    /// `--dm-file`): the block list's cloud writes use it.
    pub fn client(&self) -> Option<Client> {
        self.client.clone()
    }

    /// Danmaku are shown (the `d` switch).
    pub fn is_enabled(&self) -> bool {
        self.enabled.get()
    }

    /// The video position (s) a comment posted now belongs to: the overlay
    /// clock while it runs (what is on screen), else one `time-pos` read
    /// (libass path, danmaku off). Never negative; 0 when unknown.
    pub fn send_position_s(&self) -> f64 {
        let clocked = self.plan.dm == DmRender::Overlay
            && self.enabled.get()
            && self.overlay.borrow().is_some();
        let pos = if clocked {
            self.clock.borrow().pos_at(glib::monotonic_time())
        } else {
            self.player.get::<f64>("time-pos").unwrap_or(0.0)
        };
        if pos.is_finite() { pos.max(0.0) } else { 0.0 }
    }

    /// Inserts the viewer's just-posted comment for part `cid` and lays out
    /// again (no segment is marked loaded or fetched). `false` when the
    /// page moved to another part meanwhile, for live / fixture sources,
    /// or when the id is already stored.
    pub(crate) fn insert_own(self: &Rc<Self>, cid: u64, item: Danmaku) -> bool {
        if self.live.is_some() || self.fixture.is_some() || cid != self.cid.get() {
            return false;
        }
        if !self.store.borrow_mut().insert_one(item) {
            return false;
        }
        self.request_layout();
        true
    }

    /// Replaces the block rules (stored items only; no segment is fetched
    /// again). Lays out again only when what matches changed: a cloud id
    /// or a note does not. The caller saves the rule file. Live sources
    /// ignore it.
    pub fn set_block_rules(self: &Rc<Self>, rules: Vec<BlockRule>) {
        if self.live.is_some() {
            return;
        }
        let matching = {
            let settings = self.settings.borrow();
            danmaku_filter::filter_rules(&self.block_rules.borrow(), &settings)
                != danmaku_filter::filter_rules(&rules, &settings)
        };
        *self.block_rules.borrow_mut() = rules;
        if matching {
            self.set_filter();
        }
    }

    /// Recompiles the filter from the rules and settings, then relayouts.
    fn set_filter(self: &Rc<Self>) {
        self.compile_filter();
        self.request_layout();
    }

    fn compile_filter(&self) {
        if self.live.is_some() {
            return;
        }
        let rules =
            danmaku_filter::filter_rules(&self.block_rules.borrow(), &self.settings.borrow());
        let filter = CompiledFilter::new(&rules);
        tracing::debug!(
            rules = rules.rules.len(),
            invalid = filter.invalid_regexes().len(),
            noop = filter.is_noop(),
            "danmaku filter"
        );
        *self.filter.borrow_mut() = Arc::new(filter);
    }

    /// Record the expected start position (s) for pre-`FileLoaded`
    /// distance-field prewarm (0 for normal start, resume / `?t=` otherwise).
    pub fn set_start_pos(&self, pos_s: f64) {
        self.start_pos_s.set(normalize_start_pos(pos_s));
    }

    /// Records the layout handed to the renderer; returns the shared items.
    fn remember_shown(&self, items: Arc<[Placed]>, cfg: &LayoutConfig) -> Arc<[Placed]> {
        *self.shown.borrow_mut() = Some(Shown {
            max_dur_ms: max_duration_ms(&items, cfg),
            items: Arc::clone(&items),
            cfg: cfg.clone(),
        });
        items
    }

    /// The comment drawn under `(x, y)` (overlay logical coordinates) now,
    /// with `pic` the picture rectangle in the same coordinates. Topmost
    /// (last drawn) wins. `None` when danmaku are off, for live sources, or
    /// nothing is there. Video time comes from the overlay clock, or from
    /// one `time-pos` read on the libass path.
    pub fn hit_test(&self, pic: Pic, x: f64, y: f64) -> Option<Danmaku> {
        if !self.enabled.get() || self.live.is_some() {
            return None;
        }
        let pos_s = match self.plan.dm {
            DmRender::Overlay => self.clock.borrow().pos_at(glib::monotonic_time()),
            DmRender::Ass => self.player.get::<f64>("time-pos").ok()?,
        };
        let shown = self.shown.borrow();
        let shown = shown.as_ref()?;
        let p = hit_placed(&shown.items, &shown.cfg, shown.max_dur_ms, pic, pos_s, x, y)?;
        self.store.borrow().get(p.time_ms, p.id).cloned()
    }

    /// A CC / AI subtitle track is shown (`true`) or not: the overlay
    /// layout keeps [`player::subtitle_band_fraction`] at the bottom clear
    /// (R11). Re-lays out once per change, like a settings change. The
    /// libass fallback is unchanged: there mpv itself keeps the subtitle
    /// (secondary track) on top of the danmaku track.
    pub fn set_subtitle_band(self: &Rc<Self>, shown: bool) {
        if self.plan.dm != DmRender::Overlay || self.live.is_some() {
            return;
        }
        let band = if shown {
            player::subtitle_band_fraction()
        } else {
            0.0
        };
        if self.subtitle_band.replace(band) != band {
            tracing::debug!(band, "danmaku subtitle band");
            self.request_layout();
        }
    }

    /// The layout config: the saved settings plus the subtitle band.
    fn layout_config(&self) -> LayoutConfig {
        LayoutConfig {
            bottom_reserve: self.subtitle_band.get(),
            play_w: match self.plan.dm {
                DmRender::Overlay => self.frame_play_w.get().unwrap_or(PLAY_W_DEFAULT),
                DmRender::Ass => PLAY_W_DEFAULT,
            },
            ..self.settings.borrow().layout_config()
        }
    }

    fn persist(&self) {
        if let Err(e) =
            danmaku_settings::save(&danmaku_settings::settings_path(), &self.settings.borrow())
        {
            tracing::warn!(error = %e, "cannot save danmaku settings");
        }
    }

    pub fn teardown(&self) {
        self.alive.store(false, Ordering::Release);
        self.cancel_aspect_timer();
        self.teardown_live();
        self.stash.borrow_mut().take();
        self.shown.borrow_mut().take();
        self.stop_prefetch();
        self.cancel_seek_fetch();
        self.stop_sampler();
        self.cancel_wait();
        if let Some(overlay) = self.overlay.borrow_mut().take() {
            overlay.teardown();
        }
        if let Some(trace) = &self.trace {
            trace.flush();
        }
        self.remove_track();
        let _ = std::fs::remove_file(&self.ass_path);
    }

    pub fn toggle(self: &Rc<Self>) {
        self.set_enabled(!self.enabled.get());
    }

    pub fn set_enabled(self: &Rc<Self>, on: bool) {
        if self.settings.borrow().enabled == on && self.enabled.get() == on {
            return;
        }
        self.settings.borrow_mut().enabled = on;
        self.apply_enabled(on);
        self.persist();
    }

    fn apply_enabled(self: &Rc<Self>, on: bool) {
        if self.enabled.replace(on) == on {
            return;
        }
        self.stats.set_dm(on);
        if self.plan.dm == DmRender::Overlay {
            if on {
                self.reanchor("enable");
            }
            if let Some(overlay) = self.overlay() {
                overlay.set_enabled(on);
            }
            self.sync_sampler();
        } else if let Err(e) = self.player.set("sub-visibility", on) {
            tracing::warn!(error = %e, "cannot set sub-visibility");
        }
        self.sync_fps_filter();
        if let Some(live) = &self.live {
            // Like VOD, comments still on screen survive a toggle; only
            // arrivals while off are lost.
            if on {
                live.feed
                    .borrow_mut()
                    .restart_accept(self.clock_running(), glib::monotonic_time());
                self.live_show_window();
                self.sync_live_drain();
                self.live_pump();
            } else {
                self.sync_live_drain();
            }
        } else if on {
            self.fetch_around_playhead(false, "enable");
            self.start_prefetch();
            if !self.store.borrow().items().is_empty() {
                self.request_layout();
            }
        } else {
            self.stop_prefetch();
        }
        tracing::info!(on, "danmaku toggled");
    }

    pub fn set_playing(self: &Rc<Self>, playing: bool) {
        self.update_playing(
            Trigger::Play(playing),
            if playing { "resume" } else { "pause" },
        );
    }

    /// `trigger` sets `playing` (pause / resume, or `FileLoaded`).
    fn update_playing(self: &Rc<Self>, trigger: Trigger, reason: &str) {
        self.step_clock(trigger, reason, None);
        if self.flags.get().playing {
            self.start_prefetch();
        } else {
            self.stop_prefetch();
        }
    }

    /// mpv `speed` was just set by the app: smoothly update the running clock's
    /// rate at its current extrapolated position (no pause, no jump). A held /
    /// frozen clock reads `speed` when it runs again.
    pub fn on_speed_changed(&self) {
        if self.clock_running() {
            self.change_rate("speed");
        }
    }

    /// mpv entered (`true`) or left (`false`) `paused-for-cache`. Overlay
    /// mode freezes the clock at its extrapolated position while stalled
    /// (mpv reports the stall late, so `time-pos` is already behind); the
    /// libass fallback follows video pts and needs nothing.
    pub fn on_cache_stall(self: &Rc<Self>, stalled: bool) {
        if self.flags.get().stalled == stalled {
            return;
        }
        tracing::debug!(stalled, "danmaku cache stall");
        self.step_clock(
            Trigger::Stall(stalled),
            if stalled { "cache" } else { "cache-resume" },
            None,
        );
    }

    /// Whether the overlay clock advances (see [`ClockFlags::running`]).
    fn clock_running(&self) -> bool {
        self.flags.get().running()
    }

    /// The single entry point for clock state changes: updates the flags
    /// and, in overlay mode, freezes, resumes from a freeze, re-anchors or
    /// starts a first-frame wait (see [`clock_step`]), then starts or stops
    /// the overlay tick and the 250 ms sampler. Any step ends a pending
    /// first-frame wait. `at` is the first video frame's anchor; `None`
    /// reads `time-pos` now.
    fn step_clock(self: &Rc<Self>, trigger: Trigger, reason: &str, at: Option<FrameAnchor>) {
        let (flags, action) = clock_step(self.flags.get(), trigger);
        if action == ClockAction::Keep {
            return;
        }
        self.flags.set(flags);
        if let Some(live) = &self.live {
            // Arrivals count from the moment the clock runs (PRD L2a).
            live.feed
                .borrow_mut()
                .set_running(flags.running(), glib::monotonic_time());
        }
        if self.plan.dm != DmRender::Overlay {
            return;
        }
        self.cancel_wait();
        match action {
            ClockAction::Keep => {}
            ClockAction::Freeze | ClockAction::Hold => self.freeze_clock(reason),
            ClockAction::ResumeFromFreeze => self.resume_clock(reason, at),
            ClockAction::Reanchor => self.reanchor_at(reason, at),
            ClockAction::WaitFirstFrame => self.wait_first_frame(reason),
        }
        if let Some(overlay) = self.overlay() {
            overlay.set_playing(self.clock_running());
        }
        self.sync_sampler();
    }

    /// Overlay mode: hold the clock (frozen position after a stall, else
    /// `time-pos`, paused) until the video widget shows its next frame, or
    /// [`FIRST_FRAME_TIMEOUT`]. `flags.wait_frame` is already set.
    fn wait_first_frame(self: &Rc<Self>, reason: &str) {
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        if self.flags.get().frozen {
            // Keep the freeze: `resume_from_freeze` runs on the first frame.
            if let Some(trace) = &self.trace {
                let now = glib::monotonic_time();
                let clock = self.clock.borrow();
                trace.reanchor(now, clock.pos_at(now), clock.rate(), true, reason);
            }
        } else {
            self.reanchor(reason);
        }
        let gen_ = self.wait_gen.get();
        let this = Rc::downgrade(self);
        let hooked = self.overlay().is_some_and(|overlay| {
            overlay.connect_next_video_frame(move || {
                if let Some(this) = this.upgrade() {
                    this.on_first_frame(gen_);
                }
            })
        });
        if !hooked {
            tracing::debug!("danmaku clock: no video widget, waiting for the timeout");
        }
        let this = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(FIRST_FRAME_TIMEOUT, move || {
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.wait_gen.get() != gen_ {
                return;
            }
            // This source is finishing: forget its id instead of removing it.
            this.wait_timeout.borrow_mut().take();
            tracing::debug!("danmaku clock: no video frame, anchoring anyway");
            this.step_clock(Trigger::FirstFrameTimeout, "first-frame-timeout", None);
        });
        *self.wait_timeout.borrow_mut() = Some(id);
    }

    /// The video widget attached / rendered a new frame during wait
    /// `gen_`: read its `time-pos` now, anchor it at the presentation time
    /// of the frame clock frame that shows it.
    fn on_first_frame(self: &Rc<Self>, gen_: u64) {
        if self.wait_gen.get() != gen_ || !self.flags.get().wait_frame {
            return;
        }
        let time_pos = self
            .player
            .get::<f64>("time-pos")
            .ok()
            .filter(|p| p.is_finite());
        let this = Rc::downgrade(self);
        let finish = move |t_us: i64| {
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.wait_gen.get() != gen_ {
                return;
            }
            let at = FrameAnchor { t_us, time_pos };
            this.step_clock(Trigger::FirstFrame, "first-frame", Some(at));
        };
        let hooked = match self.overlay() {
            Some(overlay) => overlay.connect_next_present(finish.clone()),
            None => false,
        };
        if !hooked {
            finish(glib::monotonic_time());
        }
    }

    /// Invalidates the current first-frame wait's callbacks and removes its
    /// timeout. Leaves `flags` to [`clock_step`].
    fn cancel_wait(&self) {
        self.wait_gen.set(self.wait_gen.get().wrapping_add(1));
        if let Some(id) = self.wait_timeout.borrow_mut().take() {
            id.remove();
        }
    }

    /// `current` is false for the `FileLoaded` of an entry a newer
    /// `loadfile` already replaced (see `pages/player.rs`): the current
    /// cid's file is not shown yet, so readiness and fetching wait.
    pub fn on_file_loaded(self: &Rc<Self>, current: bool) {
        // A new file drops externally added subtitle tracks; the stored sid is stale.
        self.sid.set(None);
        let fps = self.player.get::<f64>("container-fps").unwrap_or(0.0);
        self.container_fps
            .set(if fps.is_finite() { fps } else { 0.0 });
        self.clock.borrow_mut().set_fps(self.container_fps.get());
        let paused = self.player.get::<bool>("pause").unwrap_or(false);
        // Held until `PlaybackRestart`: mpv shows the first frame before
        // playback starts, so the clock must not run from here.
        self.update_playing(Trigger::Load { playing: !paused }, "load");
        self.sync_fps_filter();
        if !current {
            tracing::debug!("danmaku: file load of a replaced entry ignored");
            return;
        }
        if self.live.is_some() {
            // A new live file (reconnect, CDN fallback, quality, retry) has
            // its own clock: start over from its first frame (PRD L2b).
            self.live_reset();
            return;
        }
        // Before fetching: segment fetches wait for the file (playhead).
        let was_ready = self.file_ready.replace(true);
        let mut inserted = false;
        if let Some(items) = &self.fixture
            && !self.store.borrow().has_segment(1)
        {
            self.store.borrow_mut().insert_segment(1, items.clone());
            inserted = true;
        }
        if self.fixture.is_none() {
            self.fetch_around_playhead(false, "load");
        }
        // Stale or unused stashes go too: a newer layout is in flight or
        // will be requested below.
        let stash = self.stash.borrow_mut().take();
        if !self.enabled.get() {
            if let Some(overlay) = self.overlay() {
                overlay.clear_prewarm();
            }
            return;
        }
        let fresh = stash.filter(|s| s.seq == self.layout_gen.get());
        let action = load_action(LoadState {
            was_ready,
            fresh_stash: fresh.is_some(),
            busy: self.layout_busy.get(),
            has_items: !self.store.borrow().items().is_empty(),
            inserted,
            render: self.plan.dm,
        });
        match (action, fresh) {
            (LoadAction::ApplyStash, Some(stash)) => {
                tracing::debug!("danmaku layout applied on file load");
                self.apply_rendered(stash.out);
            }
            (LoadAction::Layout, _) => {
                if let Some(overlay) = self.overlay() {
                    overlay.clear_prewarm();
                }
                self.request_layout();
            }
            _ => {
                if let Some(overlay) = self.overlay() {
                    overlay.clear_prewarm();
                }
            }
        }
    }

    /// mpv started a seek. Overlay mode holds the clock where it is until
    /// `PlaybackRestart` (see [`clock_step`]).
    pub fn on_seeking(self: &Rc<Self>) {
        self.step_clock(Trigger::Seek, "seek", None);
    }

    pub fn on_playback_restart(self: &Rc<Self>, fetch: bool) {
        self.step_clock(Trigger::Restart, "restart", None);
        if !fetch || !self.enabled.get() || self.fixture.is_some() {
            return;
        }
        self.fetch_around_playhead(true, "restart");
    }

    /// Drop stored comments and track the new cid. In-flight segment
    /// fetches for the old cid are discarded on arrival. Prefetch is
    /// stopped so the old playhead cannot fetch the new cid's later
    /// segments; `FileLoaded` after `loadfile` restarts it. Layouts of the
    /// new cid are stashed until that `FileLoaded`.
    pub fn reset_cid(self: &Rc<Self>, cid: u64) {
        if self.fixture.is_some() {
            return;
        }
        tracing::debug!(cid, "danmaku reset cid");
        self.cid.set(cid);
        *self.store.borrow_mut() = DanmakuStore::default();
        self.fetching.borrow_mut().clear();
        self.failed.borrow_mut().clear();
        self.layout_gen.set(self.layout_gen.get().wrapping_add(1));
        self.layout_busy.set(false);
        self.layout_dirty.set(false);
        self.layout_preserve_live.set(false);
        self.file_ready.set(false);
        self.start_pos_s.set(0.0);
        self.stash.borrow_mut().take();
        self.shown.borrow_mut().take();
        self.sid.set(None);
        self.stop_prefetch();
        self.cancel_seek_fetch();
        if let Some(overlay) = self.overlay() {
            overlay.clear_items();
        }
    }

    /// Monitor refresh in Hz. Non-finite or `<= 0` is stored as unknown (`0.0`).
    pub fn set_display_hz(&self, hz: f64) {
        let hz = if hz.is_finite() && hz > 0.0 { hz } else { 0.0 };
        if self.display_hz.replace(hz) == hz {
            return;
        }
        if hz > 0.0
            && let Some(overlay) = self.overlay()
        {
            overlay.set_display_hz(hz);
        }
        self.sync_fps_filter();
    }

    /// The playhead's segment unconditionally, the next one only within
    /// [`PREFETCH_LEAD_S`] of the segment end (as [`Self::prefetch_tick`]).
    fn fetch_around_playhead(self: &Rc<Self>, retry_failed: bool, reason: &'static str) {
        if !self.enabled.get() || self.client.is_none() {
            return;
        }
        self.fetch_for_pos(retry_failed, reason);
    }

    fn fetch_for_pos(self: &Rc<Self>, retry_failed: bool, reason: &'static str) {
        // Before the cid's `FileLoaded`, `time-pos` (seek / restart /
        // prefetch tick) is still the previous file's; the start segment
        // comes via `adopt_first` and `FileLoaded` fetches the rest.
        if !self.file_ready.get() {
            return;
        }
        let pos = self.player.get::<f64>("time-pos").unwrap_or(0.0);
        self.fetch_at(pos, retry_failed, reason);
    }

    /// The segment of `pos` (seconds) unconditionally, the next one only
    /// within [`PREFETCH_LEAD_S`] of its end. Nothing before `file_ready`.
    fn fetch_at(self: &Rc<Self>, pos: f64, retry_failed: bool, reason: &'static str) {
        if !self.file_ready.get() || self.fixture.is_some() {
            return;
        }
        let idx = segment_at(pos);
        self.fetch_segment(idx, retry_failed, reason);
        if next_segment_due(pos, idx) {
            self.fetch_segment(idx.saturating_add(1), retry_failed, reason);
        }
    }

    /// A seek command to `target` (seconds) was sent to mpv: request its
    /// segment now instead of after `PlaybackRestart`. `settled` is false
    /// while the seek bar is held; then only the first target of the drag
    /// is requested at once and later ones after [`SEEK_DWELL_MS`] without
    /// change, or on [`Self::seek_settled`].
    pub fn seek_target(self: &Rc<Self>, target: f64, settled: bool) {
        if !self.enabled.get()
            || self.fixture.is_some()
            || self.client.is_none()
            || !self.file_ready.get()
            || !self.alive.load(Ordering::Acquire)
        {
            return;
        }
        let mut seek = self.seek.get();
        let action = seek.target(target, settled);
        self.seek.set(seek);
        match action {
            SeekAction::FetchNow(t) => {
                self.stop_seek_timer();
                self.fetch_at(t, false, "seek");
            }
            SeekAction::Defer => self.arm_seek_timer(),
        }
    }

    /// The seek bar was released: request the last deferred target, if any.
    pub fn seek_settled(self: &Rc<Self>) {
        let mut seek = self.seek.get();
        let pending = seek.settled();
        self.seek.set(seek);
        self.stop_seek_timer();
        if let Some(t) = pending
            && self.enabled.get()
            && self.alive.load(Ordering::Acquire)
        {
            self.fetch_at(t, false, "seek-release");
        }
    }

    /// (Re)start the dwell timer: a new drag target restarts the wait.
    fn arm_seek_timer(self: &Rc<Self>) {
        self.stop_seek_timer();
        let this = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(Duration::from_millis(SEEK_DWELL_MS), move || {
            let Some(this) = this.upgrade() else {
                return;
            };
            // Fired: the source is gone, so take the id instead of removing it.
            this.seek_timer.borrow_mut().take();
            let mut seek = this.seek.get();
            let pending = seek.dwelled();
            this.seek.set(seek);
            if let Some(t) = pending
                && this.enabled.get()
                && this.alive.load(Ordering::Acquire)
            {
                this.fetch_at(t, false, "seek-dwell");
            }
        });
        *self.seek_timer.borrow_mut() = Some(id);
    }

    fn stop_seek_timer(&self) {
        if let Some(id) = self.seek_timer.borrow_mut().take() {
            id.remove();
        }
    }

    /// Teardown / cid change: drop any deferred seek target.
    fn cancel_seek_fetch(&self) {
        self.stop_seek_timer();
        self.seek.set(SeekDebounce::default());
    }

    /// Takes over the start segment requested with playurl
    /// ([`crate::vod::DmFirst`]), so `FileLoaded` does not fetch it again.
    /// Dropped (request aborted) for fixtures, danmaku off, another cid, or
    /// a segment already stored / in flight.
    pub fn adopt_first(self: &Rc<Self>, first: crate::vod::DmFirst) {
        let cid = self.cid.get();
        let index = first.index;
        if self.fixture.is_some()
            || self.client.is_none()
            || !self.enabled.get()
            || !self.alive.load(Ordering::Acquire)
            || first.cid != cid
            || index == 0
            || self.store.borrow().has_segment(index)
            || !self.fetching.borrow_mut().insert(index)
        {
            tracing::debug!(
                cid = first.cid,
                current_cid = cid,
                segment = index,
                "early danmaku segment discarded"
            );
            return;
        }
        let handle = first.into_handle();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = handle.await;
            if matches!(result, Ok(Ok(_))) {
                crate::open_timing::mark("danmaku segment arrived");
            }
            if let Some(this) = this.upgrade() {
                this.on_segment_result(cid, index, result);
            }
        });
    }

    fn fetch_segment(self: &Rc<Self>, index: u32, retry_failed: bool, reason: &'static str) {
        if index == 0 || self.client.is_none() || !self.enabled.get() {
            return;
        }
        if self.store.borrow().has_segment(index) {
            return;
        }
        if !retry_failed
            && let Some(at) = self.failed.borrow().get(&index)
            && at.elapsed() < FAIL_RETRY
        {
            return;
        }
        if !self.fetching.borrow_mut().insert(index) {
            return;
        }
        let Some(client) = self.client.clone() else {
            self.fetching.borrow_mut().remove(&index);
            return;
        };
        let cid = self.cid.get();
        tracing::debug!(cid, segment = index, reason, "danmaku segment requested");
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.dm_segment(cid, index).await }).await;
            if let Some(this) = this.upgrade() {
                this.on_segment_result(cid, index, result);
            }
        });
    }

    /// Arrival of segment `index` of `cid` (fetched here or adopted).
    fn on_segment_result(
        self: &Rc<Self>,
        cid: u64,
        index: u32,
        result: std::result::Result<
            bili_api::Result<Vec<bili_api::DmElem>>,
            tokio::task::JoinError,
        >,
    ) {
        // Stale cid: the fetching slot now belongs to the new archive.
        if self.cid.get() != cid {
            tracing::debug!(
                cid,
                current_cid = self.cid.get(),
                segment = index,
                "stale danmaku segment discarded"
            );
            return;
        }
        self.fetching.borrow_mut().remove(&index);
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        match result {
            Ok(Ok(elems)) => {
                let n = elems.len();
                let items: Vec<Danmaku> = elems
                    .into_iter()
                    .filter_map(danmaku_feed::from_elem)
                    .collect();
                tracing::debug!(
                    cid,
                    segment = index,
                    n,
                    kept = items.len(),
                    "danmaku segment"
                );
                self.failed.borrow_mut().remove(&index);
                self.store.borrow_mut().insert_segment(index, items);
                if self.enabled.get() {
                    self.request_layout();
                }
            }
            Ok(Err(e)) => {
                self.failed.borrow_mut().insert(index, Instant::now());
                tracing::warn!(error = %e, cid, segment = index, "danmaku segment failed");
            }
            Err(e) => {
                self.failed.borrow_mut().insert(index, Instant::now());
                tracing::warn!(error = %e, cid, segment = index, "danmaku segment join failed");
            }
        }
    }

    fn request_layout(self: &Rc<Self>) {
        self.layout_preserve_live.set(false);
        if !self.enabled.get() {
            return;
        }
        if let Some(live) = &self.live {
            live.relayout.set(true);
            live.aspect_only.set(false);
            self.live_pump();
            return;
        }
        // Busy keeps the generation so the in-flight result still applies;
        // the completion re-runs once with the latest settings.
        if self.layout_busy.get() {
            self.layout_dirty.set(true);
            return;
        }
        let seq = self.layout_gen.get().wrapping_add(1);
        self.layout_gen.set(seq);
        self.start_layout(seq);
    }

    /// Only frame-width changes may preserve the current on-screen items.
    /// A queued full relayout always takes precedence.
    fn request_aspect_relayout(self: &Rc<Self>) {
        if !self.enabled.get() {
            return;
        }
        if let Some(live) = &self.live {
            if !live.relayout.get() {
                live.aspect_only.set(true);
            }
            self.live_pump();
            return;
        }
        if self.layout_busy.get() {
            if !self.layout_dirty.get() {
                self.layout_preserve_live.set(true);
                self.layout_dirty.set(true);
            }
            return;
        }
        self.layout_preserve_live.set(true);
        let seq = self.layout_gen.get().wrapping_add(1);
        self.layout_gen.set(seq);
        self.start_layout(seq);
    }

    fn start_layout(self: &Rc<Self>, seq: u64) {
        let preserve_live = self.layout_preserve_live.replace(false);
        self.layout_busy.set(true);
        self.layout_dirty.set(false);
        let items = self.store.borrow().items().to_vec();
        let n_items = items.len();
        let cfg = self.layout_config();
        let cache = Arc::clone(&self.width_cache);
        let filter = Arc::clone(&self.filter.borrow());
        let this = Rc::downgrade(self);
        let render = self.plan.dm;
        let preserve = if preserve_live && render == DmRender::Overlay {
            let shown = self.shown.borrow();
            shown
                .as_ref()
                .filter(|shown| same_non_aspect_cfg(&shown.cfg, &cfg))
                .and_then(|shown| {
                    let pos_s = self.clock.borrow().pos_at(glib::monotonic_time());
                    if !pos_s.is_finite() {
                        return None;
                    }
                    let t_ms = pos_s * 1000.0;
                    let range =
                        danmaku_overlay::visible_range(&shown.items, t_ms, shown.max_dur_ms);
                    let prev_live = shown.items[range]
                        .iter()
                        .filter(|p| danmaku_overlay::is_live(p, t_ms))
                        .cloned()
                        .collect();
                    Some((t_ms, prev_live))
                })
        } else {
            None
        };
        glib::spawn_future_local(async move {
            let rendered = runtime::spawn_blocking(move || {
                layout_filtered_preserving(items, &filter, &cache, &cfg, render, preserve)
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if !this.alive.load(Ordering::Acquire) {
                this.layout_busy.set(false);
                return;
            }
            let stale = !this.enabled.get() || this.layout_gen.get() != seq;
            let out = match (stale, rendered) {
                (false, Ok(out)) => {
                    let b = out.blocked;
                    tracing::debug!(
                        ms = out.elapsed.as_secs_f64() * 1e3,
                        items = n_items,
                        placed = out.placed,
                        blocked = b.total(),
                        blocked_keyword = b.keyword,
                        blocked_regex = b.regex,
                        blocked_user = b.user,
                        blocked_type = b.scroll + b.top + b.bottom + b.color,
                        blocked_level = b.level,
                        "danmaku layout"
                    );
                    Some(if render == DmRender::Overlay {
                        Rendered::Overlay(Arc::from(out.items), out.cfg)
                    } else {
                        Rendered::Ass(out.ass, out.items, out.cfg)
                    })
                }
                (false, Err(e)) => {
                    tracing::warn!(error = %e, "danmaku layout join failed");
                    None
                }
                (true, _) => None,
            };
            match out {
                Some(out) if !this.file_ready.get() => {
                    tracing::debug!("danmaku layout stashed until file load");
                    if let Rendered::Overlay(ref items, ref cfg) = out
                        && this.enabled.get()
                        && let Some(overlay) = this.overlay()
                    {
                        overlay.prewarm_items(
                            Arc::clone(items),
                            cfg.clone(),
                            this.start_pos_s.get(),
                        );
                    }
                    *this.stash.borrow_mut() = Some(Stash { seq, out });
                    this.layout_busy.set(false);
                }
                Some(Rendered::Overlay(items, cfg)) => {
                    let items = this.remember_shown(items, &cfg);
                    if let Some(overlay) = this.overlay() {
                        overlay.set_items(items, cfg);
                    }
                    this.layout_busy.set(false);
                }
                Some(Rendered::Ass(body, items, cfg)) => {
                    this.remember_shown(Arc::from(items), &cfg);
                    let alive = this.apply_ass(body).await;
                    this.layout_busy.set(false);
                    if !alive {
                        return;
                    }
                }
                None => this.layout_busy.set(false),
            }
            this.relayout_if_dirty();
        });
    }

    /// Hands a finished layout to the renderer (overlay items, or the ASS
    /// track on the blocking pool under `layout_busy`).
    fn apply_rendered(self: &Rc<Self>, out: Rendered) {
        match out {
            Rendered::Overlay(items, cfg) => {
                let items = self.remember_shown(items, &cfg);
                if let Some(overlay) = self.overlay() {
                    overlay.set_items(items, cfg);
                }
            }
            Rendered::Ass(body, items, cfg) => {
                self.remember_shown(Arc::from(items), &cfg);
                self.layout_busy.set(true);
                let this = Rc::clone(self);
                glib::spawn_future_local(async move {
                    let alive = this.apply_ass(body).await;
                    this.layout_busy.set(false);
                    if alive {
                        this.relayout_if_dirty();
                    }
                });
            }
        }
    }

    /// Writes the ASS file and (re)loads the track on the blocking pool.
    /// Returns `false` when the layer was torn down meanwhile.
    async fn apply_ass(&self, body: String) -> bool {
        let player = Arc::clone(&self.player);
        let path = self.ass_path.clone();
        let alive = Arc::clone(&self.alive);
        match runtime::spawn_blocking(move || apply_job(&player, &path, &body, &alive)).await {
            Ok(outcome) => self.finish_apply(outcome),
            Err(e) => {
                tracing::warn!(error = %e, "danmaku apply join failed");
                true
            }
        }
    }

    /// Settings changed while a layout was busy: lay out once more.
    fn relayout_if_dirty(self: &Rc<Self>) {
        if self.enabled.get() && self.layout_dirty.get() {
            self.layout_dirty.set(false);
            // Keep the pending preserve flag; request_layout would turn
            // an aspect-only dirty job back into a full relayout.
            let seq = self.layout_gen.get().wrapping_add(1);
            self.layout_gen.set(seq);
            self.start_layout(seq);
        }
    }

    /// Returns `false` when the layer was torn down while apply ran.
    fn finish_apply(&self, outcome: ApplyOutcome) -> bool {
        if !self.alive.load(Ordering::Acquire) {
            if let ApplyOutcome::Applied { sid: Some(sid), .. } = outcome {
                let player = Arc::clone(&self.player);
                // Detach: teardown already ran; remove a track the worker may have re-added.
                drop(runtime::spawn_blocking(move || {
                    let id = sid.to_string();
                    if let Err(e) = player.command("sub-remove", &[&id]) {
                        tracing::debug!(error = %e, "sub-remove after late apply");
                    }
                }));
            }
            // Best effort: the worker may have rewritten the file after teardown deleted it.
            let _ = std::fs::remove_file(&self.ass_path);
            return false;
        }
        match outcome {
            ApplyOutcome::Skipped => {}
            ApplyOutcome::Applied { sid, reloaded } => {
                self.sid.set(sid);
                if reloaded {
                    self.stats.count_reload();
                    tracing::debug!(sid = sid.unwrap_or(0), "danmaku sub-reload");
                } else {
                    tracing::info!(sid = sid, "danmaku sub-add");
                }
            }
        }
        true
    }

    fn sync_fps_filter(&self) {
        let fps = self.container_fps.get();
        let display_hz = self.display_hz.get();
        let cap = self.settings.borrow().fps_cap();
        let desired =
            desired_fps_filter_for(self.plan.dm, self.enabled.get(), fps, display_hz, cap);
        apply_fps_filter(&self.player, &self.fps_filter, desired, fps, display_hz);
    }

    /// Overlay mode: stop the clock where it is (cache stall, pause, seek
    /// start), then one redraw. Does not read `time-pos`: it is behind when
    /// mpv reports a stall or the user pauses, and may already be the
    /// target of a seek.
    fn freeze_clock(&self, reason: &str) {
        if self.plan.dm != DmRender::Overlay || !self.alive.load(Ordering::Acquire) {
            return;
        }
        let now = glib::monotonic_time();
        {
            let mut clock = self.clock.borrow_mut();
            let pos = clock.freeze(now);
            if let Some(trace) = &self.trace {
                trace.reanchor(now, pos, clock.rate(), true, reason);
            }
        }
        if let Some(overlay) = self.overlay() {
            overlay.redraw();
        }
    }

    /// Overlay mode: run again after a stall / pause freeze, from `at` (the first
    /// new video frame) or `time-pos` now. Holds at the frozen position
    /// until the video catches up; the trace row carries the (possibly
    /// future) anchor time.
    fn resume_clock(&self, reason: &str, at: Option<FrameAnchor>) {
        if self.plan.dm != DmRender::Overlay || !self.alive.load(Ordering::Acquire) {
            return;
        }
        let at = at.unwrap_or_else(|| FrameAnchor::now(&self.player));
        let pos = at.time_pos.unwrap_or(f64::NAN);
        let speed = read_speed(&self.player);
        {
            let mut clock = self.clock.borrow_mut();
            clock.resume_from_freeze(pos, at.t_us, speed);
            if let Some(trace) = &self.trace {
                let (anchor_us, anchor_pos) = clock.anchor();
                trace.reanchor(anchor_us, anchor_pos, clock.rate(), false, reason);
            }
        }
        if let Some(overlay) = self.overlay() {
            overlay.redraw();
        }
    }

    /// Overlay mode: hard re-anchor of the clock at mpv's `time-pos` now,
    /// then one redraw (paused frames stay still without a tick). Ends any
    /// stall freeze (enable, speed change).
    fn reanchor(&self, reason: &str) {
        self.reanchor_at(reason, None);
    }

    /// [`reanchor`](Self::reanchor) at `at` (the first new video frame:
    /// its `time-pos` and presentation time), or now.
    fn reanchor_at(&self, reason: &str, at: Option<FrameAnchor>) {
        if self.plan.dm != DmRender::Overlay || !self.alive.load(Ordering::Acquire) {
            return;
        }
        let mut flags = self.flags.get();
        flags.frozen = false;
        self.flags.set(flags);
        let at = at.unwrap_or_else(|| FrameAnchor::now(&self.player));
        let speed = read_speed(&self.player);
        let paused = !self.clock_running();
        {
            let mut clock = self.clock.borrow_mut();
            let pos = at.time_pos.unwrap_or_else(|| clock.pos_at(at.t_us));
            clock.reanchor(pos, at.t_us, speed, paused);
            if let Some(trace) = &self.trace {
                trace.reanchor(at.t_us, pos, speed, paused, reason);
            }
        }
        if let Some(overlay) = self.overlay() {
            overlay.redraw();
        }
    }

    /// Overlay mode: smooth rate change keeping extrapolated position continuous
    /// (zero jump, zero freeze).
    fn change_rate(&self, reason: &str) {
        if self.plan.dm != DmRender::Overlay || !self.alive.load(Ordering::Acquire) {
            return;
        }
        let now = glib::monotonic_time();
        let speed = read_speed(&self.player);
        {
            let mut clock = self.clock.borrow_mut();
            clock.change_rate(now, speed);
            if let Some(trace) = &self.trace {
                let (anchor_us, anchor_pos) = clock.anchor();
                trace.reanchor(anchor_us, anchor_pos, clock.rate(), clock.paused(), reason);
            }
        }
        if let Some(overlay) = self.overlay() {
            overlay.redraw();
        }
    }

    /// Overlay mode: 250 ms `time-pos` sampling while enabled and playing.
    /// Only feeds the clock; never queues a draw.
    fn sync_sampler(self: &Rc<Self>) {
        let want = self.plan.dm == DmRender::Overlay
            && self.enabled.get()
            && self.clock_running()
            && self.alive.load(Ordering::Acquire);
        if !want {
            self.stop_sampler();
            return;
        }
        if self.sample_id.borrow().is_some() {
            return;
        }
        let this = Rc::downgrade(self);
        let id = glib::timeout_add_local(CLOCK_SAMPLE, move || {
            let Some(this) = this.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !this.alive.load(Ordering::Acquire) || !this.enabled.get() || !this.clock_running() {
                this.sample_id.borrow_mut().take();
                return glib::ControlFlow::Break;
            }
            if this.player.get::<bool>("pause").unwrap_or(false) {
                // Paused outside `toggle_pause` (keep-open at EOF): this
                // source ends here, so forget its id before set_playing.
                this.sample_id.borrow_mut().take();
                this.set_playing(false);
                return glib::ControlFlow::Break;
            }
            if this.player.get::<bool>("seeking").unwrap_or(false) {
                // The seek started but `Seeking` is still on its way from
                // the event thread; `time-pos` may be the target already.
                // Hold now; this source ends here, so forget its id first.
                this.sample_id.borrow_mut().take();
                this.on_seeking();
                return glib::ControlFlow::Break;
            }
            this.sample_clock();
            glib::ControlFlow::Continue
        });
        *self.sample_id.borrow_mut() = Some(id);
    }

    fn stop_sampler(&self) {
        if let Some(id) = self.sample_id.borrow_mut().take() {
            id.remove();
        }
    }

    fn sample_clock(&self) {
        // The drift reset below re-anchors running: never while held.
        if !self.clock_running() {
            return;
        }
        // App speed changes update rate immediately (`on_speed_changed`);
        // this catches any other change without a position jump.
        let speed = read_speed(&self.player);
        if (speed - self.clock.borrow().rate()).abs() > 1e-6 {
            self.change_rate("speed");
            return;
        }
        let Some(pos) = self
            .player
            .get::<f64>("time-pos")
            .ok()
            .filter(|p| p.is_finite())
        else {
            return;
        };
        let now = glib::monotonic_time();
        let (pred, outcome) = {
            let mut clock = self.clock.borrow_mut();
            let pred = clock.pos_at(now);
            let outcome = clock.sample(pos, now);
            if let Some(trace) = &self.trace {
                trace.sample(now, pos, pred, clock.slew());
                if outcome == SampleOutcome::Reset {
                    trace.reanchor(now, pos, clock.rate(), false, "drift");
                }
            }
            (pred, outcome)
        };
        if outcome == SampleOutcome::Reset {
            tracing::debug!(pos, pred, "danmaku clock drift reset");
            // The position jumped: a gap stop's wake time was computed from
            // the old clock and may now be late; end it and decide again.
            if let Some(overlay) = self.overlay() {
                overlay.redraw();
            }
        } else if matches!(outcome, SampleOutcome::Slew(_))
            && let Some(overlay) = self.overlay()
        {
            // The `dm-compose` thread works on a copy of the clock; no-op
            // without the danmaku subsurface.
            overlay.clock_changed();
        }
    }

    fn start_prefetch(self: &Rc<Self>) {
        if self.prefetch_id.borrow().is_some()
            || self.fixture.is_some()
            || self.live.is_some()
            || !self.enabled.get()
            || !self.flags.get().playing
            || !self.alive.load(Ordering::Acquire)
        {
            return;
        }
        // Weak: the timer is removed in teardown, but a strong capture would
        // also keep the layer (and the player) alive if teardown never ran.
        let this = Rc::downgrade(self);
        let id = glib::timeout_add_local(PREFETCH, move || {
            let Some(this) = this.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if !this.alive.load(Ordering::Acquire)
                || !this.enabled.get()
                || !this.flags.get().playing
            {
                this.prefetch_id.borrow_mut().take();
                return glib::ControlFlow::Break;
            }
            this.prefetch_tick();
            glib::ControlFlow::Continue
        });
        *self.prefetch_id.borrow_mut() = Some(id);
    }

    fn stop_prefetch(&self) {
        if let Some(id) = self.prefetch_id.borrow_mut().take() {
            id.remove();
        }
    }

    fn prefetch_tick(self: &Rc<Self>) {
        self.fetch_for_pos(false, "prefetch");
    }

    fn remove_track(&self) {
        if self.fps_filter.take().is_some() {
            let _ = self.player.command("vf", &["remove", "@bilinux-dmfps"]);
        }
        if let Some(sid) = self.sid.take() {
            let id = sid.to_string();
            if let Err(e) = self.player.command("sub-remove", &[&id]) {
                tracing::debug!(error = %e, "sub-remove on teardown");
            }
        }
    }
}

/// Live source ([`LiveDm`]); every method is a no-op on other sources.
impl DanmakuLayer {
    /// Attaches (`Some`) or detaches the chat list consumers (danmaku and
    /// Super Chat, always together). While attached the drain loop keeps
    /// running with on-video danmaku off; detaching while off stops it.
    /// No-op on non-live sources.
    pub fn set_live_chat_sink(self: &Rc<Self>, sinks: Option<(LiveChatSink, LiveScSink)>) {
        let Some(live) = &self.live else {
            return;
        };
        let (chat, sc) = sinks.unzip();
        *live.chat_sink.borrow_mut() = chat;
        *live.sc_sink.borrow_mut() = sc;
        self.sync_live_drain();
    }

    /// Brings the drain loop to [`live_drain_wanted`]. Only a stopped →
    /// running edge discards the backlog; a running loop is kept (toggling
    /// `d` with a sink attached loses nothing).
    fn sync_live_drain(self: &Rc<Self>) {
        let Some(live) = &self.live else {
            return;
        };
        let wanted = live_drain_wanted(
            self.alive.load(Ordering::Acquire),
            self.enabled.get(),
            live.chat_sink.borrow().is_some(),
        );
        // Bind first: a `match` scrutinee's `borrow()` would live through
        // the arms, and `Start` / `Stop` take `drain` mutably.
        let running = live.drain.borrow().is_some();
        match live_drain_change(running, wanted) {
            DrainChange::Keep => {}
            DrainChange::Start => self.start_live_drain(),
            DrainChange::Stop => live.stop_drain(),
        }
    }

    /// Starts the drain loop: discards what queued up while it was stopped,
    /// then takes the queue in [`LIVE_BATCH`] batches, hands each to the
    /// chat sink and (on-video danmaku on) to [`Self::live_ingest`]. Holds
    /// only a weak layer reference; ends on teardown, once no longer
    /// wanted, or once the worker stopped and the queue is empty.
    fn start_live_drain(self: &Rc<Self>) {
        let Some(live) = &self.live else {
            return;
        };
        live.stop_drain();
        let backlog = live.queue.drain().len() as u64;
        live.dropped_disabled
            .set(live.dropped_disabled.get() + backlog);
        let sc_backlog = live.sc_queue.drain().len() as u64;
        live.sc_dropped.set(live.sc_dropped.get() + sc_backlog);
        let gen_ = live.drain_gen.get();
        let queue = live.queue.clone();
        let sc_queue = live.sc_queue.clone();
        let this = Rc::downgrade(self);
        let handle = glib::spawn_future_local(async move {
            let mut buf = Vec::new();
            let mut sc_buf = Vec::new();
            loop {
                // `tokio::sync::Notify` underneath: runtime-agnostic, its
                // waker resumes this future on the glib executor.
                wait_either(&queue, &sc_queue).await;
                glib::timeout_future(LIVE_BATCH).await;
                let Some(this) = this.upgrade() else {
                    return;
                };
                let Some(live) = &this.live else {
                    return;
                };
                // Bind first: the sink may re-enter `set_live_chat_sink`.
                let sink = live.chat_sink.borrow().clone();
                let enabled = this.enabled.get();
                if !live_drain_wanted(this.alive.load(Ordering::Acquire), enabled, sink.is_some())
                    || live.drain_gen.get() != gen_
                {
                    return;
                }
                queue.drain_into(&mut buf);
                if !buf.is_empty() {
                    this.stats.count_live_dm_received(buf.len() as u64);
                    let (to_sink, ingest) = live_batch_route(enabled, sink.is_some());
                    if let Some(sink) = sink.filter(|_| to_sink) {
                        sink(&buf);
                    }
                    if ingest {
                        this.live_ingest(&mut buf);
                    } else {
                        live.chat_only.set(live.chat_only.get() + buf.len() as u64);
                        buf.clear();
                    }
                }
                // After the danmaku batch, so both land in one frame.
                sc_queue.drain_into(&mut sc_buf);
                if !sc_buf.is_empty() {
                    let sc_sink = live.sc_sink.borrow().clone();
                    log_sc_batch(&sc_buf, sc_sink.is_some());
                    match sc_sink {
                        Some(sc_sink) => sc_sink(&sc_buf),
                        None => live
                            .sc_dropped
                            .set(live.sc_dropped.get() + sc_buf.len() as u64),
                    }
                    sc_buf.clear();
                }
                if queue.is_closed() && queue.is_empty() {
                    tracing::debug!("live danmaku queue closed; drain loop ends");
                    return;
                }
            }
        });
        *live.drain.borrow_mut() = Some(handle);
    }

    /// Arrival time → video time (see [`LiveFeed::ingest`]), then a layout.
    fn live_ingest(self: &Rc<Self>, events: &mut Vec<bili_live::LiveDanmakuEvent>) {
        let Some(live) = &self.live else {
            return;
        };
        let now = ClockNow {
            inst: Instant::now(),
            us: glib::monotonic_time(),
        };
        let urls = {
            let clock = self.clock.borrow();
            live.feed
                .borrow_mut()
                .ingest(events, now, |t_us| clock.pos_at(t_us))
        };
        if !urls.is_empty() {
            live.emote_bank.prefetch(&live.client, urls);
        }
        events.clear();
        self.live_pump();
    }

    /// Settings changed: relayout the kept input (after any running job).
    /// Starts the next layout job unless one is running: a pending
    /// relayout first, else the pending arrivals.
    fn live_pump(self: &Rc<Self>) {
        let Some(live) = &self.live else {
            return;
        };
        if live.busy.get() || !self.enabled.get() || !self.alive.load(Ordering::Acquire) {
            return;
        }
        let cfg = self.layout_config();
        // A settings change while off skipped `request_layout`.
        let layouter_cfg = live.layouter.borrow().as_ref().map(|l| l.config().clone());
        let stale_full = layouter_cfg
            .as_ref()
            .is_some_and(|old| !same_non_aspect_cfg(old, &cfg));
        let stale_aspect = layouter_cfg
            .as_ref()
            .is_some_and(|old| same_non_aspect_cfg(old, &cfg) && old.play_w != cfg.play_w);
        let (kind, items, mut layouter) = if live.relayout.replace(false) || stale_full {
            live.aspect_only.set(false);
            (
                LiveJob::Relayout,
                live.feed.borrow().raw_items(),
                Layouter::new(cfg),
            )
        } else {
            if live.aspect_only.replace(false) || stale_aspect {
                let items = live.feed.borrow().window_items();
                let now_pos_ms = self.clock.borrow().pos_at(glib::monotonic_time()) * 1000.0;
                let new_layouter = seeded_live_layouter(cfg.clone(), &items, now_pos_ms);
                *live.layouter.borrow_mut() = Some(new_layouter);
                if !items.is_empty()
                    && let Some(overlay) = self.overlay()
                {
                    overlay.set_items(items, cfg.clone());
                }
            }
            if live.feed.borrow().pending_len() == 0 {
                return;
            }
            let layouter = live
                .layouter
                .borrow_mut()
                .take()
                .unwrap_or_else(|| Layouter::new(cfg));
            (
                LiveJob::Batch,
                live.feed.borrow_mut().take_pending(),
                layouter,
            )
        };
        live.busy.set(true);
        let job_gen = live.gen_.get();
        let cache = live.width_cache();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn_blocking(move || {
                let placed = LIVE_MEASURE.with(|inner| {
                    let measure = CachedMeasure::new(inner, &cache);
                    layout_batch(&mut layouter, &items, &measure)
                });
                (layouter, items, placed)
            })
            .await;
            if let Some(this) = this.upgrade() {
                this.live_job_done(job_gen, kind, result);
            }
        });
    }

    fn live_job_done(
        self: &Rc<Self>,
        job_gen: u64,
        kind: LiveJob,
        result: std::result::Result<(Layouter, Vec<Danmaku>, Vec<Placed>), tokio::task::JoinError>,
    ) {
        let Some(live) = &self.live else {
            return;
        };
        live.busy.set(false);
        if !self.alive.load(Ordering::Acquire) {
            return;
        }
        // A job that finishes while off still lands: its comments arrived
        // before the toggle and show again when danmaku come back on.
        let current = live_job_current(job_gen, live.gen_.get());
        match result {
            Ok((layouter, items, placed)) if current => {
                let cfg = layouter.config().clone();
                *live.layouter.borrow_mut() = Some(layouter);
                let max_dur = cfg.scroll_ms.max(cfg.fixed_ms);
                let now_ms = self.live_pos_ms();
                let window = {
                    let mut feed = live.feed.borrow_mut();
                    match kind {
                        LiveJob::Batch => {
                            self.stats.count_live_dm_placed(placed.len() as u64);
                            feed.accept_placed(items, placed, now_ms, max_dur);
                        }
                        LiveJob::Relayout => feed.replace_window(placed, now_ms, max_dur),
                    }
                    feed.window_items()
                };
                if let Some(overlay) = self.overlay() {
                    overlay.set_items(window, cfg);
                }
            }
            // Stale: a new file already put a fresh layouter in.
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "live danmaku layout join failed"),
        }
        if live.layouter.borrow().is_none() {
            *live.layouter.borrow_mut() = Some(Layouter::new(self.layout_config()));
        }
        self.live_pump();
    }

    /// Video position now (ms) for window trimming.
    fn live_pos_ms(&self) -> u32 {
        let pos = self.clock.borrow().pos_at(glib::monotonic_time());
        secs_to_ms(pos)
    }

    /// Danmaku back on: drop what scrolled off while hidden and hand the
    /// rest to the renderer again.
    fn live_show_window(&self) {
        let Some(live) = &self.live else {
            return;
        };
        let cfg = self.layout_config();
        let max_dur = cfg.scroll_ms.max(cfg.fixed_ms);
        let now_ms = self.live_pos_ms();
        let window = {
            let mut feed = live.feed.borrow_mut();
            feed.trim(now_ms, max_dur);
            feed.window_items()
        };
        // The window was laid out with the layouter's config; a settings
        // change while off is re-laid out by the next `live_pump`, which
        // hands over the new config with the new rows.
        let cfg = live
            .layouter
            .borrow()
            .as_ref()
            .map_or(cfg, |l| l.config().clone());
        if let Some(overlay) = self.overlay() {
            overlay.set_items(window, cfg);
        }
    }

    /// New file: forget every comment, drop in-flight results,
    /// start a fresh layouter, and accept arrivals again from now if the
    /// clock runs (else from its next start).
    fn live_reset(&self) {
        let Some(live) = &self.live else {
            return;
        };
        live.gen_.set(live.gen_.get().wrapping_add(1));
        live.relayout.set(false);
        live.aspect_only.set(false);
        {
            let mut feed = live.feed.borrow_mut();
            feed.reset();
            feed.set_running(self.clock_running(), glib::monotonic_time());
        }
        *live.layouter.borrow_mut() = Some(Layouter::new(self.layout_config()));
        if let Some(overlay) = self.overlay() {
            overlay.clear_items();
        }
    }

    /// Stops the drain loop and cancels the worker; logs the counters
    /// once (never the text, token or host).
    fn teardown_live(&self) {
        let Some(live) = &self.live else {
            return;
        };
        live.stop_drain();
        live.chat_sink.borrow_mut().take();
        live.sc_sink.borrow_mut().take();
        let handle = live.handle.borrow_mut().take();
        let status = handle.as_ref().map(|h| h.status().borrow().clone());
        if let Some(h) = &handle {
            h.cancel();
        }
        drop(handle);
        let flood = live.flood.borrow_mut().take().is_some();
        self.stats.set_live_dm(false);
        let (c, window, raw) = {
            let feed = live.feed.borrow();
            (feed.counts(), feed.window_len(), feed.raw_len())
        };
        let (state, stats) = match status {
            Some(s) => (Some(s.state), s.stats),
            None => (None, bili_live::LiveDanmakuStats::default()),
        };
        tracing::info!(
            room_id = live.room_id,
            flood,
            state = ?state,
            frames = stats.frames,
            danmaku = stats.danmaku,
            reconnects = stats.reconnects,
            queue_dropped = live.queue.dropped(),
            super_chats = stats.super_chats,
            sc_queue_dropped = live.sc_queue.dropped(),
            sc_dropped = live.sc_dropped.get(),
            received = c.received,
            dropped_stopped = c.dropped_stopped,
            dropped_disabled = live.dropped_disabled.get(),
            chat_only = live.chat_only.get(),
            pending_dropped = c.pending_dropped,
            placed = c.placed,
            lane_full = c.lane_full,
            window,
            raw,
            "live danmaku stopped"
        );
        live.feed.borrow_mut().reset();
        live.layouter.borrow_mut().take();
    }
}

thread_local! {
    /// Live layout jobs run every ~100 ms; one Pango context per blocking
    /// pool thread instead of a new font map per job.
    static LIVE_MEASURE: PangoMeasure = PangoMeasure::new();
}

/// Rebuild only lane occupancy, leaving the live feed's window untouched.
fn seeded_live_layouter(cfg: LayoutConfig, items: &[Placed], now_pos_ms: f64) -> Layouter {
    let mut layouter = Layouter::new(cfg);
    if now_pos_ms.is_finite() {
        for p in items
            .iter()
            .filter(|p| danmaku_overlay::is_live(p, now_pos_ms))
        {
            layouter.seed(p);
        }
    }
    layouter
}

struct PangoMeasure {
    layout: pango::Layout,
}

impl PangoMeasure {
    fn new() -> Self {
        let fontmap = pangocairo::FontMap::new();
        let context = fontmap.create_context();
        Self {
            layout: pango::Layout::new(&context),
        }
    }
}

pub(crate) struct LayoutOut {
    /// Empty in overlay mode.
    pub ass: String,
    /// The placed items (both modes; the right-click hit test reads them).
    pub items: Vec<Placed>,
    /// Comments hidden by the block filter before layout.
    pub blocked: FilterCounts,
    pub cfg: LayoutConfig,
    pub placed: usize,
    pub elapsed: Duration,
    pub max_y: f64,
    pub bottom: usize,
}

/// Target output fps for the danmaku filter. `None` means do not add a filter
/// (`FpsCap::Off`, "不补帧").
pub(crate) fn target_fps(display_hz: f64, cap: FpsCap) -> Option<u32> {
    let cap_n = match cap {
        FpsCap::Off => return None,
        FpsCap::Display => None,
        FpsCap::Hz144 => Some(144),
        FpsCap::Hz120 => Some(120),
        FpsCap::Hz60 => Some(60),
    };
    let base = if display_hz.is_finite() && display_hz > 0.0 {
        display_hz.round() as u32
    } else {
        60
    };
    Some(match cap_n {
        Some(cap) => base.min(cap),
        None => base,
    })
}

/// Overlay mode never adds the fps filter: video stays at source fps.
pub(crate) fn desired_fps_filter_for(
    render: DmRender,
    enabled: bool,
    container_fps: f64,
    display_hz: f64,
    cap: FpsCap,
) -> Option<u32> {
    match render {
        DmRender::Ass => desired_fps_filter(enabled, container_fps, display_hz, cap),
        DmRender::Overlay => None,
    }
}

pub(crate) fn desired_fps_filter(
    enabled: bool,
    container_fps: f64,
    display_hz: f64,
    cap: FpsCap,
) -> Option<u32> {
    let target = target_fps(display_hz, cap)?;
    let want = enabled && container_fps > 0.0 && container_fps < f64::from(target) - 1.0;
    want.then_some(target)
}

pub(crate) fn apply_fps_filter(
    player: &Player,
    current: &Cell<Option<u32>>,
    desired: Option<u32>,
    container_fps: f64,
    display_hz: f64,
) {
    if desired == current.get() {
        return;
    }
    if current.get().is_some() {
        match player.command("vf", &["remove", "@bilinux-dmfps"]) {
            Ok(()) => current.set(None),
            Err(e) => {
                tracing::warn!(error = %e, "cannot change danmaku fps filter");
                return;
            }
        }
    }
    if let Some(n) = desired {
        let filter = format!("@bilinux-dmfps:fps={n}");
        match player.command("vf", &["add", &filter]) {
            Ok(()) => current.set(Some(n)),
            Err(e) => {
                tracing::warn!(error = %e, "cannot change danmaku fps filter");
                return;
            }
        }
    }
    tracing::info!(
        target = desired.unwrap_or(0),
        fps = container_fps,
        display_hz,
        "danmaku fps filter"
    );
}

pub(crate) fn layout_timed(items: &[Danmaku], cache: &WidthCache, cfg: &LayoutConfig) -> LayoutOut {
    layout_timed_for(items, cache, cfg, DmRender::Ass, None)
}

/// ASS mode renders the document; overlay mode keeps the placed items.
pub(crate) fn layout_timed_for(
    items: &[Danmaku],
    cache: &WidthCache,
    cfg: &LayoutConfig,
    render: DmRender,
    preserve: Option<(f64, Vec<Placed>)>,
) -> LayoutOut {
    let t0 = Instant::now();
    let inner = PangoMeasure::new();
    let measure = CachedMeasure::new(&inner, cache);
    let placed = match preserve.filter(|_| render == DmRender::Overlay) {
        Some((live_at_ms, prev_live)) => {
            danmaku::layout_preserving_live(items, &measure, cfg, live_at_ms, &prev_live)
        }
        None => danmaku::layout(items, &measure, cfg),
    };
    let mut max_y = 0.0;
    let mut bottom = 0;
    for p in &placed {
        match p.kind {
            Kind::Bottom => bottom += 1,
            Kind::Scroll | Kind::Top => {
                if p.y > max_y {
                    max_y = p.y;
                }
            }
        }
    }
    let n_placed = placed.len();
    let ass = match render {
        DmRender::Ass => danmaku::ass::render(&placed, cfg),
        DmRender::Overlay => String::new(),
    };
    LayoutOut {
        placed: n_placed,
        ass,
        items: placed,
        blocked: FilterCounts::default(),
        cfg: cfg.clone(),
        elapsed: t0.elapsed(),
        max_y,
        bottom,
    }
}

/// [`layout_timed_for`] after dropping the comments `filter` blocks (same
/// blocking-pool job, so blocked comments take no lane). A no-op filter
/// passes `items` through untouched.
pub(crate) fn layout_filtered(
    items: Vec<Danmaku>,
    filter: &CompiledFilter,
    cache: &WidthCache,
    cfg: &LayoutConfig,
    render: DmRender,
) -> LayoutOut {
    layout_filtered_preserving(items, filter, cache, cfg, render, None)
}

/// The aspect-only variant; keep layout_filtered's existing callers on
/// the full-relayout contract.
fn layout_filtered_preserving(
    items: Vec<Danmaku>,
    filter: &CompiledFilter,
    cache: &WidthCache,
    cfg: &LayoutConfig,
    render: DmRender,
    preserve: Option<(f64, Vec<Placed>)>,
) -> LayoutOut {
    let (items, blocked) = filter.apply(items);
    let mut out = layout_timed_for(&items, cache, cfg, render, preserve);
    out.blocked = blocked;
    out
}

/// Longest on-screen time of `items` (the overlay's `max_dur_ms` rule).
fn max_duration_ms(items: &[Placed], cfg: &LayoutConfig) -> u32 {
    items
        .iter()
        .map(|p| p.duration_ms)
        .max()
        .unwrap_or(0)
        .max(cfg.scroll_ms)
        .max(cfg.fixed_ms)
}

/// The placed comment whose text box contains `(x, y)` at video time
/// `pos_s`, topmost (last drawn) first. Boxes follow
/// [`danmaku_overlay::place`]: `width × sy` by `fs × sy`, grown by
/// [`HIT_SLOP_PX`]. `items` sorted by `time_ms`.
pub(crate) fn hit_placed<'a>(
    items: &'a [Placed],
    cfg: &LayoutConfig,
    max_dur_ms: u32,
    pic: Pic,
    pos_s: f64,
    x: f64,
    y: f64,
) -> Option<&'a Placed> {
    let pic = danmaku_overlay::drawable_pic(Some(pic), cfg.play_w, cfg.play_h)?;
    if !pos_s.is_finite() {
        return None;
    }
    let sy = pic.h / cfg.play_h;
    let t_ms = pos_s * 1000.0;
    items[danmaku_overlay::visible_range(items, t_ms, max_dur_ms)]
        .iter()
        .rev()
        .filter(|p| danmaku_overlay::is_live(p, t_ms))
        .find(|p| {
            let box_w = p.width * sy;
            let box_h = danmaku::placed_box_height(p.fs, p.rich.as_deref()) * sy;
            let (bx, by) = danmaku_overlay::place(p, cfg, pic, pos_s, box_w, box_h);
            x >= bx - HIT_SLOP_PX
                && x <= bx + box_w + HIT_SLOP_PX
                && y >= by - HIT_SLOP_PX
                && y <= by + box_h + HIT_SLOP_PX
        })
}

impl TextMeasure for PangoMeasure {
    fn width(&self, text: &str, size_px: f64, bold: bool) -> f64 {
        let mut desc = pango::FontDescription::new();
        desc.set_family("sans");
        desc.set_absolute_size(size_px * f64::from(pango::SCALE));
        desc.set_weight(if bold {
            pango::Weight::Bold
        } else {
            pango::Weight::Normal
        });
        self.layout.set_font_description(Some(&desc));
        self.layout.set_text(text);
        f64::from(self.layout.extents().1.width()) / f64::from(pango::SCALE)
    }
}

#[derive(serde::Deserialize)]
struct FixtureItem {
    time_ms: u32,
    kind: String,
    color: u32,
    size: u8,
    text: String,
    #[serde(default)]
    weight: i32,
    #[serde(default)]
    mid_hash: String,
}

pub fn load_fixture(path: &Path) -> Result<Vec<Danmaku>> {
    let raw = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let items: Vec<FixtureItem> =
        serde_json::from_str(&raw).with_context(|| format!("parse {}", path.display()))?;
    let mut out = Vec::with_capacity(items.len());
    for (i, it) in items.into_iter().enumerate() {
        let kind = match it.kind.as_str() {
            "scroll" => Kind::Scroll,
            "top" => Kind::Top,
            "bottom" => Kind::Bottom,
            _ => continue,
        };
        if it.text.trim().is_empty() {
            continue;
        }
        out.push(Danmaku {
            id: u64::try_from(i + 1).unwrap_or(u64::MAX),
            time_ms: it.time_ms,
            kind,
            color: it.color,
            size: it.size,
            text: it.text,
            weight: it.weight,
            mid_hash: it.mid_hash,
            own: false,
            rich: None,
        });
    }
    Ok(out)
}

enum ApplyOutcome {
    Skipped,
    Applied { sid: Option<i64>, reloaded: bool },
}

fn apply_job(player: &Player, path: &Path, body: &str, alive: &AtomicBool) -> ApplyOutcome {
    if !alive.load(Ordering::Acquire) {
        return ApplyOutcome::Skipped;
    }
    if let Err(e) = write_atomic(path, body) {
        tracing::warn!(error = %e, "cannot write danmaku ass");
        return ApplyOutcome::Skipped;
    }
    let Some(path_str) = path.to_str() else {
        return ApplyOutcome::Skipped;
    };
    if !alive.load(Ordering::Acquire) {
        return ApplyOutcome::Skipped;
    }
    if let Some(id) = sid_for_path(player, path_str) {
        let id_s = id.to_string();
        match player.command("sub-reload", &[&id_s]) {
            Ok(()) => {
                if let Some(now) = sid_for_path(player, path_str) {
                    if let Err(e) = player.set("sid", now) {
                        tracing::debug!(error = %e, "sid set after reload failed");
                    }
                    return ApplyOutcome::Applied {
                        sid: Some(now),
                        reloaded: true,
                    };
                }
                tracing::warn!("danmaku track missing after sub-reload; falling back to sub-add");
            }
            Err(e) => {
                tracing::warn!(error = %e, "sub-reload failed; falling back to sub-add");
            }
        }
    }
    if !alive.load(Ordering::Acquire) {
        return ApplyOutcome::Skipped;
    }
    if let Err(e) = player.command("sub-add", &[path_str, "select"]) {
        tracing::warn!(error = %e, "sub-add failed");
        return ApplyOutcome::Skipped;
    }
    let sid = sid_for_path(player, path_str).or_else(|| read_sid(player).ok());
    ApplyOutcome::Applied {
        sid,
        reloaded: false,
    }
}

pub(crate) fn sid_for_path(player: &Player, path: &str) -> Option<i64> {
    let count = player.get::<i64>("track-list/count").ok()?.max(0);
    let want = Path::new(path);
    for i in 0..count {
        let ty: String = player
            .get(&format!("track-list/{i}/type"))
            .unwrap_or_default();
        if ty != "sub" {
            continue;
        }
        let file: String = player
            .get(&format!("track-list/{i}/external-filename"))
            .unwrap_or_default();
        if Path::new(&file) != want && file != path {
            continue;
        }
        if let Ok(id) = player.get::<i64>(&format!("track-list/{i}/id"))
            && id > 0
        {
            return Some(id);
        }
    }
    None
}

fn read_sid(player: &Player) -> Result<i64, ()> {
    if let Ok(v) = player.get::<i64>("sid")
        && v > 0
    {
        return Ok(v);
    }
    if let Ok(s) = player.get::<String>("sid")
        && let Ok(v) = s.parse::<i64>()
        && v > 0
    {
        return Ok(v);
    }
    Err(())
}

/// Overlay clock inputs, kept by the layer and advanced by [`clock_step`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ClockFlags {
    /// Not paused by the user (mpv `pause`).
    playing: bool,
    /// mpv is in `paused-for-cache`.
    stalled: bool,
    /// The clock was frozen (stall, or a pause while running) and has not
    /// run since; it resumes
    /// with [`DmClock::resume_from_freeze`] instead of a plain re-anchor.
    frozen: bool,
    /// `FileLoaded` or a seek start seen, `PlaybackRestart` not yet: mpv
    /// is not playing (it may already show a frame), so the clock holds.
    await_restart: bool,
    /// Waiting for the first new video frame after a seek / stall end.
    wait_frame: bool,
}

impl ClockFlags {
    /// Overlay clock / tick / sampler run only while this holds.
    fn running(self) -> bool {
        self.playing && !self.stalled && !self.await_restart && !self.wait_frame
    }
}

/// What changed, for [`clock_step`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Trigger {
    /// `FileLoaded`, with mpv's `pause` state.
    Load { playing: bool },
    /// A seek started (`MPV_EVENT_SEEK`, or the sampler saw mpv
    /// `seeking`); `time-pos` may already be the target.
    Seek,
    /// `PlaybackRestart` (playback start after load, or seek).
    Restart,
    /// User pause (`false`) / resume (`true`).
    Play(bool),
    /// `paused-for-cache` changed.
    Stall(bool),
    /// The video widget showed its first new frame of the current wait.
    FirstFrame,
    /// No video frame within [`FIRST_FRAME_TIMEOUT`].
    FirstFrameTimeout,
}

/// How [`DanmakuLayer::step_clock`] moves the clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClockAction {
    /// Nothing (a first-frame / timeout callback of an ended wait).
    Keep,
    /// Stop at the extrapolated position, no `time-pos` read.
    Freeze,
    /// Like `Freeze`, but not a stall freeze: the next re-anchor (after
    /// `PlaybackRestart`) does not resume from it.
    Hold,
    /// Run again after a stall freeze without stepping back.
    ResumeFromFreeze,
    /// Plain re-anchor at `time-pos` (running or paused per the flags).
    Reanchor,
    /// Hold (keep a stall freeze, else paused at `time-pos`) until the
    /// first new video frame or [`FIRST_FRAME_TIMEOUT`]; that completion
    /// then resumes from the freeze or re-anchors.
    WaitFirstFrame,
}

/// Overlay clock state machine. Returns the flags after `trigger` and what
/// to do with the clock; pure.
///
/// - Seek start: hold at the extrapolated position (no `time-pos` read:
///   it may already be the target) until `PlaybackRestart`.
/// - Before the first `PlaybackRestart` after a load or seek start nothing
///   runs: every step re-anchors paused at `time-pos`.
/// - Stalled: freeze (a seek during the stall re-anchors paused at the
///   new `time-pos` instead). Frozen and paused: stay frozen, so the paused
///   frame does not step back to the late `time-pos`.
/// - Pause of a running clock: freeze (`time-pos` lags the extrapolated
///   position, so a re-anchor would step back); the resume continues from
///   the freeze at once. Otherwise paused: re-anchor paused. Pause cancels
///   a first-frame wait; the following resume re-anchors at once (the
///   shown frame is current).
/// - Playing after a seek or a stall end: wait for the first frame. Its
///   completion (or the timeout) resumes from the freeze, else re-anchors.
/// - Otherwise (resume, enable): re-anchor, or resume from a freeze.
fn clock_step(mut f: ClockFlags, trigger: Trigger) -> (ClockFlags, ClockAction) {
    let was_waiting = f.wait_frame;
    let was_running = f.running();
    match trigger {
        Trigger::Load { playing } => {
            f.playing = playing;
            f.await_restart = true;
        }
        Trigger::Seek => {
            // A new position: any stall freeze is moot.
            f.await_restart = true;
            f.frozen = false;
            f.wait_frame = false;
            return (f, ClockAction::Hold);
        }
        Trigger::Restart => {
            // A new position: any stall freeze is moot.
            f.await_restart = false;
            f.frozen = false;
        }
        Trigger::Play(on) => f.playing = on,
        Trigger::Stall(on) => f.stalled = on,
        Trigger::FirstFrame | Trigger::FirstFrameTimeout => {
            if !was_waiting {
                return (f, ClockAction::Keep);
            }
        }
    }
    f.wait_frame = false;
    let defer = matches!(trigger, Trigger::Restart | Trigger::Stall(false))
        || (was_waiting && trigger == Trigger::Play(true));
    let action = if f.await_restart {
        ClockAction::Reanchor
    } else if f.stalled {
        if trigger == Trigger::Restart {
            ClockAction::Reanchor
        } else {
            ClockAction::Freeze
        }
    } else if !f.playing && (f.frozen || (was_running && trigger == Trigger::Play(false))) {
        ClockAction::Freeze
    } else if !f.playing {
        ClockAction::Reanchor
    } else if defer {
        ClockAction::WaitFirstFrame
    } else if f.frozen {
        ClockAction::ResumeFromFreeze
    } else {
        ClockAction::Reanchor
    };
    match action {
        ClockAction::Freeze => f.frozen = true,
        ClockAction::ResumeFromFreeze | ClockAction::Reanchor => f.frozen = false,
        ClockAction::WaitFirstFrame => f.wait_frame = true,
        ClockAction::Hold | ClockAction::Keep => {}
    }
    (f, action)
}

/// Where a re-anchor puts the clock: `time_pos` (`None`: unreadable) at
/// monotonic `t_us`.
#[derive(Debug, Clone, Copy)]
struct FrameAnchor {
    t_us: i64,
    time_pos: Option<f64>,
}

impl FrameAnchor {
    /// mpv `time-pos` read now.
    fn now(player: &Player) -> Self {
        Self {
            t_us: glib::monotonic_time(),
            time_pos: player.get::<f64>("time-pos").ok().filter(|p| p.is_finite()),
        }
    }
}

/// mpv `speed`; 1 when unreadable.
fn read_speed(player: &Player) -> f64 {
    player
        .get::<f64>("speed")
        .ok()
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0)
}

/// 1-based danmaku segment of playback position `pos` (seconds); the one
/// conversion shared by the layer and the early fetch in `vod.rs`.
pub(crate) fn segment_at(pos: f64) -> u32 {
    segment_index(secs_to_ms(pos))
}

/// Seek-command fetch decisions of one seek bar gesture (pure; the layer
/// owns the timer). The first target of a drag is fetched at once (a click
/// on the bar is a press, a jump and a release), later ones are deferred
/// until they dwell [`SEEK_DWELL_MS`] or the bar is released.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct SeekDebounce {
    /// The current drag already fetched its first target.
    in_drag: bool,
    /// Latest drag target not fetched yet.
    pending: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum SeekAction {
    FetchNow(f64),
    /// Keep `pending` and (re)start the dwell timer.
    Defer,
}

impl SeekDebounce {
    fn target(&mut self, t: f64, settled: bool) -> SeekAction {
        if settled {
            *self = Self::default();
            return SeekAction::FetchNow(t);
        }
        if !self.in_drag {
            self.in_drag = true;
            self.pending = None;
            return SeekAction::FetchNow(t);
        }
        self.pending = Some(t);
        SeekAction::Defer
    }

    /// The bar was released: the target still to fetch, if any.
    fn settled(&mut self) -> Option<f64> {
        std::mem::take(self).pending
    }

    /// The dwell timer fired: the target to fetch, if any. The drag goes on.
    fn dwelled(&mut self) -> Option<f64> {
        self.pending.take()
    }
}

/// Whether segment `idx + 1` should be fetched at `pos` (seconds): only
/// within [`PREFETCH_LEAD_S`] of segment `idx`'s end.
fn next_segment_due(pos: f64, idx: u32) -> bool {
    let seg_end = f64::from(idx) * f64::from(SEGMENT_MS) / 1000.0;
    seg_end - pos < PREFETCH_LEAD_S
}

fn secs_to_ms(pos: f64) -> u32 {
    if pos.is_finite() && pos > 0.0 {
        (pos * 1000.0).min(f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

fn ass_dir() -> PathBuf {
    let root = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    root.join("bilinux")
}

fn ass_path_for(cid: u64) -> PathBuf {
    let name = if cid == 0 {
        "dm-local.ass".to_owned()
    } else {
        format!("dm-{cid}.ass")
    };
    ass_dir().join(name)
}

fn write_atomic(path: &Path, body: &str) -> std::io::Result<()> {
    let tmp = path.with_extension("ass.tmp");
    let _ = std::fs::remove_file(&tmp);
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(body.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_non_aspect_config_ignores_only_virtual_width() {
        let cfg = LayoutConfig::default();
        let narrow = LayoutConfig {
            play_w: 608.0,
            ..cfg.clone()
        };
        assert!(same_non_aspect_cfg(&cfg, &narrow));
        assert!(same_non_aspect_cfg(&narrow, &cfg));
        for changed in [
            LayoutConfig {
                play_h: 720.0,
                ..narrow.clone()
            },
            LayoutConfig {
                base_fs: 48.0,
                ..narrow.clone()
            },
            LayoutConfig {
                scroll_ms: 8000,
                ..narrow.clone()
            },
            LayoutConfig {
                fixed_ms: 5000,
                ..narrow.clone()
            },
            LayoutConfig {
                opacity: 0.5,
                ..narrow.clone()
            },
            LayoutConfig {
                line_factor: 1.2,
                ..narrow.clone()
            },
            LayoutConfig {
                gap_px: 10.0,
                ..narrow.clone()
            },
            LayoutConfig {
                display_area: 0.5,
                ..narrow.clone()
            },
            LayoutConfig {
                bottom_reserve: 0.168,
                ..narrow.clone()
            },
            LayoutConfig {
                bold: true,
                ..narrow.clone()
            },
            LayoutConfig {
                border: danmaku::BorderStyle::Shadow,
                ..narrow
            },
        ] {
            assert!(!same_non_aspect_cfg(&cfg, &changed), "{changed:?}");
            assert!(!same_non_aspect_cfg(&changed, &cfg), "{changed:?}");
        }
    }

    #[test]
    fn live_aspect_reseeding_keeps_window_and_avoids_only_current_lanes() {
        let cfg = LayoutConfig {
            play_w: 608.0,
            ..LayoutConfig::default()
        };
        for kind in [Kind::Scroll, Kind::Top, Kind::Bottom] {
            let bottom = kind == Kind::Bottom;
            let live_y = if bottom { 1080.0 } else { 0.0 };
            let free_y = if bottom { 1038.0 } else { 42.0 };
            let mut feed = LiveFeed::new(None);
            let expired = Placed {
                duration_ms: 500,
                ..hit_item(1, 0, kind, free_y, 180.0)
            };
            let current = hit_item(2, 1000, kind, live_y, 180.0);
            let future = hit_item(3, 2000, kind, free_y, 180.0);
            feed.replace_window(vec![expired, current, future], 1200, 6000);
            let before = feed.window_items();
            let mut layouter = seeded_live_layouter(cfg.clone(), &before, 1200.0);
            assert_eq!(layouter.config(), &cfg);
            assert_eq!(feed.window_items(), before);
            let input = Danmaku {
                id: 4,
                time_ms: 1300,
                kind,
                color: 0xffffff,
                size: 25,
                text: "next".to_owned(),
                weight: 0,
                mid_hash: String::new(),
                own: false,
                rich: None,
            };
            let next = layouter.place(&input, &FixedMeasure).unwrap();
            assert_eq!(next.y, free_y, "{kind:?}");
            assert_eq!(feed.window_items(), before);
        }
    }

    #[test]
    fn live_reseeding_without_finite_clock_matches_fresh_lanes() {
        let cfg = LayoutConfig {
            play_w: 608.0,
            ..LayoutConfig::default()
        };
        let window = vec![hit_item(1, 1000, Kind::Scroll, 0.0, 200.0)];
        let input = Danmaku {
            id: 2,
            time_ms: 1300,
            kind: Kind::Scroll,
            color: 0xffffff,
            size: 25,
            text: "next".to_owned(),
            weight: 0,
            mid_hash: String::new(),
            own: false,
            rich: None,
        };
        for now in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut seeded = seeded_live_layouter(cfg.clone(), &window, now);
            let mut fresh = Layouter::new(cfg.clone());
            assert_eq!(
                seeded.place(&input, &FixedMeasure),
                fresh.place(&input, &FixedMeasure)
            );
        }
    }

    struct FixedMeasure;
    impl TextMeasure for FixedMeasure {
        fn width(&self, _: &str, _: f64, _: bool) -> f64 {
            200.0
        }
    }

    #[test]
    fn play_width_follows_the_frame_aspect_and_rounds() {
        for (aspect, expected) in [
            (16.0 / 9.0, 1920.0),
            (16.0 / 10.0, 1728.0),
            (4.0 / 3.0, 1440.0),
            (9.0 / 16.0, 608.0),
            (2.39, 2581.0),
            (0.1, 270.0),
            (f64::MIN_POSITIVE, 270.0),
            (4.0, 4320.0),
            (f64::MAX, 4320.0),
        ] {
            assert_eq!(play_w_for_aspect(aspect, 1080.0), expected, "{aspect}");
        }
        assert_eq!(play_w_for_aspect(1.0, 0.1), 1.0);
        assert_eq!(play_w_for_aspect(16.0 / 9.0, 540.0), 960.0);
    }

    #[test]
    fn invalid_aspect_or_height_uses_default_width() {
        for invalid in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(play_w_for_aspect(invalid, 1080.0), PLAY_W_DEFAULT);
            assert_eq!(play_w_for_aspect(16.0 / 9.0, invalid), PLAY_W_DEFAULT);
        }
    }

    #[test]
    fn aspect_deadband_ignores_one_percent_in_both_directions() {
        for next in [1000.0, 999.0, 1001.0, 990.0, 1010.0] {
            assert!(!aspect_relayout_needed(1000.0, next), "{next}");
        }
        for next in [989.0, 1011.0, 608.0, 1920.0] {
            assert!(aspect_relayout_needed(1000.0, next), "{next}");
        }
        assert!(aspect_relayout_needed(0.0, 1000.0));
        assert!(aspect_relayout_needed(-1.0, 1000.0));
        // Integral-grid jitter on a portrait frame does not relayout.
        assert!(!aspect_relayout_needed(608.0, 610.0));
        assert!(aspect_relayout_needed(608.0, 615.0));
    }

    use ClockAction::{Freeze, Hold, Keep, Reanchor, ResumeFromFreeze, WaitFirstFrame};
    use Trigger::{FirstFrame, FirstFrameTimeout, Load, Play, Restart, Seek, Stall};

    /// Replays triggers through [`clock_step`] from the initial flags;
    /// returns `(action, clock running)` per trigger.
    fn replay(triggers: &[Trigger]) -> Vec<(ClockAction, bool)> {
        let mut f = ClockFlags::default();
        triggers
            .iter()
            .map(|&t| {
                let (next, action) = clock_step(f, t);
                f = next;
                (action, f.running())
            })
            .collect()
    }

    fn actions(triggers: &[Trigger]) -> Vec<ClockAction> {
        replay(triggers).into_iter().map(|(a, _)| a).collect()
    }

    fn running(triggers: &[Trigger]) -> Vec<bool> {
        replay(triggers).into_iter().map(|(_, r)| r).collect()
    }

    /// Load + restart + first frame: a playing clock.
    const START: [Trigger; 3] = [Load { playing: true }, Restart, FirstFrame];

    fn after_start(rest: &[Trigger]) -> Vec<ClockAction> {
        let all: Vec<Trigger> = START.iter().chain(rest).copied().collect();
        actions(&all)[START.len()..].to_vec()
    }

    #[test]
    fn startup_runs_only_from_the_first_frame_after_restart() {
        let got = replay(&START);
        assert_eq!(
            got,
            [(Reanchor, false), (WaitFirstFrame, false), (Reanchor, true)]
        );
    }

    #[test]
    fn no_frame_before_restart_starts_the_clock() {
        // mpv shows the first frame (and may stall / resume) before
        // playback-restart; the clock holds through all of it.
        let got = replay(&[
            Load { playing: true },
            FirstFrame,
            Stall(true),
            Stall(false),
            Play(false),
            Play(true),
            FirstFrameTimeout,
        ]);
        assert_eq!(
            got,
            [
                (Reanchor, false),
                (Keep, false),
                (Reanchor, false),
                (Reanchor, false),
                (Reanchor, false),
                (Reanchor, false),
                (Keep, false),
            ]
        );
        assert_eq!(
            replay(&[Load { playing: true }, Stall(true), Restart, FirstFrame]),
            [
                (Reanchor, false),
                (Reanchor, false),
                (Reanchor, false),
                (Keep, false)
            ]
        );
    }

    #[test]
    fn seek_waits_for_the_first_frame_and_fires_once() {
        assert_eq!(
            after_start(&[Restart, FirstFrame, FirstFrame, FirstFrameTimeout]),
            [WaitFirstFrame, Reanchor, Keep, Keep]
        );
    }

    #[test]
    fn timeout_anchors_when_no_frame_arrives() {
        let got = replay(&[
            Load { playing: true },
            Restart,
            FirstFrameTimeout,
            FirstFrame,
        ]);
        assert_eq!(
            got,
            [
                (Reanchor, false),
                (WaitFirstFrame, false),
                (Reanchor, true),
                (Keep, true)
            ]
        );
        // Stall end without a frame: the timeout resumes from the freeze.
        assert_eq!(
            after_start(&[Stall(true), Stall(false), FirstFrameTimeout]),
            [Freeze, WaitFirstFrame, ResumeFromFreeze]
        );
    }

    #[test]
    fn seek_while_waiting_restarts_the_wait() {
        assert_eq!(
            after_start(&[Restart, Restart, FirstFrame]),
            [WaitFirstFrame, WaitFirstFrame, Reanchor]
        );
    }

    #[test]
    fn pause_cancels_the_wait_and_resume_anchors_at_once() {
        let got = replay(&[
            Load { playing: true },
            Restart,
            Play(false),
            FirstFrame,
            FirstFrameTimeout,
            Play(true),
        ]);
        assert_eq!(
            got,
            [
                (Reanchor, false),
                (WaitFirstFrame, false),
                (Reanchor, false),
                (Keep, false),
                (Keep, false),
                (Reanchor, true),
            ]
        );
    }

    #[test]
    fn pause_freezes_and_resume_continues_from_the_freeze() {
        let rest = [Play(false), Play(true), Play(false), Play(true)];
        assert_eq!(
            after_start(&rest),
            [Freeze, ResumeFromFreeze, Freeze, ResumeFromFreeze]
        );
        assert_eq!(running_after_start(&rest), [false, true, false, true]);
    }

    #[test]
    fn seek_while_paused_holds_without_waiting() {
        assert_eq!(
            after_start(&[Play(false), Restart, FirstFrame, Play(true)]),
            [Freeze, Reanchor, Keep, Reanchor]
        );
    }

    #[test]
    fn redundant_resume_keeps_waiting() {
        assert_eq!(
            after_start(&[Restart, Play(true), FirstFrame]),
            [WaitFirstFrame, WaitFirstFrame, Reanchor]
        );
    }

    #[test]
    fn stall_freezes_and_resume_waits_then_continues_from_freeze() {
        assert_eq!(
            after_start(&[Stall(true), Stall(false), FirstFrame]),
            [Freeze, WaitFirstFrame, ResumeFromFreeze]
        );
    }

    #[test]
    fn stall_during_wait_freezes_then_waits_again() {
        // Seek into an uncached range: restart, then the stall.
        assert_eq!(
            after_start(&[Restart, Stall(true), FirstFrame, Stall(false), FirstFrame]),
            [
                WaitFirstFrame,
                Freeze,
                Keep,
                WaitFirstFrame,
                ResumeFromFreeze
            ]
        );
    }

    #[test]
    fn seek_during_stall_drops_the_freeze() {
        assert_eq!(
            after_start(&[Stall(true), Restart, Stall(false), FirstFrame]),
            [Freeze, Reanchor, WaitFirstFrame, Reanchor]
        );
    }

    #[test]
    fn pause_during_or_after_stall_stays_frozen() {
        // Pause and resume while stalled, then the stall ends.
        assert_eq!(
            after_start(&[
                Stall(true),
                Play(false),
                Play(true),
                Stall(false),
                FirstFrame
            ]),
            [Freeze, Freeze, Freeze, WaitFirstFrame, ResumeFromFreeze]
        );
        // Stall ends while paused: stay frozen until the user resumes; the
        // shown frame is current then, so no wait.
        assert_eq!(
            after_start(&[
                Stall(true),
                Play(false),
                Stall(false),
                Play(true),
                Play(false)
            ]),
            [Freeze, Freeze, Freeze, ResumeFromFreeze, Freeze]
        );
    }

    #[test]
    fn clock_runs_only_when_playing_not_stalled_and_not_waiting() {
        let base = ClockFlags {
            playing: true,
            ..ClockFlags::default()
        };
        assert!(base.running());
        for f in [
            ClockFlags {
                playing: false,
                ..base
            },
            ClockFlags {
                stalled: true,
                ..base
            },
            ClockFlags {
                await_restart: true,
                ..base
            },
            ClockFlags {
                wait_frame: true,
                ..base
            },
        ] {
            assert!(!f.running(), "{f:?}");
        }
    }

    #[test]
    fn resume_during_stall_keeps_clock_frozen() {
        let all = [
            &START[..],
            &[
                Stall(true),
                Play(false),
                Play(true),
                Stall(false),
                FirstFrame,
            ],
        ]
        .concat();
        assert_eq!(
            running(&all)[START.len()..],
            [false, false, false, false, true]
        );
    }

    #[test]
    fn stall_while_paused_then_resume_waits_for_cache() {
        let got = running(&[
            Load { playing: false },
            Restart,
            Stall(true),
            Play(true),
            Stall(false),
            FirstFrame,
            Play(false),
        ]);
        assert_eq!(got, [false, false, false, false, false, true, false]);
    }

    fn running_after_start(rest: &[Trigger]) -> Vec<bool> {
        let all: Vec<Trigger> = START.iter().chain(rest).copied().collect();
        running(&all)[START.len()..].to_vec()
    }

    #[test]
    fn seek_holds_from_its_start_until_the_first_frame_after_restart() {
        let rest = [Seek, Restart, FirstFrame];
        assert_eq!(after_start(&rest), [Hold, WaitFirstFrame, Reanchor]);
        assert_eq!(running_after_start(&rest), [false, false, true]);
        // A seek issued before the first restart after a load.
        assert_eq!(
            actions(&[Load { playing: true }, Seek, Restart, FirstFrame]),
            [Reanchor, Hold, WaitFirstFrame, Reanchor]
        );
    }

    #[test]
    fn nothing_but_restart_ends_a_seek_hold() {
        // Stale first-frame callbacks and a redundant resume keep holding,
        // so neither they nor the sampler (it runs only while running)
        // can start the clock at the seek target early.
        let rest = [Seek, FirstFrame, FirstFrameTimeout, Play(true), Seek];
        assert_eq!(after_start(&rest), [Hold, Keep, Keep, Reanchor, Hold]);
        assert_eq!(running_after_start(&rest), [false; 5]);
    }

    #[test]
    fn seek_cancels_a_pending_first_frame_wait() {
        assert_eq!(
            after_start(&[Restart, Seek, FirstFrame, Restart, FirstFrame]),
            [WaitFirstFrame, Hold, Keep, WaitFirstFrame, Reanchor]
        );
    }

    #[test]
    fn seek_while_paused_holds_and_resume_anchors_at_once() {
        let rest = [Play(false), Seek, Restart, FirstFrame, Play(true)];
        assert_eq!(after_start(&rest), [Freeze, Hold, Reanchor, Keep, Reanchor]);
        assert_eq!(
            running_after_start(&rest),
            [false, false, false, false, true]
        );
    }

    #[test]
    fn seek_during_stall_drops_the_freeze_and_waits_for_cache() {
        // Seek while stalled: the later run re-anchors at the new
        // position instead of resuming from the old freeze.
        let rest = [Stall(true), Seek, Restart, Stall(false), FirstFrame];
        assert_eq!(
            after_start(&rest),
            [Freeze, Hold, Reanchor, WaitFirstFrame, Reanchor]
        );
        assert_eq!(
            running_after_start(&rest),
            [false, false, false, false, true]
        );
        // Stall starting during the seek (target not cached).
        let rest = [Seek, Stall(true), Restart, Stall(false), FirstFrame];
        assert_eq!(
            after_start(&rest),
            [Hold, Reanchor, Reanchor, WaitFirstFrame, Reanchor]
        );
        assert_eq!(
            running_after_start(&rest),
            [false, false, false, false, true]
        );
    }

    #[test]
    fn held_clock_ignores_a_sample_at_the_seek_target() {
        // `Hold` freezes the clock; a `time-pos` sample already at the
        // seek target must not hard-reset it into running.
        let mut clock = DmClock::default();
        clock.reanchor(20.0, 0, 1.0, false);
        let held = clock.freeze(1_000_000);
        assert!((held - 21.0).abs() < 1e-9);
        assert_eq!(clock.sample(26.0, 1_250_000), SampleOutcome::Hold);
        assert!(clock.paused());
        assert_eq!(clock.pos_at(2_000_000), held);
    }

    #[test]
    fn target_fps_falls_back_when_monitor_unknown() {
        assert_eq!(target_fps(0.0, FpsCap::Display), Some(60));
        assert_eq!(target_fps(-1.0, FpsCap::Display), Some(60));
        assert_eq!(target_fps(f64::NAN, FpsCap::Display), Some(60));
        assert_eq!(target_fps(f64::INFINITY, FpsCap::Display), Some(60));
        assert_eq!(target_fps(f64::NEG_INFINITY, FpsCap::Display), Some(60));
    }

    #[test]
    fn target_fps_rounds_display_hz() {
        assert_eq!(target_fps(240.0, FpsCap::Display), Some(240));
        assert_eq!(target_fps(239.76, FpsCap::Display), Some(240));
        assert_eq!(target_fps(59.94, FpsCap::Display), Some(60));
        assert_eq!(target_fps(120.4, FpsCap::Display), Some(120));
        assert_eq!(target_fps(144.5, FpsCap::Display), Some(145));
        assert_eq!(target_fps(60.0, FpsCap::Display), Some(60));
    }

    #[test]
    fn target_fps_applies_cap() {
        assert_eq!(target_fps(240.0, FpsCap::Hz60), Some(60));
        assert_eq!(target_fps(240.0, FpsCap::Hz120), Some(120));
        assert_eq!(target_fps(60.0, FpsCap::Hz144), Some(60));
        assert_eq!(target_fps(0.0, FpsCap::Hz120), Some(60));
        assert_eq!(target_fps(239.76, FpsCap::Hz120), Some(120));
    }

    #[test]
    fn dm_render_env_values() {
        assert_eq!(EnvRender::parse(None), EnvRender::Unset);
        assert_eq!(EnvRender::parse(Some("")), EnvRender::Unset);
        assert_eq!(EnvRender::parse(Some("overlay")), EnvRender::Unset);
        assert_eq!(EnvRender::parse(Some("ASS")), EnvRender::Unset);
        assert_eq!(EnvRender::parse(Some("libass")), EnvRender::Unset);
        assert_eq!(EnvRender::parse(Some("ass")), EnvRender::Ass);
        assert_eq!(EnvRender::parse(Some("compat")), EnvRender::Compat);
        assert_eq!(EnvRender::parse(Some("auto")), EnvRender::Auto);
    }

    /// `resolve` with a probe that records whether it ran.
    fn plan_for(
        setting: RenderMode,
        env: EnvRender,
        path: VideoPath,
        probe_ok: bool,
    ) -> (RenderPlan, bool) {
        plan_for_live(setting, env, path, false, probe_ok)
    }

    fn plan_for_live(
        setting: RenderMode,
        env: EnvRender,
        path: VideoPath,
        live: bool,
        probe_ok: bool,
    ) -> (RenderPlan, bool) {
        let called = Cell::new(false);
        let plan = resolve(setting, env, path, live, || {
            called.set(true);
            if probe_ok {
                Ok(())
            } else {
                Err("no wp_viewporter".to_owned())
            }
        });
        (plan, called.get())
    }

    #[test]
    fn auto_matches_the_previous_default() {
        use RenderMode::Auto;
        let (p, called) = plan_for(Auto, EnvRender::Unset, VideoPath::Surface, true);
        assert!(called);
        assert_eq!((p.dm, p.own_video), (DmRender::Overlay, true));
        assert_eq!(p.reason, PathReason::Setting);
        assert_eq!((p.requested, p.mode), (Auto, Auto));

        let (p, called) = plan_for(Auto, EnvRender::Unset, VideoPath::Surface, false);
        assert!(called);
        assert_eq!((p.dm, p.own_video), (DmRender::Overlay, false));
        assert_eq!(p.reason, PathReason::Probe("no wp_viewporter".to_owned()));

        for path in [VideoPath::Offload, VideoPath::GlArea] {
            for ok in [true, false] {
                let (p, called) = plan_for(Auto, EnvRender::Unset, path, ok);
                assert!(!called, "{path:?}");
                assert_eq!((p.dm, p.own_video), (DmRender::Overlay, false));
                assert_eq!(p.reason, PathReason::VideoPathArg);
            }
        }
    }

    #[test]
    fn compat_never_uses_the_own_subsurface_nor_probes() {
        for path in [VideoPath::Surface, VideoPath::Offload, VideoPath::GlArea] {
            for ok in [true, false] {
                let (p, called) = plan_for(RenderMode::Compat, EnvRender::Unset, path, ok);
                assert!(!called);
                assert_eq!((p.dm, p.own_video), (DmRender::Overlay, false));
                assert_eq!(p.reason, PathReason::Setting);
                assert_eq!(p.mode, RenderMode::Compat);
            }
        }
    }

    #[test]
    fn ass_keeps_the_own_video_subsurface_when_available() {
        let (p, called) = plan_for(RenderMode::Ass, EnvRender::Unset, VideoPath::Surface, true);
        assert!(called);
        assert_eq!((p.dm, p.own_video), (DmRender::Ass, true));
        assert_eq!(p.reason, PathReason::Setting);
        let (p, _) = plan_for(RenderMode::Ass, EnvRender::Unset, VideoPath::Surface, false);
        assert_eq!((p.dm, p.own_video), (DmRender::Ass, false));
        let (p, called) = plan_for(RenderMode::Ass, EnvRender::Unset, VideoPath::Offload, true);
        assert!(!called);
        assert_eq!((p.dm, p.own_video), (DmRender::Ass, false));
    }

    #[test]
    fn env_wins_over_the_setting() {
        let (p, _) = plan_for(RenderMode::Compat, EnvRender::Ass, VideoPath::Surface, true);
        assert_eq!((p.dm, p.own_video), (DmRender::Ass, true));
        assert_eq!((p.requested, p.mode), (RenderMode::Compat, RenderMode::Ass));
        assert_eq!(p.reason, PathReason::Env);

        let (p, called) = plan_for(RenderMode::Ass, EnvRender::Compat, VideoPath::Surface, true);
        assert!(!called);
        assert_eq!((p.dm, p.own_video), (DmRender::Overlay, false));
        assert_eq!(p.reason, PathReason::Env);

        let (p, _) = plan_for(RenderMode::Ass, EnvRender::Auto, VideoPath::Surface, true);
        assert_eq!((p.dm, p.own_video), (DmRender::Overlay, true));
        assert_eq!(p.mode, RenderMode::Auto);
        assert_eq!(p.reason, PathReason::Env);

        // The explicit video path / probe still explain a GTK layer.
        let (p, _) = plan_for(RenderMode::Ass, EnvRender::Auto, VideoPath::Offload, true);
        assert_eq!(p.reason, PathReason::VideoPathArg);
        let (p, _) = plan_for(RenderMode::Ass, EnvRender::Auto, VideoPath::Surface, false);
        assert!(matches!(p.reason, PathReason::Probe(_)));
    }

    #[test]
    fn live_draws_ass_requests_with_the_overlay() {
        // Setting or environment `ass`: overlay, own video as for `auto`.
        for (setting, env, reason_env) in [
            (RenderMode::Ass, EnvRender::Unset, false),
            (RenderMode::Auto, EnvRender::Ass, true),
        ] {
            let (p, called) = plan_for_live(setting, env, VideoPath::Surface, true, true);
            assert!(called);
            assert_eq!((p.dm, p.own_video), (DmRender::Overlay, true));
            assert_eq!(p.reason, PathReason::LiveNoAss);
            assert_eq!(p.mode, RenderMode::Ass);
            assert_eq!(p.env == EnvRender::Ass, reason_env);
            let (p, _) = plan_for_live(setting, env, VideoPath::Surface, true, false);
            assert_eq!((p.dm, p.own_video), (DmRender::Overlay, false));
            assert_eq!(p.reason, PathReason::LiveNoAss);
            let (p, called) = plan_for_live(setting, env, VideoPath::Offload, true, true);
            assert!(!called);
            assert_eq!((p.dm, p.own_video), (DmRender::Overlay, false));
            assert_eq!(p.reason, PathReason::LiveNoAss);
        }
        // Everything else resolves as on a VOD page.
        for mode in [RenderMode::Auto, RenderMode::Compat] {
            for path in [VideoPath::Surface, VideoPath::Offload, VideoPath::GlArea] {
                for ok in [true, false] {
                    assert_eq!(
                        plan_for_live(mode, EnvRender::Unset, path, true, ok),
                        plan_for(mode, EnvRender::Unset, path, ok)
                    );
                }
            }
        }
        let (p, _) = plan_for_live(
            RenderMode::Ass,
            EnvRender::Ass,
            VideoPath::Surface,
            true,
            true,
        );
        assert_eq!(
            path_status(&p, Some((true, false))),
            PathStatus {
                path: ActivePath::Subsurface,
                reason: StatusReason::LiveNoAss,
            }
        );
        assert_eq!(
            path_status(&p, Some((false, false))).reason,
            StatusReason::LiveNoAss
        );
    }

    #[test]
    fn live_job_applies_only_in_its_generation() {
        assert!(live_job_current(3, 3));
        assert!(!live_job_current(3, 4), "new file since");
    }

    #[test]
    fn live_drain_runs_while_enabled_or_sink() {
        for (alive, enabled, sink, want) in [
            (true, false, false, false),
            (true, true, false, true),
            (true, false, true, true),
            (true, true, true, true),
            (false, true, true, false),
            (false, false, false, false),
        ] {
            assert_eq!(
                live_drain_wanted(alive, enabled, sink),
                want,
                "alive={alive} enabled={enabled} sink={sink}"
            );
        }
    }

    #[test]
    fn live_drain_change_only_starts_on_the_stopped_edge() {
        assert_eq!(live_drain_change(false, true), DrainChange::Start);
        assert_eq!(live_drain_change(true, false), DrainChange::Stop);
        assert_eq!(live_drain_change(true, true), DrainChange::Keep);
        assert_eq!(live_drain_change(false, false), DrainChange::Keep);
    }

    /// Toggling `d` with a sink attached never restarts (no backlog
    /// discard); detaching the sink while off stops; enabling with neither
    /// running starts once.
    #[test]
    fn live_drain_transitions() {
        // (enabled, sink) sequence → loop state after each step.
        let steps = [
            ((false, false), false, DrainChange::Keep),
            ((false, true), true, DrainChange::Start), // sink attached while off
            ((true, true), true, DrainChange::Keep),   // d on: kept
            ((false, true), true, DrainChange::Keep),  // d off: kept
            ((false, false), false, DrainChange::Stop), // sink removed while off
            ((true, false), true, DrainChange::Start), // d on, no sink
            ((true, true), true, DrainChange::Keep),   // sink attached while on
            ((true, false), true, DrainChange::Keep),  // sink removed while on
            ((false, false), false, DrainChange::Stop), // d off
        ];
        let mut running = false;
        for ((enabled, sink), after, change) in steps {
            let got = live_drain_change(running, live_drain_wanted(true, enabled, sink));
            assert_eq!(got, change, "enabled={enabled} sink={sink}");
            running = match got {
                DrainChange::Start => true,
                DrainChange::Stop => false,
                DrainChange::Keep => running,
            };
            assert_eq!(running, after);
        }
        // Teardown (alive = false) stops a sink-held loop.
        assert_eq!(
            live_drain_change(true, live_drain_wanted(false, false, true)),
            DrainChange::Stop
        );
    }

    #[test]
    fn live_batch_goes_to_sink_and_layout_independently() {
        assert_eq!(live_batch_route(true, true), (true, true));
        assert_eq!(live_batch_route(false, true), (true, false));
        assert_eq!(live_batch_route(true, false), (false, true));
    }

    fn live_event() -> bili_live::LiveDanmakuEvent {
        bili_live::LiveDanmakuEvent {
            text: "test".into(),
            mode: bili_live::DanmakuMode::Scroll,
            font_size: 25,
            color: 0xffffff,
            sent_unix_ms: None,
            received: Instant::now(),
            source: bili_live::LiveCommand::DanmuMsg,
            sender: None,
            emotes: bili_live::LiveDanmakuEmotes::None,
        }
    }

    /// The drain loop awaits [`EventQueue::wait`] (a `tokio::sync::Notify`)
    /// on the glib executor, with no tokio runtime on this thread: a push
    /// or a close from another thread must wake it.
    #[test]
    fn live_queue_wait_wakes_the_glib_executor() {
        let ctx = glib::MainContext::new();
        let queue = EventQueue::new(8);
        let producer = queue.clone();
        let pusher = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            producer.push_batch([live_event(), live_event()]);
            std::thread::sleep(Duration::from_millis(50));
            producer.close();
        });
        let got = ctx.block_on(async {
            let mut buf = Vec::new();
            let mut wakes = 0;
            loop {
                glib::future_with_timeout(Duration::from_secs(5), queue.wait())
                    .await
                    .expect("wait() not woken on the glib executor");
                wakes += 1;
                glib::timeout_future(Duration::from_millis(1)).await;
                queue.drain_into(&mut buf);
                if queue.is_closed() && queue.is_empty() {
                    return (buf.len(), wakes);
                }
            }
        });
        pusher.join().unwrap();
        assert_eq!(got.0, 2);
        assert!(got.1 >= 2, "one wake for the push, one for the close");
    }

    #[test]
    fn path_status_reads_the_overlay_not_the_presentation() {
        let (auto, _) = plan_for(RenderMode::Auto, EnvRender::Unset, VideoPath::Surface, true);
        assert_eq!(
            path_status(&auto, Some((true, false))).path,
            ActivePath::Subsurface
        );
        assert_eq!(
            path_status(&auto, Some((false, true))),
            PathStatus {
                path: ActivePath::GtkLayer,
                reason: StatusReason::RuntimeFailed,
            }
        );
        let (compat, _) = plan_for(
            RenderMode::Compat,
            EnvRender::Unset,
            VideoPath::Surface,
            true,
        );
        assert_eq!(
            path_status(&compat, Some((false, false))),
            PathStatus {
                path: ActivePath::GtkLayer,
                reason: StatusReason::Setting,
            }
        );
        let (arg, _) = plan_for(RenderMode::Auto, EnvRender::Unset, VideoPath::Offload, true);
        assert_eq!(
            path_status(&arg, Some((false, false))).reason,
            StatusReason::VideoPathArg
        );
        let (ass, _) = plan_for(RenderMode::Auto, EnvRender::Ass, VideoPath::Surface, true);
        assert_eq!(
            path_status(&ass, None),
            PathStatus {
                path: ActivePath::Libass,
                reason: StatusReason::Env,
            }
        );
    }

    #[test]
    fn overlay_mode_never_adds_fps_filter() {
        for cap in [
            FpsCap::Display,
            FpsCap::Hz144,
            FpsCap::Hz120,
            FpsCap::Hz60,
            FpsCap::Off,
        ] {
            for fps in [0.0, 24.0, 30.0, 60.0] {
                assert_eq!(
                    desired_fps_filter_for(DmRender::Overlay, true, fps, 240.0, cap),
                    None
                );
                assert_eq!(
                    desired_fps_filter_for(DmRender::Ass, true, fps, 240.0, cap),
                    desired_fps_filter(true, fps, 240.0, cap)
                );
            }
        }
        assert_eq!(
            desired_fps_filter_for(DmRender::Ass, true, 30.0, 240.0, FpsCap::Display),
            Some(240)
        );
    }

    #[test]
    fn overlay_layout_keeps_items_and_skips_ass() {
        let items: Vec<Danmaku> = (0..20)
            .map(|i| Danmaku {
                id: i + 1,
                time_ms: u32::try_from(i).unwrap_or(0) * 300,
                kind: Kind::Scroll,
                color: 0xffffff,
                size: 25,
                text: format!("comment {i}"),
                weight: 0,
                mid_hash: String::new(),
                own: false,
                rich: None,
            })
            .collect();
        let cfg = LayoutConfig::default();
        let ass = layout_timed_for(&items, &WidthCache::default(), &cfg, DmRender::Ass, None);
        let ovl = layout_timed_for(
            &items,
            &WidthCache::default(),
            &cfg,
            DmRender::Overlay,
            None,
        );
        assert!(ass.ass.contains("[Events]"));
        assert_eq!(ass.items, ovl.items);
        assert!(ovl.ass.is_empty());
        assert_eq!(ovl.items.len(), ovl.placed);
        assert_eq!(ovl.placed, ass.placed);
        assert!(
            ovl.items.windows(2).all(|w| w[0].time_ms <= w[1].time_ms),
            "overlay items must be time-sorted for binary search"
        );
    }

    fn hit_item(id: u64, time_ms: u32, kind: Kind, y: f64, width: f64) -> Placed {
        Placed {
            id,
            time_ms,
            kind,
            color: 0xffffff,
            fs: 36.0,
            text: format!("c{id}"),
            y,
            width,
            duration_ms: if kind == Kind::Scroll { 6000 } else { 4000 },
            own: false,
            rich: None,
        }
    }

    const HIT_PIC: Pic = Pic {
        x: 0.0,
        y: 0.0,
        w: 1920.0,
        h: 1080.0,
    };

    #[test]
    fn hit_test_portrait_uses_rendered_text_width_during_resize() {
        // Before the debounce completes, sx != sy: the old virtual width
        // still controls motion, while glyph width already scales with sy.
        let cfg = LayoutConfig::default();
        let pic = Pic {
            x: 100.0,
            y: 50.0,
            w: 540.0,
            h: 960.0,
        };
        let items = vec![hit_item(1, 0, Kind::Scroll, 100.0, 200.0)];
        let max = max_duration_ms(&items, &cfg);
        let sy = pic.h / cfg.play_h;
        let box_w = items[0].width * sy;
        let (x, y) = danmaku_overlay::place(&items[0], &cfg, pic, 3.0, box_w, 36.0 * sy);
        assert!(hit_placed(&items, &cfg, max, pic, 3.0, x + 0.8 * box_w, y + 10.0).is_some());
        assert!(hit_placed(&items, &cfg, max, pic, 3.0, x + box_w + 5.0, y + 10.0).is_none());
        assert!(hit_placed(&items, &cfg, max, pic, 3.0, x - 5.0, y + 10.0).is_none());
    }

    #[test]
    fn hit_test_fixed_comments_on_portrait_and_wide_frames() {
        for (w, h) in [
            (540.0, 960.0),
            (1600.0, 1000.0),
            (1440.0, 1080.0),
            (2390.0, 1000.0),
        ] {
            let pic = Pic {
                x: 70.0,
                y: 30.0,
                w,
                h,
            };
            // Deliberately retain the old width, exercising sx != sy.
            let cfg = LayoutConfig::default();
            for kind in [Kind::Top, Kind::Bottom] {
                let row = if kind == Kind::Bottom { 1080.0 } else { 0.0 };
                let items = vec![hit_item(1, 0, kind, row, 300.0)];
                let sy = h / cfg.play_h;
                let box_w = 300.0 * sy;
                let (x, y) = danmaku_overlay::place(&items[0], &cfg, pic, 2.0, box_w, 36.0 * sy);
                let max = max_duration_ms(&items, &cfg);
                for at in [x + 1.0, x + box_w - 1.0] {
                    assert!(hit_placed(&items, &cfg, max, pic, 2.0, at, y + 10.0).is_some());
                }
                for at in [x - 5.0, x + box_w + 5.0] {
                    assert!(hit_placed(&items, &cfg, max, pic, 2.0, at, y + 10.0).is_none());
                }
            }
        }
    }

    #[test]
    fn narrow_play_width_keeps_same_lane_comments_apart() {
        for play_w in [270.0, 608.0, 1440.0, 1728.0] {
            let cfg = LayoutConfig {
                play_w,
                // Only one lane is available, so accepted pairs must
                // satisfy the real collision check rather than move rows.
                display_area: 42.0 / 1080.0,
                ..LayoutConfig::default()
            };
            let mut layouter = Layouter::new(cfg.clone());
            let input: Vec<_> = (0..25)
                .map(|i| Danmaku {
                    id: i + 1,
                    time_ms: i as u32 * 500,
                    kind: Kind::Scroll,
                    color: 0xffffff,
                    size: 25,
                    text: "narrow frame".to_owned(),
                    weight: 0,
                    mid_hash: String::new(),
                    own: false,
                    rich: None,
                })
                .collect();
            let placed: Vec<_> = input
                .iter()
                .filter_map(|d| layouter.place(d, &FixedMeasure))
                .collect();
            assert!(placed.len() >= 2 && placed.len() < input.len());
            let pic = Pic {
                w: play_w,
                ..HIT_PIC
            };
            for pair in placed.windows(2) {
                assert_eq!(pair[0].y, pair[1].y);
                let time = f64::from(pair[1].time_ms) / 1000.0;
                let (old_x, _) = danmaku_overlay::place(&pair[0], &cfg, pic, time, 200.0, 36.0);
                let (new_x, _) = danmaku_overlay::place(&pair[1], &cfg, pic, time, 200.0, 36.0);
                assert!(old_x + 200.0 + cfg.gap_px <= new_x + 1e-9, "width={play_w}");
            }
        }
    }

    #[test]
    fn hit_test_scroll_follows_video_time() {
        let cfg = LayoutConfig::default();
        let items = vec![hit_item(1, 0, Kind::Scroll, 100.0, 200.0)];
        let max = max_duration_ms(&items, &cfg);
        // At 3 s the box left edge is 1920 − 2120 / 2 = 860.
        let hit = |x, y| hit_placed(&items, &cfg, max, HIT_PIC, 3.0, x, y).map(|p| p.id);
        assert_eq!(hit(900.0, 110.0), Some(1));
        assert_eq!(hit(858.0, 98.0), Some(1), "slop");
        assert_eq!(hit(900.0, 200.0), None);
        assert_eq!(hit(500.0, 110.0), None);
        // Gone after its duration; not started before its time.
        assert!(hit_placed(&items, &cfg, max, HIT_PIC, 6.5, 0.0, 110.0).is_none());
        assert!(hit_placed(&items, &cfg, max, HIT_PIC, f64::NAN, 900.0, 110.0).is_none());
    }

    #[test]
    fn hit_test_prefers_topmost_and_scales_with_picture() {
        let cfg = LayoutConfig::default();
        let items = vec![
            hit_item(1, 1000, Kind::Top, 0.0, 300.0),
            hit_item(2, 1500, Kind::Top, 0.0, 300.0),
            hit_item(3, 1500, Kind::Bottom, 1080.0, 100.0),
        ];
        let max = max_duration_ms(&items, &cfg);
        let at = |pic, x, y| hit_placed(&items, &cfg, max, pic, 2.0, x, y).map(|p| p.id);
        assert_eq!(at(HIT_PIC, 960.0, 10.0), Some(2), "later drawn wins");
        assert_eq!(at(HIT_PIC, 960.0, 1060.0), Some(3));
        assert_eq!(at(HIT_PIC, 1200.0, 1060.0), None);
        // Half-size picture with a letterbox offset.
        let small = Pic {
            x: 100.0,
            y: 50.0,
            w: 960.0,
            h: 540.0,
        };
        assert_eq!(at(small, 100.0 + 480.0, 50.0 + 5.0), Some(2));
        assert_eq!(at(small, 960.0, 10.0), None);
        let empty = Pic { w: 0.0, ..HIT_PIC };
        assert_eq!(at(empty, 960.0, 10.0), None);
    }

    fn filter_items() -> Vec<Danmaku> {
        (0..20)
            .map(|i| Danmaku {
                id: i + 1,
                time_ms: u32::try_from(i).unwrap_or(0) * 300,
                kind: if i % 4 == 0 { Kind::Top } else { Kind::Scroll },
                color: 0xffffff,
                size: 25,
                text: if i % 3 == 0 {
                    format!("BLOCKED {i}")
                } else {
                    format!("comment {i}")
                },
                weight: i32::try_from(i % 11).unwrap_or(0),
                mid_hash: format!("{i:x}"),
                own: false,
                rich: None,
            })
            .collect()
    }

    #[test]
    fn default_filter_leaves_layout_unchanged() {
        let items = filter_items();
        let cfg = LayoutConfig::default();
        let noop = CompiledFilter::new(&danmaku_filter::filter_rules(
            &[],
            &DanmakuSettings::default(),
        ));
        assert!(noop.is_noop());
        for render in [DmRender::Ass, DmRender::Overlay] {
            let base = layout_timed_for(&items, &WidthCache::default(), &cfg, render, None);
            let got = layout_filtered(items.clone(), &noop, &WidthCache::default(), &cfg, render);
            assert_eq!(got.items, base.items);
            assert_eq!(got.ass, base.ass);
            assert_eq!(got.blocked.total(), 0);
        }
    }

    #[test]
    fn preserving_layout_keeps_live_overlay_items_and_filters_first() {
        let cfg = LayoutConfig {
            play_w: 608.0,
            ..LayoutConfig::default()
        };
        let input = vec![
            Danmaku {
                id: 1,
                time_ms: 1000,
                kind: Kind::Top,
                color: 0xffffff,
                size: 25,
                text: "kept".to_owned(),
                weight: 0,
                mid_hash: String::new(),
                own: false,
                rich: None,
            },
            Danmaku {
                id: 2,
                time_ms: 1000,
                kind: Kind::Top,
                color: 0xffffff,
                size: 25,
                text: "blocked".to_owned(),
                weight: 0,
                mid_hash: String::new(),
                own: false,
                rich: None,
            },
        ];
        let prev = vec![
            hit_item(1, 1000, Kind::Top, 100.0, 123.0),
            hit_item(2, 1000, Kind::Top, 200.0, 100.0),
        ];
        let filter = CompiledFilter::new(&danmaku_filter::filter_rules(
            &[danmaku_filter::BlockRule::new(
                danmaku_filter::BlockKind::Keyword,
                "blocked",
            )],
            &DanmakuSettings::default(),
        ));
        let preserved = layout_filtered_preserving(
            input.clone(),
            &filter,
            &WidthCache::default(),
            &cfg,
            DmRender::Overlay,
            Some((1500.0, prev.clone())),
        );
        assert_eq!(preserved.items, prev[..1]);
        assert_eq!(preserved.blocked.keyword, 1);
        let full = layout_filtered(
            input.clone(),
            &filter,
            &WidthCache::default(),
            &cfg,
            DmRender::Overlay,
        );
        assert_ne!(preserved.items, full.items);
        let ass = layout_filtered(
            input.clone(),
            &filter,
            &WidthCache::default(),
            &cfg,
            DmRender::Ass,
        );
        let ass_preserve = layout_filtered_preserving(
            input,
            &filter,
            &WidthCache::default(),
            &cfg,
            DmRender::Ass,
            Some((1500.0, prev)),
        );
        assert_eq!(ass_preserve.items, ass.items);
        assert_eq!(ass_preserve.ass, ass.ass);
    }

    #[test]
    fn filter_runs_before_layout() {
        let items = filter_items();
        let cfg = LayoutConfig::default();
        let rules = [danmaku_filter::BlockRule::new(
            danmaku_filter::BlockKind::Keyword,
            "blocked",
        )];
        let filter = CompiledFilter::new(&danmaku_filter::filter_rules(
            &rules,
            &DanmakuSettings {
                block_top: true,
                ..DanmakuSettings::default()
            },
        ));
        let out = layout_filtered(
            items,
            &filter,
            &WidthCache::default(),
            &cfg,
            DmRender::Overlay,
        );
        assert_eq!(out.blocked.keyword, 7);
        // Top: i % 4 == 0 minus those already caught by the keyword (0, 12).
        assert_eq!(out.blocked.top, 3);
        assert!(out.items.iter().all(|p| !p.text.contains("BLOCKED")));
        assert!(out.items.iter().all(|p| p.kind == Kind::Scroll));
    }

    #[test]
    fn target_fps_off_adds_no_filter() {
        assert_eq!(target_fps(240.0, FpsCap::Off), None);
        assert_eq!(target_fps(0.0, FpsCap::Off), None);
        assert_eq!(desired_fps_filter(true, 30.0, 240.0, FpsCap::Off), None);
    }

    #[test]
    fn segment_at_matches_segment_boundaries() {
        assert_eq!(segment_at(0.0), 1);
        assert_eq!(segment_at(-3.0), 1);
        assert_eq!(segment_at(f64::NAN), 1);
        assert_eq!(segment_at(359.999), 1);
        assert_eq!(segment_at(360.0), 2);
        assert_eq!(segment_at(725.5), 3);
        for pos in [0.0, 12.3, 359.9994, 360.0, 1000.25] {
            assert_eq!(segment_at(pos), segment_index(secs_to_ms(pos)));
        }
    }

    #[test]
    fn next_segment_only_near_segment_end() {
        // Segment 1 ends at 360 s.
        assert!(!next_segment_due(0.0, 1));
        assert!(!next_segment_due(300.0, 1));
        assert!(next_segment_due(300.001, 1));
        assert!(next_segment_due(359.9, 1));
        // Segment 2 ends at 720 s.
        assert!(!next_segment_due(360.0, 2));
        assert!(next_segment_due(700.0, 2));
    }

    #[test]
    fn seek_without_drag_fetches_at_once() {
        let mut s = SeekDebounce::default();
        assert_eq!(s.target(400.0, true), SeekAction::FetchNow(400.0));
        assert_eq!(s.target(800.0, true), SeekAction::FetchNow(800.0));
        assert_eq!(s.settled(), None);
    }

    #[test]
    fn drag_fetches_its_first_target_then_defers() {
        let mut s = SeekDebounce::default();
        // Press on the bar jumps there: fetched like a click.
        assert_eq!(s.target(400.0, false), SeekAction::FetchNow(400.0));
        assert_eq!(s.target(500.0, false), SeekAction::Defer);
        assert_eq!(s.target(900.0, false), SeekAction::Defer);
        // Only the latest target dwells.
        assert_eq!(s.dwelled(), Some(900.0));
        assert_eq!(s.dwelled(), None);
        // Still dragging: later targets stay deferred.
        assert_eq!(s.target(1300.0, false), SeekAction::Defer);
        // Release fetches the last target at once.
        assert_eq!(s.settled(), Some(1300.0));
        assert_eq!(s, SeekDebounce::default());
    }

    #[test]
    fn release_after_dwell_fetches_nothing_more() {
        let mut s = SeekDebounce::default();
        assert_eq!(s.target(10.0, false), SeekAction::FetchNow(10.0));
        assert_eq!(s.target(20.0, false), SeekAction::Defer);
        assert_eq!(s.dwelled(), Some(20.0));
        assert_eq!(s.settled(), None);
        // The next press starts a new drag.
        assert_eq!(s.target(30.0, false), SeekAction::FetchNow(30.0));
    }

    #[test]
    fn settled_seek_drops_a_deferred_target() {
        let mut s = SeekDebounce::default();
        s.target(10.0, false);
        assert_eq!(s.target(20.0, false), SeekAction::Defer);
        // A key seek after the release-less end of a drag.
        assert_eq!(s.target(700.0, true), SeekAction::FetchNow(700.0));
        assert_eq!(s.dwelled(), None);
    }

    #[test]
    fn seek_debounce_reset_drops_pending_drag_target() {
        let mut s = SeekDebounce::default();
        assert_eq!(s.target(400.0, false), SeekAction::FetchNow(400.0));
        assert_eq!(s.target(900.0, false), SeekAction::Defer);
        // Matches `cancel_seek_fetch`, called by `reset_cid`.
        s = SeekDebounce::default();
        assert_eq!(s.dwelled(), None);
        assert_eq!(s.settled(), None);
        // Next drag starts fresh on the new cid.
        assert_eq!(s.target(500.0, false), SeekAction::FetchNow(500.0));
    }

    #[test]
    fn reset_cid_clears_seek_state_and_blocks_pre_load_seeks_and_stale_results() {
        let ctx = glib::MainContext::new();
        ctx.with_thread_default(|| {
            let player = Player::new(&player::PlayerOptions {
                hwdec: "no".into(),
                extra: vec![
                    ("vo".into(), "null".into()),
                    ("ao".into(), "null".into()),
                    ("config".into(), "no".into()),
                    ("load-scripts".into(), "no".into()),
                ],
                ..Default::default()
            })
            .expect("headless player");
            let client = Client::new(bili_api::ClientConfig {
                api_base: "http://127.0.0.1:9".into(),
                persist_session: false,
                ..bili_api::ClientConfig::default()
            })
            .expect("test client");
            let (plan, _) = plan_for(
                RenderMode::Compat,
                EnvRender::Unset,
                VideoPath::GlArea,
                false,
            );
            let layer = DanmakuLayer::new(
                player,
                Arc::new(Stats::default()),
                DanmakuSource::Network {
                    client,
                    cid: 99_999_001,
                },
                plan,
            );
            layer.enabled.set(true);
            layer.file_ready.set(true);
            // Pre-populate segment 2 so the first drag target does not spawn a
            // network fetch while still putting `SeekDebounce` into drag mode.
            layer.store.borrow_mut().insert_segment(2, Vec::new());

            layer.seek_target(400.0, false);
            assert!(layer.fetching.borrow().is_empty());
            layer.seek_target(900.0, false);
            assert_eq!(layer.seek.get().pending, Some(900.0));
            assert!(layer.seek_timer.borrow().is_some());

            // Switching part drops deferred drag state, timer, and readiness.
            layer.reset_cid(99_999_002);
            assert_eq!(layer.cid.get(), 99_999_002);
            assert!(!layer.file_ready.get());
            assert_eq!(layer.seek.get(), SeekDebounce::default());
            assert!(layer.seek_timer.borrow().is_none());
            assert!(layer.fetching.borrow().is_empty());

            // Seeking before the new cid's `FileLoaded` must not issue fetches
            // or arm the dwell timer.
            layer.seek_target(500.0, false);
            layer.seek_target(900.0, false);
            layer.seek_settled();
            layer.seek_target(1200.0, true);
            assert!(layer.fetching.borrow().is_empty());
            assert!(layer.seek_timer.borrow().is_none());
            assert_eq!(layer.seek.get(), SeekDebounce::default());

            // Late arrival for the old cid is discarded and must not disturb
            // the new cid's in-flight slot or store.
            layer.fetching.borrow_mut().insert(2);
            layer.on_segment_result(
                99_999_001,
                2,
                Ok(Ok(vec![bili_api::DmElem {
                    id: 1,
                    progress_ms: 1_000,
                    mode: 1,
                    fontsize: 25,
                    color: 0xff_ff_ff,
                    content: "stale".into(),
                    weight: 0,
                    mid_hash: String::new(),
                    attr: 0,
                }])),
            );
            assert!(layer.fetching.borrow().contains(&2));
            assert!(!layer.store.borrow().has_segment(2));
            assert!(layer.store.borrow().items().is_empty());

            layer.teardown();
        })
        .expect("glib main context");
    }

    #[test]
    fn seek_target_segment_and_next() {
        // Target well inside segment 2: only segment 2.
        assert_eq!(segment_at(400.0), 2);
        assert!(!next_segment_due(400.0, 2));
        // Target 30 s before segment 2 ends: segment 3 too.
        assert_eq!(segment_at(690.0), 2);
        assert!(next_segment_due(690.0, 2));
    }

    fn load(was_ready: bool, fresh_stash: bool, busy: bool, render: DmRender) -> LoadAction {
        load_action(LoadState {
            was_ready,
            fresh_stash,
            busy,
            has_items: true,
            inserted: false,
            render,
        })
    }

    #[test]
    fn first_file_load_applies_stash_or_lays_out() {
        for r in [DmRender::Overlay, DmRender::Ass] {
            // Layout finished before the file: hand it over, no re-layout.
            assert_eq!(load(false, true, false, r), LoadAction::ApplyStash);
            // Layout still running: it applies itself on completion.
            assert_eq!(load(false, false, true, r), LoadAction::Nothing);
            // Items but nothing stashed (stale / failed layout): lay out.
            assert_eq!(load(false, false, false, r), LoadAction::Layout);
        }
        let empty = LoadState {
            was_ready: false,
            fresh_stash: false,
            busy: false,
            has_items: false,
            inserted: false,
            render: DmRender::Overlay,
        };
        assert_eq!(load_action(empty), LoadAction::Nothing);
    }

    #[test]
    fn same_cid_reload_keeps_overlay_and_readds_ass() {
        // Overlay items stay valid across a reload of the same cid.
        assert_eq!(
            load(true, false, false, DmRender::Overlay),
            LoadAction::Nothing
        );
        assert_eq!(
            load(true, false, true, DmRender::Overlay),
            LoadAction::Nothing
        );
        // libass lost its track with the old file.
        assert_eq!(load(true, false, false, DmRender::Ass), LoadAction::Layout);
        assert_eq!(load(true, false, true, DmRender::Ass), LoadAction::Layout);
        // Fixture: inserted on the first load (nothing laid out before).
        let fixture = LoadState {
            was_ready: false,
            fresh_stash: false,
            busy: false,
            has_items: true,
            inserted: true,
            render: DmRender::Overlay,
        };
        assert_eq!(load_action(fixture), LoadAction::Layout);
    }

    #[test]
    fn normalize_start_pos_clamps_invalid_and_negative() {
        assert_eq!(normalize_start_pos(0.0), 0.0);
        assert_eq!(normalize_start_pos(83.25), 83.25);
        for bad in [-0.1, -100.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(normalize_start_pos(bad), 0.0, "bad={bad}");
        }
    }

    #[test]
    fn reset_cid_clears_start_pos_and_stash_and_overlay_shares_arc() {
        let ctx = glib::MainContext::new();
        ctx.with_thread_default(|| {
            let player = Player::new(&player::PlayerOptions {
                hwdec: "no".into(),
                extra: vec![
                    ("vo".into(), "null".into()),
                    ("ao".into(), "null".into()),
                    ("config".into(), "no".into()),
                    ("load-scripts".into(), "no".into()),
                ],
                ..Default::default()
            })
            .expect("headless player");
            let client = Client::new(bili_api::ClientConfig {
                api_base: "http://127.0.0.1:9".into(),
                persist_session: false,
                ..bili_api::ClientConfig::default()
            })
            .expect("test client");
            let (plan, _) = plan_for(
                RenderMode::Compat,
                EnvRender::Unset,
                VideoPath::GlArea,
                false,
            );
            let layer = DanmakuLayer::new(
                player,
                Arc::new(Stats::default()),
                DanmakuSource::Network {
                    client,
                    cid: 99_999_101,
                },
                plan,
            );

            // Start position normalization and storage.
            assert_eq!(layer.start_pos_s.get(), 0.0);
            layer.set_start_pos(83.5);
            assert_eq!(layer.start_pos_s.get(), 83.5);
            layer.set_start_pos(-4.0);
            assert_eq!(layer.start_pos_s.get(), 0.0);
            layer.set_start_pos(f64::NAN);
            assert_eq!(layer.start_pos_s.get(), 0.0);
            layer.set_start_pos(42.0);
            assert_eq!(layer.start_pos_s.get(), 42.0);

            // Rendered::Overlay shares Arc<[Placed]> through stash and remember_shown without cloning.
            let cfg = LayoutConfig::default();
            let items: Arc<[Placed]> =
                Arc::from(vec![hit_item(1, 42_000, Kind::Scroll, 0.0, 120.0)]);
            *layer.stash.borrow_mut() = Some(Stash {
                seq: layer.layout_gen.get(),
                out: Rendered::Overlay(Arc::clone(&items), cfg.clone()),
            });
            assert_eq!(Arc::strong_count(&items), 2);
            let shown = layer.remember_shown(Arc::clone(&items), &cfg);
            assert!(Arc::ptr_eq(&items, &shown));
            assert!(Arc::ptr_eq(
                &items,
                &layer.shown.borrow().as_ref().expect("shown").items
            ));

            // reset_cid drops start_pos_s, stash, and shown.
            layer.reset_cid(99_999_102);
            assert_eq!(layer.start_pos_s.get(), 0.0);
            assert!(layer.stash.borrow().is_none());
            assert!(layer.shown.borrow().is_none());
            assert_eq!(Arc::strong_count(&items), 2); // local `items` + `shown`

            layer.teardown();
        })
        .expect("glib main context");
    }
}
