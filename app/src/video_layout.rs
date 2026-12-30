//! Video cell layout shared by pages that put `PlayerPage` in a layout
//! tree: fit to the picture DAR (lock, drag follow, grid snap), expanded layout
//! hide / restore, unlocked limits, fill crop and the drag-end ratio
//! write-back.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::layout_build;
use crate::layout_config::{Node, NodePath};
use crate::pages::player::PlayerPage;
use crate::playback_mode::{self, PlaybackSettings};

/// Which fit the video cell locks to. Detail pages map their tree kind;
/// both portrait modes (`Portrait` / `PortraitCapped`) come from
/// `Portrait`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FitFamily {
    Landscape,
    Portrait,
}

/// Whether `root` supports fit for `family`. Landscape fit locks both
/// sides of the video cell, so it needs a split handle on both axes
/// ([`crate::layout_fit::video_has_both_axes`]); without one the lock
/// would crop the picture. Portrait fit only moves the horizontal
/// handles beside the video and works with any tree.
pub fn fit_available(family: FitFamily, root: &Node) -> bool {
    match family {
        FitFamily::Landscape => crate::layout_fit::video_has_both_axes(root),
        FitFamily::Portrait => true,
    }
}

/// Drag-end write-back of the tree's current split ratios.
pub type SaveRatios = Box<dyn Fn(&[(NodePath, f64)])>;
type OnExpanded = Rc<dyn Fn(bool)>;
type OnPictureDar = Rc<dyn Fn(f64) -> bool>;

pub struct VideoLayoutOpen {
    pub player_page: Rc<PlayerPage>,
    pub layout_root: Node,
    pub paneds: Vec<(gtk4::Paned, NodePath)>,
    pub video_path: Vec<gtk4::Widget>,
    pub family: FitFamily,
    /// [`fit_available`] for this tree and family. When false fit never
    /// arms, locks or crops: the toggle stays off and the picture
    /// letterboxes.
    pub fit_available: bool,
    /// False when `layout.json` came from a newer version (TooNew).
    pub autosave: bool,
    /// True for in-app pages: read initial fit from `playback.json`, write
    /// successful user toggles back, and follow changes made in Settings.
    /// False for CLI opens (stays default-on and never writes `playback.json`).
    pub persist_fit: bool,
    /// Explicit initial `fit_user_off` override (used when rebuilding a CLI
    /// detail tree on orientation change so an in-page manual toggle survives).
    pub initial_fit_user_off: Option<bool>,
    /// Drag-end write-back of the tree's current ratios.
    pub save_ratios: SaveRatios,
    /// Picture DAR before mpv reports one (detail: the API page size).
    pub fallback_dar: Box<dyn Fn() -> Option<f64>>,
    pub toast: Box<dyn Fn(&str)>,
    /// Optional host hook run synchronously on expansion changes
    /// (e.g. hiding/restoring the page `HeaderBar` and 1 px surface border).
    pub on_expanded: Option<Box<dyn Fn(bool)>>,
    /// Optional host hook run when mpv reports a natural display aspect.
    /// Returning `true` indicates the host rebuilt/tore down this layout.
    pub on_picture_dar: Option<Box<dyn Fn(f64) -> bool>>,
}

pub struct VideoLayoutHost {
    player_page: Rc<PlayerPage>,
    video_path: Vec<gtk4::Widget>,
    hidden_siblings: RefCell<Vec<(gtk4::Widget, bool)>>,
    /// OS fullscreen or window-fill. Fit is suspended: no crop, no position
    /// writes; pending fits wait for exit.
    expanded: Cell<bool>,
    /// Expansion just ended; the restored layout has not been allocated
    /// yet, so the fit idle waits for the video's next allocation.
    fit_wait_layout: Cell<bool>,
    torn_down: Cell<bool>,
    layout_root: Node,
    paneds: Vec<(gtk4::Paned, NodePath)>,
    family: FitFamily,
    /// See [`VideoLayoutOpen::fit_available`].
    fit_available: bool,
    fit_locked: Cell<bool>,
    applying_fit: Cell<bool>,
    fit_dar: Cell<Option<f64>>,
    /// Picture DAR mpv last reported for the current stream (kept while
    /// fit is off, unlike `fit_dar`); the API DAR stands in before.
    picture_dar: Cell<Option<f64>>,
    /// mpv `panscan=1` as last set by this page ([`Self::set_crop`]).
    fill_crop: Cell<bool>,
    /// This page's user turned fit off; restream keeps it off.
    fit_user_off: Cell<bool>,
    persist_fit: bool,
    fit_listener: RefCell<Option<playback_mode::Listener>>,
    fit_pending: Cell<Option<FitSource>>,
    fit_mode: Cell<FitMode>,
    fit_idle_queued: Cell<bool>,
    cell_resize_pending: Cell<bool>,
    /// External sibling width change (e.g. player vertical tab bar toggle)
    /// requires re-checking portrait capping and crop even when height is unchanged.
    portrait_width_refit: Cell<bool>,
    /// Fixed horizontal sibling width anchor held across consecutive
    /// sidebar transitions so repeated 240 px ↔ 64 px toggles keep the right
    /// panel steady and accumulate 0 px drift.
    sidebar_anchor: Cell<Option<SidebarAnchor>>,
    /// True while `PlayerWindow`'s vertical tab bar animation is running.
    sidebar_transition_active: Cell<bool>,
    /// Transition just finished; waiting for `on_container_width_changed` to
    /// fire after the final target width allocates.
    sidebar_settle_waiting: Cell<bool>,
    /// Final settled allocation landed; the next `run_fit_idle` restores the
    /// horizontal `GtkPaned` resize flags and snaps once to the `q` grid.
    sidebar_settle_pending: Cell<bool>,
    /// Original `(resize_start, resize_end)` flags on the innermost horizontal
    /// video paned, temporarily overridden to `(false, true)` during sidebar
    /// transitions so `UPDATE`-phase `set_position` values land verbatim.
    sidebar_resize_override: RefCell<Option<(gtk4::Paned, bool, bool)>>,
    /// `(sidebar_width, h_max)` recorded at the start of the active transition
    /// (or reversal) so each `UPDATE` step computes exact `target_h_max`.
    sidebar_base_w: Cell<Option<(i32, f64)>>,
    /// Most recent `target_h_max` applied synchronously in `UPDATE` so the
    /// trailing `HIGH_IDLE` skips redundant refits (eliminating 1-frame bounce).
    sidebar_stepped_h_max: Cell<Option<f64>>,
    /// Portrait cell width from the last fit; drag follow must not
    /// recompute it from the already-moved handle.
    fit_width: Cell<f64>,
    /// Cell height used when `fit_width` was last computed. Drag and
    /// width-only resizes keep `fit_width`; only a real height change
    /// (or a new DAR) recomputes it.
    fit_height: Cell<f64>,
    /// This page has already snapped once. Later restream pre-fits and
    /// mpv DAR corrections keep width instead of shrinking.
    fit_applied: Cell<bool>,
    /// `drag-update` already followed this portrait edge; the coalesced
    /// HIGH_IDLE must not `apply_portrait_resize` and fight it by 1–2px.
    portrait_drag_skip_idle: Cell<bool>,
    /// Video handle moved since the last deferred follow (latest wins;
    /// splits beside the video never notify here).
    follow_pending: RefCell<Option<NodePath>>,
    fit_limits: RefCell<layout_build::FitLimits>,
    paned_position_ids: RefCell<Vec<(gtk4::Paned, glib::SignalHandlerId)>>,
    drag_update_ids: RefCell<Vec<(gtk4::GestureDrag, glib::SignalHandlerId)>>,
    /// False when `layout.json` came from a newer version (TooNew).
    autosave: bool,
    /// Snapshot at release: later program changes cannot enter this write.
    ratio_save_queued: RefCell<Vec<(NodePath, f64)>>,
    /// The original ratios live in layout_root. Actual positions can be
    /// clamped in either direction, even after the stream has started.
    use_saved_ratios: Cell<bool>,
    restore_unlocked_pending: Cell<bool>,
    last_fit_base: Cell<Option<(i32, i32)>>,
    /// A recognized handle drag is in progress (GtkPaned owns the
    /// dragged handle until `drag-end`; release snaps it).
    user_drag: Cell<bool>,
    save_ratios_cb: SaveRatios,
    fallback_dar: Box<dyn Fn() -> Option<f64>>,
    toast: Box<dyn Fn(&str)>,
    on_expanded: RefCell<Option<OnExpanded>>,
    on_picture_dar: RefCell<Option<OnPictureDar>>,
}

/// One paned drag gesture's current sequence, for the ratio write-back.
#[derive(Default)]
struct DragTrack {
    /// Snapshot both axes before GTK moves the first handle.
    begin: RefCell<Vec<i32>>,
    active: Cell<bool>,
    /// A `drag-update` of this sequence moved the handle.
    moved: Cell<bool>,
}

#[derive(Clone, Copy)]
enum FitSource {
    Api(f64),
    Mpv(f64),
}

impl FitSource {
    fn dar(self) -> f64 {
        match self {
            Self::Api(d) | Self::Mpv(d) => d,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FitMode {
    Off,
    Landscape,
    Portrait,
    PortraitCapped,
}

impl FitMode {
    /// mpv `panscan=1` while locked in windowed mode. Capped portrait
    /// letterboxes on purpose; Off has no lock. Expansion exit restores
    /// the crop from this too.
    fn crops(self) -> bool {
        matches!(self, Self::Landscape | Self::Portrait)
    }
}

/// Fixed horizontal sibling width (`h.max - video_extent`) held across
/// consecutive sidebar drags and collapse/expand transitions.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SidebarAnchor {
    sibling_width: f64,
    last_max: f64,
    last_extent: f64,
}

/// Reuse `existing` if the horizontal paned's `max` and video `extent` stayed
/// within `2.0 px` of the last settled state (avoiding re-capturing a
/// grid-snapped integer width); otherwise capture a fresh `sibling_width`.
fn capture_or_reuse_anchor(
    existing: Option<SidebarAnchor>,
    extent: f64,
    max: f64,
) -> Option<SidebarAnchor> {
    if !extent.is_finite() || !max.is_finite() || max <= 0.0 || extent <= 0.0 {
        return existing;
    }
    if let Some(anchor) = existing
        && (max - anchor.last_max).abs() <= 2.0
        && (extent - anchor.last_extent).abs() <= 2.0
    {
        return Some(anchor);
    }
    Some(SidebarAnchor {
        sibling_width: (max - extent).max(0.0),
        last_max: max,
        last_extent: extent,
    })
}

/// Initial `fit_user_off` for a newly built layout host.
fn initial_fit_user_off_for(
    persist_fit: bool,
    saved_default_fit: bool,
    override_off: Option<bool>,
) -> bool {
    match override_off {
        Some(off) => off,
        None if persist_fit => !saved_default_fit,
        None => false,
    }
}

/// Persist `detail_default_fit` only for in-app pages and only when the
/// user toggle actually succeeded (rejected toggles never overwrite settings).
fn should_persist_fit(persist: bool, succeeded: bool) -> bool {
    persist && succeeded
}

impl VideoLayoutHost {
    pub fn new(open: VideoLayoutOpen) -> Rc<Self> {
        let VideoLayoutOpen {
            player_page,
            layout_root,
            paneds,
            video_path,
            family,
            fit_available,
            autosave,
            persist_fit,
            initial_fit_user_off,
            save_ratios,
            fallback_dar,
            toast,
            on_expanded,
            on_picture_dar,
        } = open;
        let saved_default_fit = if persist_fit {
            playback_mode::settings().detail_default_fit
        } else {
            true
        };
        let fit_user_off =
            initial_fit_user_off_for(persist_fit, saved_default_fit, initial_fit_user_off);
        let page = Rc::new(Self {
            player_page,
            video_path,
            hidden_siblings: RefCell::new(Vec::new()),
            expanded: Cell::new(false),
            fit_wait_layout: Cell::new(false),
            torn_down: Cell::new(false),
            layout_root,
            paneds,
            family,
            fit_available,
            fit_locked: Cell::new(false),
            applying_fit: Cell::new(false),
            fit_dar: Cell::new(None),
            picture_dar: Cell::new(None),
            fill_crop: Cell::new(false),
            fit_user_off: Cell::new(fit_user_off),
            persist_fit,
            fit_listener: RefCell::new(None),
            fit_pending: Cell::new(None),
            fit_mode: Cell::new(FitMode::Off),
            fit_idle_queued: Cell::new(false),
            cell_resize_pending: Cell::new(false),
            portrait_width_refit: Cell::new(false),
            sidebar_anchor: Cell::new(None),
            sidebar_transition_active: Cell::new(false),
            sidebar_settle_waiting: Cell::new(false),
            sidebar_settle_pending: Cell::new(false),
            sidebar_resize_override: RefCell::new(None),
            sidebar_base_w: Cell::new(None),
            sidebar_stepped_h_max: Cell::new(None),
            fit_width: Cell::new(0.0),
            fit_height: Cell::new(0.0),
            fit_applied: Cell::new(false),
            portrait_drag_skip_idle: Cell::new(false),
            follow_pending: RefCell::new(None),
            fit_limits: RefCell::new(layout_build::FitLimits::default()),
            paned_position_ids: RefCell::new(Vec::new()),
            drag_update_ids: RefCell::new(Vec::new()),
            autosave,
            ratio_save_queued: RefCell::new(Vec::new()),
            use_saved_ratios: Cell::new(family == FitFamily::Landscape),
            restore_unlocked_pending: Cell::new(false),
            last_fit_base: Cell::new(None),
            user_drag: Cell::new(false),
            save_ratios_cb: save_ratios,
            fallback_dar,
            toast,
            on_expanded: RefCell::new(on_expanded.map(Rc::from)),
            on_picture_dar: RefCell::new(on_picture_dar.map(Rc::from)),
        });
        {
            let weak = Rc::downgrade(&page);
            page.player_page.set_on_fit(Rc::new(move |on| {
                let Some(page) = weak.upgrade() else {
                    return true;
                };
                page.set_fit_locked_inner(on, page.persist_fit)
            }));
        }
        if fit_user_off {
            page.player_page.set_fit_toggle(false);
        }
        if persist_fit {
            let weak = Rc::downgrade(&page);
            let listener: playback_mode::Listener = Rc::new(move |s: &PlaybackSettings| {
                if let Some(host) = weak.upgrade() {
                    host.on_default_fit_setting(s.detail_default_fit);
                }
            });
            playback_mode::subscribe(&listener);
            *page.fit_listener.borrow_mut() = Some(listener);
        }
        {
            let weak = Rc::downgrade(&page);
            page.player_page.set_on_display_aspect(Rc::new(move |dar| {
                if let Some(page) = weak.upgrade() {
                    page.on_display_aspect(dar);
                }
            }));
        }
        {
            let weak = Rc::downgrade(&page);
            page.player_page
                .set_on_cell_resized(Rc::new(move |height_changed| {
                    if let Some(page) = weak.upgrade() {
                        page.on_cell_resized(height_changed);
                    }
                }));
        }
        #[cfg(test)]
        live_tests::LAST_HOST.with(|slot| slot.replace(Rc::downgrade(&page)));
        page.connect_fit_follows();
        page.apply_unlocked_limits();
        page
    }

    pub fn set_on_expanded(&self, cb: Option<Box<dyn Fn(bool)>>) {
        *self.on_expanded.borrow_mut() = cb.map(Rc::from);
    }

    pub fn set_on_picture_dar(&self, cb: Option<Box<dyn Fn(f64) -> bool>>) {
        *self.on_picture_dar.borrow_mut() = cb.map(Rc::from);
    }

    /// Seeds mpv's already-known natural DAR onto a freshly rebuilt layout host
    /// so fit-off crop evaluation uses mpv's real DAR rather than stale/missing
    /// API dimensions when no second `PlaybackRestart` will follow.
    pub fn set_picture_dar(&self, dar: Option<f64>) {
        self.picture_dar
            .set(dar.filter(|d| d.is_finite() && *d > 0.0));
    }

    pub(crate) fn fit_user_off(&self) -> bool {
        self.fit_user_off.get()
    }

    #[cfg(test)]
    pub(crate) fn test_apply_expanded(self: &Rc<Self>, expanded: bool) {
        self.apply_expanded(expanded);
    }

    /// Controls merges OS fullscreen notifications with window-fill requests.
    pub fn connect_expansion(self: &Rc<Self>, window: adw::ApplicationWindow) {
        let weak = Rc::downgrade(self);
        self.player_page.bind_expansion(
            window.upcast(),
            Rc::new(move |expanded| {
                if let Some(host) = weak.upgrade() {
                    host.apply_expanded(expanded);
                }
            }),
        );
    }

    /// Restream: drop the old DAR's lock and limits before the new
    /// picture is fitted (`fit_user_off` is kept).
    pub fn clear_fit(&self) {
        self.fit_locked.set(false);
        self.fit_mode.set(FitMode::Off);
        self.fit_dar.set(None);
        self.fit_pending.set(None);
        self.follow_pending.replace(None);
        self.cell_resize_pending.set(false);
        self.portrait_width_refit.set(false);
        self.sidebar_anchor.set(None);
        self.sidebar_settle_waiting.set(false);
        self.sidebar_settle_pending.set(false);
        self.sidebar_base_w.set(None);
        self.sidebar_stepped_h_max.set(None);
        self.restore_sidebar_resize_override();
        layout_build::restore_fit_limits(&mut self.fit_limits.borrow_mut());
        if !self.torn_down.get() {
            self.apply_unlocked_limits();
        }
        // The next stream's DAR is not known yet; its fit (or the fit-off
        // rule once mpv reports the DAR) decides again.
        self.picture_dar.set(None);
        self.set_crop(false);
        self.player_page.clear_fit_toggle();
    }

    /// Arm the first / restream fit: `dar` from the API page size when
    /// known (otherwise mpv's DAR fits later), toggle on, fit idle queued.
    /// Does nothing when the tree does not support fit.
    pub fn arm(self: &Rc<Self>, dar: Option<f64>) {
        if !self.fit_available || self.fit_user_off.get() || self.torn_down.get() {
            return;
        }
        if let Some(dar) = dar {
            self.fit_pending.set(Some(FitSource::Api(dar)));
        }
        self.player_page.set_fit_toggle(true);
        self.queue_fit_idle();
    }

    /// `notify::position` can fire from inside GtkPaned's own size_allocate;
    /// writing positions there leaves a child `child_visible=false` (see
    /// `layout_build::apply_ratio_once`). The guard is checked right away so
    /// our own writes do not echo; the follow itself runs from a high
    /// priority idle, coalesced, before the next frame's layout.
    fn connect_fit_follows(self: &Rc<Self>) {
        let mut ids = Vec::new();
        for (paned, path) in &self.paneds {
            let portrait_edge = self.family == FitFamily::Portrait
                && paned.orientation() == gtk4::Orientation::Horizontal
                && crate::layout_fit::split_video_side(&self.layout_root, path).is_some();
            if self.use_saved_ratios.get() || portrait_edge {
                let weak = Rc::downgrade(self);
                let id = paned.connect_notify_local(Some("max-position"), move |_, _| {
                    let Some(page) = weak.upgrade() else { return };
                    if portrait_edge {
                        if matches!(
                            page.fit_mode.get(),
                            FitMode::Portrait | FitMode::PortraitCapped
                        ) && !page.applying_fit.get()
                        {
                            page.schedule_width_refit();
                        }
                        return;
                    }
                    if !page.use_saved_ratios.get()
                        || page.torn_down.get()
                        || page.is_expanded()
                        || page.fit_wait_layout.get()
                        || page.applying_fit.get()
                    {
                        return;
                    }
                    // A constrained handle may not move when the window grows.
                    // Record the allocation change, never write inside it.
                    if page.fit_mode.get() == FitMode::Off && !page.fit_applied.get() {
                        page.restore_unlocked_pending.set(true);
                    } else if page.fit_mode.get() == FitMode::Landscape {
                        page.cell_resize_pending.set(true);
                    } else {
                        return;
                    }
                    page.queue_fit_idle();
                });
                ids.push((paned.clone(), id));
            }
            // Splits beside the video (live room | streamer) are no fit
            // handle. A window resize moves them right after the video
            // handle; as the latest `follow_pending` they would replace
            // it with a follow that finds no handle (BW maximize left the
            // widened cell off DAR).
            if crate::layout_fit::split_video_side(&self.layout_root, path).is_none() {
                continue;
            }
            let weak = Rc::downgrade(self);
            let path_n = path.clone();
            let id = paned.connect_notify_local(Some("position"), move |_, _| {
                let Some(page) = weak.upgrade() else {
                    return;
                };
                // Expansion hide / restore moves handles; not user drags.
                if page.applying_fit.get()
                    || page.torn_down.get()
                    || page.is_expanded()
                    || page.fit_wait_layout.get()
                {
                    return;
                }
                // Off: the cell-resize hook re-checks the crop once the
                // moved handle is allocated; nothing to follow here.
                if page.fit_mode.get() == FitMode::Off && page.fit_pending.get().is_none() {
                    return;
                }
                page.follow_pending.replace(Some(path_n.clone()));
                page.queue_fit_idle();
            });
            ids.push((paned.clone(), id));
        }
        *self.paned_position_ids.borrow_mut() = ids;

        // A user drag moves one handle from GtkPaned's own drag gesture,
        // during event handling and before this frame's layout. Following
        // right there lets both handles land in the same layout, so no
        // frame shows an off-DAR cell (the idle above runs a frame late).
        // Handlers run in connect order, so GtkPaned has already moved
        // the handle.
        let mut drag_ids = Vec::new();
        for (index, (paned, path)) in self.paneds.iter().enumerate() {
            for gesture in layout_build::paned_drag_gestures(paned) {
                let track = Rc::new(DragTrack::default());
                let id = gesture.connect_drag_begin({
                    let track = Rc::clone(&track);
                    let weak = Rc::downgrade(self);
                    move |g, _, _| {
                        track.begin.borrow_mut().clear();
                        track.moved.set(false);
                        track.active.set(false);
                        let Some(page) = weak.upgrade() else { return };
                        let recognized = layout_build::drag_recognized(g);
                        let candidate = g.is::<gtk4::GesturePan>()
                            && g.current_sequence().is_some_and(|seq| {
                                g.sequence_state(&seq) != gtk4::EventSequenceState::Denied
                            });
                        if page.is_expanded()
                            || page.fit_wait_layout.get()
                            || (!recognized && !candidate)
                        {
                            return;
                        }
                        *track.begin.borrow_mut() =
                            page.paneds.iter().map(|(p, _)| p.position()).collect();
                        if recognized && !g.is::<gtk4::GesturePan>() {
                            page.begin_drag(&track);
                        }
                    }
                });
                drag_ids.push((gesture.clone(), id));
                let id = gesture.connect_drag_update({
                    let track = Rc::clone(&track);
                    let weak = Rc::downgrade(self);
                    let path = path.clone();
                    move |g, _, _| {
                        let Some(page) = weak.upgrade() else { return };
                        if track.begin.borrow().is_empty()
                            || !layout_build::drag_recognized(g)
                            || page.is_expanded()
                            || page.fit_wait_layout.get()
                        {
                            return;
                        }
                        if !track.active.get() {
                            page.begin_drag(&track);
                        }
                        if page.paneds[index].0.position() != track.begin.borrow()[index] {
                            track.moved.set(true);
                        }
                        page.apply_drag_follow(&path);
                    }
                });
                drag_ids.push((gesture.clone(), id));
                let weak = Rc::downgrade(self);
                let path = path.clone();
                let id = gesture.connect_drag_end(move |_, _, _| {
                    let begin = track.begin.take();
                    if !track.active.replace(false) {
                        return;
                    }
                    let Some(page) = weak.upgrade() else { return };
                    page.user_drag.set(false);
                    if track.moved.replace(false)
                        && !page.is_expanded()
                        && !page.fit_wait_layout.get()
                    {
                        page.snap_released_handle(&path);
                        if page
                            .paneds
                            .iter()
                            .zip(begin)
                            .any(|((p, _), pos)| p.position() != pos)
                        {
                            page.queue_ratio_save();
                        }
                    }
                    if page.fit_pending.get().is_some() {
                        page.queue_fit_idle();
                    }
                });
                drag_ids.push((gesture, id));
            }
        }
        *self.drag_update_ids.borrow_mut() = drag_ids;
    }

    fn begin_drag(&self, track: &DragTrack) {
        track.active.set(true);
        self.user_drag.set(true);
        self.use_saved_ratios.set(false);
        self.sidebar_anchor.set(None);
        self.sidebar_base_w.set(None);
        self.sidebar_stepped_h_max.set(None);
        self.restore_sidebar_resize_override();
        self.player_page.hide_osd_now();
    }

    fn snap_released_handle(&self, path: &NodePath) {
        if self.torn_down.get() || self.is_expanded() || self.fit_wait_layout.get() {
            return;
        }
        // Landscape lock: both axes onto the grid at DAR in one write
        // (`user_drag` is already false). Our own writes are not echoed
        // as follows, and a follow idle still queued from the drag
        // re-runs the same idempotent release.
        if self.fit_mode.get() == FitMode::Landscape && self.fit_locked.get() {
            self.apply_landscape_follow(path);
            return;
        }
        let Some(video) = self.video_path.last() else {
            return;
        };
        let q = layout_build::snap_quantum_of(video);
        let snapped =
            layout_build::snap_dragged_handle(&self.paneds, &self.layout_root, video, path, q);
        // The release `drag-update` may have set the portrait skip flag;
        // the snap write is not followed by any `drag-update`, so the
        // follow idle it queues must run or the other edge stays put.
        if snapped {
            self.portrait_drag_skip_idle.set(false);
        }
    }

    /// Freeze the snapped positions before a late DAR or tab change.
    fn queue_ratio_save(self: &Rc<Self>) {
        if !self.autosave || self.is_expanded() || self.torn_down.get() {
            return;
        }
        let ratios = layout_build::current_ratios(&self.paneds);
        if ratios.is_empty() || !self.ratio_save_queued.replace(ratios).is_empty() {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(page) = weak.upgrade() {
                page.save_ratios();
            }
        });
    }

    fn save_ratios(&self) {
        let ratios = self.ratio_save_queued.take();
        if !ratios.is_empty() && !self.torn_down.get() && self.autosave && !self.is_expanded() {
            (self.save_ratios_cb)(&ratios);
        }
    }

    /// Before the first lock (including default-off), restore the real
    /// fraction after a configure instead of scaling a clamped position.
    fn recover_initial_clamps(&self) {
        if !self.restore_unlocked_pending.replace(false)
            || !self.use_saved_ratios.get()
            || self.fit_applied.get()
            || self.fit_mode.get() != FitMode::Off
        {
            return;
        }
        self.applying_fit.set(true);
        for (paned, path) in &self.paneds {
            if let Some(Node::Split { ratio, .. }) =
                crate::layout_fit::node_at(&self.layout_root, path)
                && let Some((_, pos)) = layout_build::ratio_position(paned, *ratio)
                && paned.position() != pos
            {
                paned.set_position(pos);
            }
        }
        self.applying_fit.set(false);
    }

    fn queue_fit_idle(self: &Rc<Self>) {
        if self.fit_idle_queued.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_full(glib::Priority::HIGH_IDLE, move || {
            if let Some(page) = weak.upgrade() {
                page.fit_idle_queued.set(false);
                page.run_fit_idle();
            }
            glib::ControlFlow::Break
        });
    }

    pub(crate) fn is_expanded(&self) -> bool {
        self.expanded.get()
    }

    fn run_fit_idle(&self) {
        if self.torn_down.get() || self.applying_fit.get() {
            return;
        }
        if self.is_expanded() {
            // Pending fit / resize / follow stay for exit.
            return;
        }
        if self.fit_wait_layout.get() {
            return;
        }
        self.recover_initial_clamps();
        // Always consume: a drag that never queued this idle must not
        // leave the flag set for a later window-size notify.
        let skip_drag = self.portrait_drag_skip_idle.replace(false);
        if !self.user_drag.get() && self.try_apply_pending_fit() {
            self.follow_pending.take();
            self.cell_resize_pending.set(false);
            self.sidebar_settle_pending.set(false);
            return;
        }
        let moved = self.follow_pending.take();
        let resized = self.cell_resize_pending.replace(false);
        let portrait_width_refit = self.portrait_width_refit.replace(false);
        let transition_active =
            self.sidebar_transition_active.get() || self.sidebar_settle_waiting.get();
        let settle_pending = !transition_active && self.sidebar_settle_pending.replace(false);
        let matches_stepped_h_max = || {
            self.sidebar_stepped_h_max.get().is_some_and(|stepped| {
                layout_build::innermost_horizontal_extent(&self.paneds, &self.layout_root)
                    .is_some_and(|(_, cur_max)| (cur_max - stepped).abs() <= 1.0)
            })
        };
        match self.fit_mode.get() {
            FitMode::Off => {
                if !self.user_drag.get() {
                    if transition_active {
                        if !matches_stepped_h_max() {
                            self.refit_off_anchored(None, false);
                        }
                    } else if settle_pending {
                        self.restore_sidebar_resize_override();
                        self.sidebar_base_w.set(None);
                        self.sidebar_stepped_h_max.set(None);
                        self.refit_off_anchored(None, true);
                    }
                }
            }
            FitMode::Landscape => {
                if self.user_drag.get() {
                    // Mid-drag the cell change is the drag itself;
                    // refitting would move the handle GtkPaned is
                    // panning. Release snaps it instead.
                    if let Some(moved) = moved {
                        self.apply_landscape_follow(&moved);
                    }
                } else if transition_active {
                    if (resized || moved.is_some()) && !matches_stepped_h_max() {
                        self.refit_landscape_anchored(None, false);
                    }
                } else if settle_pending {
                    self.restore_sidebar_resize_override();
                    self.sidebar_base_w.set(None);
                    self.sidebar_stepped_h_max.set(None);
                    self.refit_landscape_anchored(None, true);
                } else if resized || moved.is_some() {
                    self.refit_landscape_resize(moved.as_ref());
                }
            }
            FitMode::Portrait | FitMode::PortraitCapped => {
                if portrait_width_refit && let Some(dar) = self.fit_dar.get() {
                    self.apply_fit_and_lock(dar, true);
                } else if resized || (moved.is_some() && !skip_drag) {
                    self.apply_portrait_resize();
                }
            }
        }
        self.refresh_fill_crop();
    }

    fn schedule_width_refit(self: &Rc<Self>) {
        if self.torn_down.get()
            || self.is_expanded()
            || self.fit_wait_layout.get()
            || self.user_drag.get()
            || self.sidebar_transition_active.get()
        {
            return;
        }
        if self.sidebar_settle_waiting.replace(false) {
            self.sidebar_settle_pending.set(true);
        }
        match self.fit_mode.get() {
            FitMode::Landscape => {
                self.cell_resize_pending.set(true);
                self.queue_fit_idle();
            }
            FitMode::Portrait | FitMode::PortraitCapped => {
                self.portrait_width_refit.set(true);
                self.cell_resize_pending.set(true);
                self.queue_fit_idle();
            }
            FitMode::Off => {
                self.queue_fit_idle();
            }
        }
    }

    fn install_sidebar_resize_override(&self) {
        if self.sidebar_resize_override.borrow().is_some() {
            return;
        }
        // Do not overwrite `apply_portrait_limits`'s own resize flags while
        // locked in Portrait mode.
        if self.family == FitFamily::Portrait && self.fit_mode.get() != FitMode::Off {
            return;
        }
        let Some(paned) = layout_build::innermost_horizontal_paned(&self.paneds, &self.layout_root)
        else {
            return;
        };
        let orig_start = paned.resizes_start_child();
        let orig_end = paned.resizes_end_child();
        // GTK4 applies `set_position` written during `UPDATE` verbatim when
        // `resize_start = false, resize_end = true` (without adding delta or
        // delta/2 in `size_allocate`), for both `video_in_start` directions.
        paned.set_resize_start_child(false);
        paned.set_resize_end_child(true);
        *self.sidebar_resize_override.borrow_mut() = Some((paned, orig_start, orig_end));
    }

    fn restore_sidebar_resize_override(&self) {
        if let Some((paned, orig_start, orig_end)) =
            self.sidebar_resize_override.borrow_mut().take()
        {
            paned.set_resize_start_child(orig_start);
            paned.set_resize_end_child(orig_end);
        }
    }

    /// Anchor the horizontal sibling width across `PlayerWindow`'s vertical tab
    /// bar transitions so the video + intro column absorbs expand/collapse
    /// deltas before the right panel moves, and update limits + positions
    /// synchronously in `UPDATE` before GTK4's `LAYOUT`.
    pub fn set_sidebar_transition(self: &Rc<Self>, active: bool, sidebar_width: i32) {
        if self.torn_down.get() {
            self.sidebar_transition_active.set(false);
            self.sidebar_settle_waiting.set(false);
            self.sidebar_settle_pending.set(false);
            self.sidebar_anchor.set(None);
            self.sidebar_base_w.set(None);
            self.sidebar_stepped_h_max.set(None);
            self.restore_sidebar_resize_override();
            return;
        }
        if active {
            self.use_saved_ratios.set(false);
            let was_active = self.sidebar_transition_active.replace(true);
            let was_settling = self.sidebar_settle_waiting.replace(false)
                | self.sidebar_settle_pending.replace(false);
            if !was_active && !was_settling {
                self.capture_or_reuse_sidebar_anchor();
            }
            let cur_h_max = self
                .sidebar_stepped_h_max
                .get()
                .filter(|_| was_active || was_settling)
                .or_else(|| {
                    layout_build::innermost_horizontal_extent(&self.paneds, &self.layout_root)
                        .map(|(_, max)| max)
                });
            if let Some(h_max) = cur_h_max {
                self.sidebar_base_w.set(Some((sidebar_width, h_max)));
            }
            self.install_sidebar_resize_override();
        } else {
            let was_active = self.sidebar_transition_active.replace(false);
            if was_active {
                // Keep `sidebar_resize_override` active through the final
                // target-width `LAYOUT`; `settle_pending` restores it.
                self.sidebar_settle_waiting.set(true);
                self.on_container_width_changed();
            }
        }
    }

    /// Synchronously apply `FitLimits` and paned positions during frame clock
    /// `UPDATE` when `VerticalTabBar` changes width so the upcoming `LAYOUT`
    /// renders the exact fixed-sibling geometry on the very same frame.
    pub fn on_sidebar_width_step(&self, sidebar_width: i32) {
        if self.torn_down.get()
            || self.is_expanded()
            || self.fit_wait_layout.get()
            || self.user_drag.get()
            || !self.sidebar_transition_active.get()
        {
            return;
        }
        if self.sidebar_base_w.get().is_none()
            && let Some((_, h_max)) =
                layout_build::innermost_horizontal_extent(&self.paneds, &self.layout_root)
        {
            self.sidebar_base_w.set(Some((sidebar_width, h_max)));
        }
        let Some((base_sw, base_h_max)) = self.sidebar_base_w.get() else {
            return;
        };
        let target_h_max = (base_h_max + f64::from(base_sw - sidebar_width)).max(1.0);
        match self.fit_mode.get() {
            FitMode::Landscape => {
                self.refit_landscape_anchored(Some(target_h_max), false);
                self.sidebar_stepped_h_max.set(Some(target_h_max));
            }
            FitMode::Off => {
                self.refit_off_anchored(Some(target_h_max), false);
                self.sidebar_stepped_h_max.set(Some(target_h_max));
            }
            FitMode::Portrait | FitMode::PortraitCapped => {}
        }
    }

    fn capture_or_reuse_sidebar_anchor(&self) {
        let Some((extent, max)) =
            layout_build::innermost_horizontal_extent(&self.paneds, &self.layout_root)
        else {
            return;
        };
        let next = capture_or_reuse_anchor(self.sidebar_anchor.get(), extent, max);
        self.sidebar_anchor.set(next);
    }

    fn refit_landscape_anchored(&self, override_h_max: Option<f64>, snap_to_grid: bool) {
        let Some(dar) = self.fit_dar.get() else {
            return;
        };
        let Some(video) = self.video_path.last() else {
            return;
        };
        if self.sidebar_anchor.get().is_none() {
            self.capture_or_reuse_sidebar_anchor();
        }
        let Some(mut anchor) = self.sidebar_anchor.get() else {
            self.refit_landscape_resize(None);
            return;
        };
        let q = layout_build::snap_quantum_of(video);
        self.applying_fit.set(true);
        if let Some(target_h_max) = override_h_max {
            layout_build::apply_fit_limits_for_h_max(
                &self.paneds,
                &self.layout_root,
                dar,
                &mut self.fit_limits.borrow_mut(),
                target_h_max,
            );
        } else {
            self.refresh_fit_limits();
        }
        let result = layout_build::refit_landscape_anchored(
            video,
            &self.paneds,
            &self.layout_root,
            anchor.sibling_width,
            override_h_max,
            dar,
            q,
            snap_to_grid,
        );
        self.applying_fit.set(false);
        if snap_to_grid && let Some((settled_extent, max)) = result {
            anchor.last_max = max;
            anchor.last_extent = settled_extent;
            self.sidebar_anchor.set(Some(anchor));
        }
    }

    fn refit_off_anchored(&self, override_h_max: Option<f64>, update_anchor: bool) {
        if self.sidebar_anchor.get().is_none() {
            self.capture_or_reuse_sidebar_anchor();
        }
        let Some(mut anchor) = self.sidebar_anchor.get() else {
            return;
        };
        self.applying_fit.set(true);
        let result = layout_build::apply_horizontal_anchored(
            &self.paneds,
            &self.layout_root,
            anchor.sibling_width,
            override_h_max,
        );
        self.applying_fit.set(false);
        if update_anchor && let Some((settled_extent, max)) = result {
            anchor.last_max = max;
            anchor.last_extent = settled_extent;
            self.sidebar_anchor.set(Some(anchor));
        }
    }

    /// Re-evaluate fit / crop after an external sibling (such as
    /// `PlayerWindow`'s collapsible vertical tab bar) changes the container
    /// width. Waits for the video view's next allocation so GTK finishes
    /// laying out the new paned widths first (matching `apply_expanded` exit),
    /// queuing an allocation pass on mapped `VideoView`s so `set_on_next_allocate`
    /// still fires even when `width_request` already settled on an earlier frame;
    /// falls back to `DEFAULT_IDLE` only when there is no mapped `VideoView`
    /// (e.g. GtkGLArea).
    pub fn on_container_width_changed(self: &Rc<Self>) {
        if self.torn_down.get() || self.is_expanded() || self.fit_wait_layout.get() {
            return;
        }
        let weak = Rc::downgrade(self);
        let hooked = self.player_page.set_on_next_allocate(Rc::new(move || {
            if let Some(host) = weak.upgrade() {
                host.schedule_width_refit();
            }
        }));
        if hooked && self.player_page.queue_video_allocate() {
            return;
        }
        if hooked {
            self.player_page.clear_on_next_allocate();
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_full(glib::Priority::DEFAULT_IDLE, move || {
            if let Some(host) = weak.upgrade() {
                host.schedule_width_refit();
            }
            glib::ControlFlow::Break
        });
    }

    fn try_apply_pending_fit(&self) -> bool {
        let Some(source) = self.fit_pending.get() else {
            return false;
        };
        if !self.paneds_ready() {
            return false;
        }
        let Some(video) = self.video_path.last() else {
            return false;
        };
        if video.width() <= 0 || video.height() <= 0 {
            return false;
        }
        self.fit_pending.set(None);
        // First snap on this page may shrink; restream pre-fits keep width.
        if self.apply_fit_and_lock(source.dar(), !self.fit_applied.get()) {
            true
        } else {
            if self.fit_pending.get().is_none() {
                self.fit_pending.set(Some(source));
            }
            false
        }
    }

    fn paneds_ready(&self) -> bool {
        self.paneds.iter().all(|(paned, path)| {
            if crate::layout_fit::split_video_side(&self.layout_root, path).is_none() {
                true
            } else {
                layout_build::usable_max_position(paned).is_some()
            }
        })
    }

    fn on_display_aspect(self: &Rc<Self>, dar: f64) {
        if self.torn_down.get() || !dar.is_finite() || dar <= 0.0 {
            return;
        }
        self.picture_dar.set(Some(dar));
        let on_picture_dar = self.on_picture_dar.borrow().clone();
        if let Some(cb) = on_picture_dar
            && cb(dar)
        {
            return;
        }
        if self.torn_down.get() {
            return;
        }
        // No fit to start or refit, and no crop to re-check (never on).
        if !self.fit_available {
            return;
        }
        // Pending is empty when the API omitted width/height (R2: skip
        // the preview and wait for mpv) or the first apply has not run
        // yet. Only a user turning the toggle off should ignore DAR.
        if self.fit_user_off.get() {
            // Fit stays off; the crop rule still follows the real DAR.
            if self.fit_mode.get() == FitMode::Off && !self.fit_wait_layout.get() {
                self.refresh_fill_crop();
            }
            return;
        }
        if let Some(old) = self.fit_dar.get()
            && old > 0.0
            && (dar - old).abs() / old < 0.01
        {
            return;
        }
        if self.is_expanded() || self.fit_wait_layout.get() {
            self.fit_pending.set(Some(FitSource::Mpv(dar)));
            return;
        }
        if self.user_drag.get() || self.fit_pending.get().is_some() || !self.paneds_ready() {
            self.fit_pending.set(Some(FitSource::Mpv(dar)));
            self.queue_fit_idle();
            return;
        }
        self.refit_with_dar(dar);
    }

    /// Video allocation changed. Landscape refits on any change outside a
    /// drag (a window width change moves no handle in some trees and
    /// leaves the height off the DAR); portrait realigns on height
    /// changes and rechecks width while capped; Off
    /// re-checks the crop rule on any change. All from the idle, which
    /// runs after this allocation.
    fn on_cell_resized(self: &Rc<Self>, height_changed: bool) {
        if self.torn_down.get() || self.applying_fit.get() {
            return;
        }
        // Real allocation after returning to normal layout (height changed); the
        // one-shot next-allocate hook may not have fired yet.
        if height_changed && !self.is_expanded() {
            self.fit_wait_layout.set(false);
        }
        match self.fit_mode.get() {
            FitMode::Portrait | FitMode::PortraitCapped => {
                if height_changed
                    || (self.fit_mode.get() == FitMode::PortraitCapped && !self.user_drag.get())
                {
                    self.cell_resize_pending.set(true);
                    self.queue_fit_idle();
                }
            }
            FitMode::Landscape => {
                self.cell_resize_pending.set(true);
                self.queue_fit_idle();
            }
            FitMode::Off => self.queue_fit_idle(),
        }
    }

    fn set_fit_locked_inner(self: &Rc<Self>, on: bool, persist: bool) -> bool {
        if self.torn_down.get() {
            return false;
        }
        if !on {
            self.use_saved_ratios.set(false);
            self.fit_user_off.set(true);
            self.fit_locked.set(false);
            self.fit_mode.set(FitMode::Off);
            self.fit_dar.set(None);
            self.fit_pending.set(None);
            self.sidebar_anchor.set(None);
            self.sidebar_base_w.set(None);
            self.sidebar_stepped_h_max.set(None);
            self.restore_sidebar_resize_override();
            layout_build::restore_fit_limits(&mut self.fit_limits.borrow_mut());
            self.apply_unlocked_limits();
            // The cell is still the locked one (DAR within a grid step):
            // keep cropping that step instead of showing a 1px bar (R9).
            self.refresh_fill_crop();
            if should_persist_fit(persist, true) {
                // Save failure is logged by `update`; the toggle still applies.
                let _ = playback_mode::update(|s| s.detail_default_fit = false);
            }
            return true;
        }
        if !self.fit_available {
            (self.toast)("当前布局不支持贴紧视频");
            return false;
        }
        let Some(dar) = self
            .player_page
            .video_display_aspect()
            .or(self.fit_dar.get())
            .or_else(|| (self.fallback_dar)())
        else {
            (self.toast)("尚未读到画面比例");
            return false;
        };
        // Clear the user-off mark only once the toggle stays on; a failed
        // turn-on reverts the button, so it must not re-arm restreams or
        // leave a pending fit behind. Expansion (button hidden) defers.
        let ok = if self.is_expanded() || self.fit_wait_layout.get() {
            self.fit_pending.set(Some(FitSource::Mpv(dar)));
            true
        } else if self.paneds_ready() {
            self.apply_fit_and_lock(dar, true)
        } else {
            self.fit_pending.set(Some(FitSource::Mpv(dar)));
            self.queue_fit_idle();
            true
        };
        if ok {
            self.fit_user_off.set(false);
            if should_persist_fit(persist, true) {
                // Save failure is logged by `update`; the toggle still applies.
                let _ = playback_mode::update(|s| s.detail_default_fit = true);
            }
        } else {
            self.fit_pending.set(None);
        }
        ok
    }

    /// Reverse sync when the user flips 「详情页默认贴紧视频」 in Settings
    /// while this page is open. Never writes back to `playback.json` and never
    /// shows rejection toasts if this tree cannot fit or has no DAR yet.
    fn on_default_fit_setting(self: &Rc<Self>, want: bool) {
        if self.torn_down.get() {
            return;
        }
        if !want {
            if !self.fit_user_off.get() || self.fit_locked.get() || self.fit_pending.get().is_some()
            {
                self.set_fit_locked_inner(false, false);
                self.player_page.set_fit_toggle(false);
            }
        } else if self.fit_user_off.get() {
            self.fit_user_off.set(false);
            if !self.fit_available {
                return;
            }
            let dar = self
                .player_page
                .video_display_aspect()
                .or(self.fit_dar.get())
                .or_else(|| (self.fallback_dar)());
            let video_ready = self
                .video_path
                .last()
                .is_some_and(|v| v.width() > 0 && v.height() > 0);
            if dar.is_some() && video_ready && self.paneds_ready() && !self.is_expanded() {
                if self.set_fit_locked_inner(true, false) {
                    self.player_page.set_fit_toggle(true);
                }
            } else {
                self.arm(dar);
            }
        }
    }

    fn apply_fit_and_lock(&self, dar: f64, shrink: bool) -> bool {
        if self.torn_down.get() || !self.fit_available {
            return false;
        }
        if self.is_expanded() {
            if self.fit_pending.get().is_none() {
                self.fit_pending.set(Some(FitSource::Mpv(dar)));
            }
            return false;
        }
        let Some(video) = self.video_path.last() else {
            return false;
        };
        if video.width() <= 0 || video.height() <= 0 {
            self.fit_pending.set(Some(FitSource::Api(dar)));
            return false;
        }
        self.recover_initial_clamps();
        self.fit_dar.set(Some(dar));
        self.sidebar_anchor.set(None);
        self.applying_fit.set(true);
        let q = layout_build::snap_quantum_of(video);
        let landscape = self.family == FitFamily::Landscape;
        let grid = layout_build::video_grid_cell(video, q);
        let mode = if landscape {
            if shrink {
                // Plan against the upcoming natural sibling and locked minima.
                layout_build::apply_fit_limits(
                    &self.paneds,
                    &self.layout_root,
                    dar,
                    &mut self.fit_limits.borrow_mut(),
                );
                layout_build::apply_fit_to_video_q(
                    video,
                    &self.paneds,
                    &self.layout_root,
                    dar,
                    q,
                    grid,
                );
            } else {
                layout_build::refit_keep_width_q(
                    video,
                    &self.paneds,
                    &self.layout_root,
                    dar,
                    q,
                    grid,
                );
            }
            if self.use_saved_ratios.get() {
                self.last_fit_base.set(layout_build::landscape_ratio_base(
                    &self.paneds,
                    &self.layout_root,
                ));
            }
            self.fit_applied.set(true);
            FitMode::Landscape
        } else {
            let fit_res = {
                let saved = self.fit_limits.borrow();
                layout_build::apply_portrait_fit_q(
                    video,
                    &self.paneds,
                    &self.layout_root,
                    dar,
                    grid.size.1,
                    q,
                    Some(&saved),
                )
            };
            match fit_res {
                Some(fit) => {
                    self.fit_width.set(fit.width);
                    self.fit_height.set(grid.size.1);
                    if fit.capped {
                        FitMode::PortraitCapped
                    } else {
                        FitMode::Portrait
                    }
                }
                None => {
                    self.applying_fit.set(false);
                    self.fit_dar.set(None);
                    return false;
                }
            }
        };
        self.applying_fit.set(false);
        self.fit_mode.set(mode);
        self.fit_locked.set(mode != FitMode::Off);
        if !landscape || !shrink {
            self.refresh_fit_limits();
        }
        self.refresh_fill_crop();
        true
    }

    fn refit_with_dar(&self, dar: f64) {
        // Missing API width/height still uses shrink for the page's first
        // snap; later mpv DAR corrections keep width.
        let shrink = self.family != FitFamily::Landscape || !self.fit_applied.get();
        self.apply_fit_and_lock(dar, shrink);
    }

    fn apply_drag_follow(&self, moved_path: &NodePath) {
        if !self.fit_locked.get()
            || self.applying_fit.get()
            || self.torn_down.get()
            || self.is_expanded()
        {
            return;
        }
        match self.fit_mode.get() {
            FitMode::Off => {}
            FitMode::Landscape => self.apply_landscape_follow(moved_path),
            FitMode::Portrait | FitMode::PortraitCapped => {
                self.applying_fit.set(true);
                let followed = {
                    let saved = self.fit_limits.borrow();
                    layout_build::follow_portrait_drag(
                        moved_path,
                        &self.paneds,
                        &self.layout_root,
                        self.fit_width.get(),
                        Some(&saved),
                    )
                };
                if followed {
                    self.portrait_drag_skip_idle.set(
                        crate::layout_fit::portrait_skip_idle_after_drag(
                            self.follow_pending.borrow().is_some(),
                        ),
                    );
                    self.refresh_fit_limits();
                    self.applying_fit.set(false);
                } else {
                    // Vertical split (free) or a single pinned edge. The
                    // cell height read here is still the old allocation;
                    // `on_cell_resized` refits once the new height lands.
                    self.applying_fit.set(false);
                    self.apply_portrait_resize();
                }
            }
        }
    }

    /// Mid-drag (`user_drag`) the other axis follows to 1 px, off the
    /// grid; on release (`drag-end`, `user_drag` cleared) both edges go
    /// on the grid at DAR. Follows outside a drag go through
    /// [`Self::refit_landscape_resize`].
    fn apply_landscape_follow(&self, moved_path: &NodePath) {
        let Some(dar) = self.fit_dar.get() else {
            return;
        };
        let Some(video) = self.video_path.last() else {
            return;
        };
        self.applying_fit.set(true);
        if self.user_drag.get() {
            layout_build::follow_dar_drag(moved_path, &self.paneds, &self.layout_root, dar);
        } else {
            let q = layout_build::snap_quantum_of(video);
            layout_build::release_dar_drag(
                moved_path,
                video,
                &self.paneds,
                &self.layout_root,
                dar,
                q,
            );
        }
        self.refresh_fit_limits();
        self.applying_fit.set(false);
    }

    /// Landscape lock after the cell or a video handle changed outside a
    /// drag (window resize / maximize, expansion exit, a follow idle left
    /// over after release): the cell holds the DAR again with both handle
    /// edges on the grid ([`layout_build::refit_landscape_after_resize`]).
    /// Program positions, never written back to `layout.json`.
    fn refit_landscape_resize(&self, moved: Option<&NodePath>) {
        let Some(dar) = self.fit_dar.get() else {
            return;
        };
        let Some(video) = self.video_path.last() else {
            return;
        };
        let q = layout_build::snap_quantum_of(video);
        self.applying_fit.set(true);
        // Lock limits for the new extents first: the old ones (from the
        // window before the resize) would stop the other axis short.
        self.refresh_fit_limits();
        // A DAR correction or a restream can resize the video without
        // changing either split base. Preserve the keep-width result then.
        let base = self
            .use_saved_ratios
            .get()
            .then(|| layout_build::landscape_ratio_base(&self.paneds, &self.layout_root))
            .flatten();
        if let Some(base) = base
            && self.last_fit_base.replace(Some(base)) != Some(base)
        {
            layout_build::refit_saved_ratios(video, &self.paneds, &self.layout_root, dar, q, base);
        } else {
            layout_build::refit_landscape_after_resize(
                moved,
                video,
                &self.paneds,
                &self.layout_root,
                dar,
                q,
            );
        }
        self.applying_fit.set(false);
    }

    fn apply_portrait_resize(&self) {
        let Some(dar) = self.fit_dar.get() else {
            return;
        };
        let Some(video) = self.video_path.last() else {
            return;
        };
        // Same aligned height `fit_height` was stored from (996 for a
        // window-bounded 997 cell).
        let q = layout_build::snap_quantum_of(video);
        let h = layout_build::video_grid_cell(video, q).size.1;
        let prev = self.fit_height.get();
        let locked = self.fit_width.get();
        if self.fit_mode.get() == FitMode::Portrait
            && prev > 0.0
            && locked > 0.0
            && (h - prev).abs() <= 1.0
        {
            self.applying_fit.set(true);
            {
                let saved = self.fit_limits.borrow();
                layout_build::apply_portrait_keep_width(
                    &self.paneds,
                    &self.layout_root,
                    locked,
                    Some(&saved),
                );
            }
            self.applying_fit.set(false);
            self.refresh_fit_limits();
            return;
        }
        self.apply_fit_and_lock(dar, true);
    }

    /// mpv `panscan` from [`wants_fill_crop`] for the current cell.
    fn refresh_fill_crop(&self) {
        let cell = self
            .video_path
            .last()
            .map(|v| (f64::from(v.width()), f64::from(v.height())));
        let q = self
            .video_path
            .last()
            .map_or(1.0, layout_build::snap_quantum_of);
        let dar = self.picture_dar.get().or_else(|| (self.fallback_dar)());
        self.set_crop(wants_fill_crop(
            self.fit_available,
            self.fit_mode.get(),
            self.is_expanded(),
            cell,
            dar,
            q,
        ));
    }

    fn set_crop(&self, on: bool) {
        if self.fill_crop.replace(on) != on {
            tracing::debug!(on, mode = ?self.fit_mode.get(), "detail fill crop");
            self.player_page.set_fill_crop(on);
        }
    }

    fn apply_unlocked_limits(&self) {
        let Some(video) = self.video_path.last() else {
            return;
        };
        layout_build::apply_unlocked_limits(
            &self.paneds,
            &self.layout_root,
            video,
            &mut self.fit_limits.borrow_mut(),
        );
    }

    fn refresh_fit_limits(&self) {
        match self.fit_mode.get() {
            FitMode::Off => {}
            FitMode::Landscape => {
                let Some(dar) = self.fit_dar.get() else {
                    return;
                };
                layout_build::apply_fit_limits(
                    &self.paneds,
                    &self.layout_root,
                    dar,
                    &mut self.fit_limits.borrow_mut(),
                );
            }
            FitMode::Portrait | FitMode::PortraitCapped => {
                layout_build::apply_portrait_limits(
                    &self.paneds,
                    &self.layout_root,
                    &mut self.fit_limits.borrow_mut(),
                );
            }
        }
    }

    /// Expansion shows the whole picture: fit's crop goes off and fit
    /// stops writing positions until exit, which restores the crop and
    /// realigns once against the restored layout.
    fn apply_expanded(self: &Rc<Self>, expanded: bool) {
        if self.torn_down.get() || self.is_expanded() == expanded {
            return;
        }
        if expanded {
            self.save_ratios();
        }
        self.expanded.set(expanded);
        self.sidebar_anchor.set(None);
        self.sidebar_transition_active.set(false);
        self.sidebar_settle_waiting.set(false);
        self.sidebar_settle_pending.set(false);
        self.sidebar_base_w.set(None);
        self.sidebar_stepped_h_max.set(None);
        self.restore_sidebar_resize_override();
        // Positions moved by hiding siblings are not user drags.
        self.follow_pending.replace(None);
        if expanded {
            self.fit_wait_layout.set(false);
            self.portrait_drag_skip_idle.set(false);
        }
        let callback = self.on_expanded.borrow().clone();
        if let Some(callback) = callback {
            callback(expanded);
        }
        // A deferred orientation change may have replaced this tree.
        if self.torn_down.get() {
            return;
        }
        if expanded {
            let hidden = layout_build::hide_non_video_siblings(&self.video_path);
            *self.hidden_siblings.borrow_mut() = hidden;
            self.set_crop(false);
            self.player_page.set_fit_visible(false);
        } else {
            let saved = self.hidden_siblings.borrow_mut().drain(..).collect();
            layout_build::restore_siblings(saved);
            self.player_page.set_fit_visible(true);
            // Defer restoring `panscan=1` until the restored cell allocates
            // (`run_fit_idle`): enabling fill crop while the video view still
            // holds its expanded allocation triggers a zoomed full-window
            // redraw (immediately visible on the desync own subsurface once
            // OSD auto-hides) before GTK shrinks the cell back.
            self.cell_resize_pending.set(true);
            // A HIGH_IDLE queued now runs before the restored layout and
            // would fit against the expanded allocation; wait for it.
            let weak = Rc::downgrade(self);
            let hooked = self.player_page.set_on_next_allocate(Rc::new(move || {
                if let Some(page) = weak.upgrade() {
                    page.fit_wait_layout.set(false);
                    page.queue_fit_idle();
                }
            }));
            if hooked {
                self.fit_wait_layout.set(true);
                let _ = self.player_page.queue_video_allocate();
            } else {
                self.queue_fit_idle();
            }
        }
    }

    /// Clears fit state, disconnects the fit / drag handlers
    /// and restores hidden siblings. Idempotent.
    pub fn teardown(&self) {
        self.save_ratios();
        if self.torn_down.replace(true) {
            return;
        }
        self.clear_fit();
        self.sidebar_transition_active.set(false);
        for (paned, id) in self.paned_position_ids.borrow_mut().drain(..) {
            paned.disconnect(id);
        }
        for (gesture, id) in self.drag_update_ids.borrow_mut().drain(..) {
            gesture.disconnect(id);
        }
        let callback = self.on_expanded.take();
        if self.expanded.replace(false)
            && let Some(callback) = callback
        {
            callback(false);
        }
        *self.on_picture_dar.borrow_mut() = None;
        *self.fit_listener.borrow_mut() = None;
        let saved = self.hidden_siblings.borrow_mut().drain(..).collect();
        layout_build::restore_siblings(saved);
    }
}

/// mpv `panscan=1` (crop to fill) for the video cell. A tree that does
/// not support fit (`fit_available` false) and expanded layouts never crop (the
/// whole picture, letterboxed). Locked fit crops the grid step
/// its cell may be off; capped portrait letterboxes on purpose. With fit
/// off the cell keeps whatever the user left: crop only while it is still
/// within the locked tolerance of the picture ([`layout_fit::holds_dar`],
/// e.g. right after turning fit off), so no 1px bar shows; a cell dragged
/// clearly off the DAR letterboxes.
fn wants_fill_crop(
    fit_available: bool,
    mode: FitMode,
    expanded: bool,
    cell: Option<(f64, f64)>,
    dar: Option<f64>,
    q: f64,
) -> bool {
    if !fit_available || expanded {
        return false;
    }
    match mode {
        FitMode::Off => match (cell, dar) {
            (Some((w, h)), Some(dar)) => crate::layout_fit::holds_dar(w, h, dar, q),
            _ => false,
        },
        other => other.crops(),
    }
}

#[cfg(test)]
mod tests {
    use super::{FitFamily, FitMode, fit_available, wants_fill_crop};
    use crate::layout_config::{
        Node, Orientation, PanelId, default_landscape, default_live, default_portrait,
        live_presets, presets,
    };

    #[test]
    fn fit_available_by_family_and_tree() {
        let preset = |name: &str| {
            presets()
                .into_iter()
                .chain(live_presets())
                .find(|(n, _)| *n == name)
                .map(|(_, tree)| tree.root)
                .unwrap()
        };
        // H[V[video, intro], comments].
        assert!(fit_available(
            FitFamily::Landscape,
            &default_landscape().root
        ));
        // The on-screen two-column tree: video spans the full height.
        let two_columns = Node::Split {
            orientation: Orientation::Horizontal,
            ratio: 0.76,
            start: Box::new(Node::Panel(PanelId::Video)),
            end: Box::new(Node::Tabs(vec![
                PanelId::Comments,
                PanelId::Related,
                PanelId::Parts,
            ])),
        };
        assert!(!fit_available(FitFamily::Landscape, &two_columns));
        // V[video, tabs]: video spans the full width.
        assert!(!fit_available(FitFamily::Landscape, &preset("上下")));
        // The detail editor 「默认」 (found before the live one) is
        // H[video, tabs], the two-column shape, unlike the product default.
        assert!(!fit_available(FitFamily::Landscape, &preset("默认")));
        // Portrait fit is width-only: horizontal handles are enough.
        assert!(fit_available(FitFamily::Portrait, &default_portrait().root));
        assert!(fit_available(FitFamily::Portrait, &two_columns));
        // Live: default tree yes, 「右侧一栏」 no.
        assert!(fit_available(FitFamily::Landscape, &default_live().root));
        assert!(!fit_available(FitFamily::Landscape, &preset("右侧一栏")));
    }

    #[test]
    fn fit_off_crops_only_within_grid_tolerance() {
        let dar = 16.0 / 9.0;
        // Locked 848x478 (exact 848x477) keeps cropping once fit is off.
        assert!(wants_fill_crop(
            true,
            FitMode::Off,
            false,
            Some((848.0, 478.0)),
            Some(dar),
            2.0
        ));
        assert!(wants_fill_crop(
            true,
            FitMode::Off,
            false,
            Some((848.0, 477.0)),
            Some(dar),
            2.0
        ));
        // Dragged clearly off the DAR: letterbox.
        assert!(!wants_fill_crop(
            true,
            FitMode::Off,
            false,
            Some((900.0, 478.0)),
            Some(dar),
            2.0
        ));
        assert!(!wants_fill_crop(
            true,
            FitMode::Off,
            false,
            Some((848.0, 490.0)),
            Some(dar),
            2.0
        ));
        // Unknown DAR or cell: no crop.
        assert!(!wants_fill_crop(
            true,
            FitMode::Off,
            false,
            Some((848.0, 478.0)),
            None,
            2.0
        ));
        assert!(!wants_fill_crop(
            true,
            FitMode::Off,
            false,
            None,
            Some(dar),
            2.0
        ));
    }

    #[test]
    fn fill_crop_by_mode_and_fullscreen() {
        let cell = Some((848.0, 478.0));
        let dar = Some(16.0 / 9.0);
        assert!(wants_fill_crop(
            true,
            FitMode::Landscape,
            false,
            cell,
            dar,
            2.0
        ));
        // Locked portrait crops regardless of the momentary cell.
        assert!(wants_fill_crop(
            true,
            FitMode::Portrait,
            false,
            Some((300.0, 900.0)),
            dar,
            2.0
        ));
        assert!(!wants_fill_crop(
            true,
            FitMode::PortraitCapped,
            false,
            cell,
            dar,
            2.0
        ));
        for mode in [
            FitMode::Off,
            FitMode::Landscape,
            FitMode::Portrait,
            FitMode::PortraitCapped,
        ] {
            assert!(!wants_fill_crop(true, mode, true, cell, dar, 2.0));
        }
    }

    /// A tree without a handle on both axes (live 「右侧一栏」) letterboxes
    /// in every state, also when the cell happens to hold the DAR.
    #[test]
    fn no_fill_crop_when_fit_is_unavailable() {
        let dar = Some(16.0 / 9.0);
        for mode in [
            FitMode::Off,
            FitMode::Landscape,
            FitMode::Portrait,
            FitMode::PortraitCapped,
        ] {
            for cell in [Some((848.0, 477.0)), Some((944.0, 710.0)), None] {
                for fullscreen in [false, true] {
                    assert!(
                        !wants_fill_crop(false, mode, fullscreen, cell, dar, 2.0),
                        "{mode:?} {cell:?} fullscreen={fullscreen}"
                    );
                }
            }
        }
        // The same cells with fit available: the rules above.
        assert!(wants_fill_crop(
            true,
            FitMode::Off,
            false,
            Some((848.0, 477.0)),
            dar,
            2.0
        ));
        assert!(!wants_fill_crop(
            true,
            FitMode::Off,
            false,
            Some((944.0, 710.0)),
            dar,
            2.0
        ));
    }

    #[test]
    fn crop_only_for_uncapped_locks() {
        assert!(FitMode::Landscape.crops());
        assert!(FitMode::Portrait.crops());
        assert!(!FitMode::PortraitCapped.crops());
        assert!(!FitMode::Off.crops());
    }

    #[test]
    fn initial_fit_user_off_respects_persist_and_cli_isolation() {
        // In-app open reads saved detail_default_fit.
        assert!(!super::initial_fit_user_off_for(true, true, None));
        assert!(super::initial_fit_user_off_for(true, false, None));
        // CLI open ignores saved detail_default_fit and stays default-on.
        assert!(!super::initial_fit_user_off_for(false, false, None));
        assert!(!super::initial_fit_user_off_for(false, true, None));
        // Explicit override (e.g. CLI orientation rebuild) wins.
        assert!(super::initial_fit_user_off_for(false, true, Some(true)));
        assert!(!super::initial_fit_user_off_for(true, false, Some(false)));
    }

    #[test]
    fn persist_fit_only_writes_when_enabled_and_succeeded() {
        assert!(super::should_persist_fit(true, true));
        assert!(!super::should_persist_fit(true, false));
        assert!(!super::should_persist_fit(false, true));
        assert!(!super::should_persist_fit(false, false));
    }

    #[test]
    fn sidebar_anchor_zero_drift_over_20_landscape_cycles_at_q2() {
        use crate::layout_fit::{
            Handle, SIBLING_MIN, VIDEO_MIN_EDGE, anchored_landscape_positions_for_sibling, off_grid,
        };

        let dar = 16.0 / 9.0;
        let q = 2.0;
        let v_max = 900.0;
        let frames = 48usize;

        // Test both even and odd base surface origins and both DAR-cap (339 px)
        // and natural-min (189 px) narrowest right-panel widths.
        for base_origin_x in [0.0_f64, 1.0_f64] {
            for target_sibling in [339.0_f64, 189.0_f64] {
                let win_w = 1280.0;
                let h_max_for = |sidebar_w: f64| win_w - sidebar_w - 2.0;
                let root_x_for = |sidebar_w: f64| base_origin_x + sidebar_w + 1.0;

                let limit = |handle: &Handle| {
                    if handle.orientation == Orientation::Horizontal {
                        Some((VIDEO_MIN_EDGE, handle.max - SIBLING_MIN))
                    } else {
                        Some((200.0, handle.max - SIBLING_MIN))
                    }
                };

                let mut cur_h_pos = h_max_for(240.0) - target_sibling;
                let mut cur_v_pos = (cur_h_pos / dar).round();
                let mut anchor = None;
                let mut first_collapsed_sib = None;
                let mut first_expanded_sib = None;

                for cycle in 0..20 {
                    // Direction 1: Expanded (240) -> Collapsed (64)
                    let start_max = h_max_for(240.0);
                    anchor = super::capture_or_reuse_anchor(anchor, cur_h_pos, start_max);
                    let sibling_w = anchor.expect("anchor").sibling_width;

                    for step in 1..=frames {
                        let frac = step as f64 / frames as f64;
                        let sidebar_w = (240.0 + (64.0 - 240.0) * frac).round();
                        let h_max = h_max_for(sidebar_w);
                        let root = (root_x_for(sidebar_w), 47.0);
                        let handles = vec![
                            Handle {
                                path: vec![],
                                orientation: Orientation::Horizontal,
                                video_in_start: true,
                                position: cur_h_pos,
                                max: h_max,
                                origin: 0.0,
                                handle: 1.0,
                            },
                            Handle {
                                path: vec![0],
                                orientation: Orientation::Vertical,
                                video_in_start: true,
                                position: cur_v_pos,
                                max: v_max,
                                origin: 0.0,
                                handle: 1.0,
                            },
                        ];
                        let snap = step == frames;
                        let crate::layout_fit::AnchoredLandscape {
                            size: (tw, th),
                            positions,
                        } = anchored_landscape_positions_for_sibling(
                            &handles,
                            sibling_w,
                            Some(h_max),
                            dar,
                            root,
                            q,
                            snap,
                            limit,
                        )
                        .expect("anchored positions");
                        assert!(
                            (th - tw / dar).abs() <= 1.5,
                            "cycle {cycle} collapse step {step}: DAR drift tw={tw} th={th}"
                        );
                        cur_h_pos =
                            f64::from(positions.iter().find(|(p, _)| p.is_empty()).unwrap().1);
                        cur_v_pos = f64::from(positions.iter().find(|(p, _)| p == &[0]).unwrap().1);
                        let sib = h_max - cur_h_pos;
                        assert!(
                            (sib - target_sibling).abs() <= 1.0,
                            "cycle {cycle} collapse step {step}: sibling {sib} != {target_sibling}"
                        );
                        if snap {
                            assert_eq!(off_grid(root.0 + cur_h_pos, q), 0.0);
                            assert_eq!(off_grid(root.1 + cur_v_pos, q), 0.0);
                            let a = anchor.as_mut().unwrap();
                            a.last_max = h_max;
                            a.last_extent = cur_h_pos;
                        }
                    }
                    let expected_collapsed =
                        *first_collapsed_sib.get_or_insert(h_max_for(64.0) - cur_h_pos);
                    assert_eq!(
                        h_max_for(64.0) - cur_h_pos,
                        expected_collapsed,
                        "collapsed sibling drifted on cycle {cycle}"
                    );

                    // Direction 2: Collapsed (64) -> Expanded (240)
                    let start_max = h_max_for(64.0);
                    anchor = super::capture_or_reuse_anchor(anchor, cur_h_pos, start_max);
                    let sibling_w = anchor.expect("anchor").sibling_width;

                    for step in 1..=frames {
                        let frac = step as f64 / frames as f64;
                        let sidebar_w = (64.0 + (240.0 - 64.0) * frac).round();
                        let h_max = h_max_for(sidebar_w);
                        let root = (root_x_for(sidebar_w), 47.0);
                        let handles = vec![
                            Handle {
                                path: vec![],
                                orientation: Orientation::Horizontal,
                                video_in_start: true,
                                position: cur_h_pos,
                                max: h_max,
                                origin: 0.0,
                                handle: 1.0,
                            },
                            Handle {
                                path: vec![0],
                                orientation: Orientation::Vertical,
                                video_in_start: true,
                                position: cur_v_pos,
                                max: v_max,
                                origin: 0.0,
                                handle: 1.0,
                            },
                        ];
                        let snap = step == frames;
                        let crate::layout_fit::AnchoredLandscape {
                            size: (tw, th),
                            positions,
                        } = anchored_landscape_positions_for_sibling(
                            &handles,
                            sibling_w,
                            Some(h_max),
                            dar,
                            root,
                            q,
                            snap,
                            limit,
                        )
                        .expect("anchored positions");
                        assert!(
                            (th - tw / dar).abs() <= 1.5,
                            "cycle {cycle} expand step {step}: DAR drift tw={tw} th={th}"
                        );
                        cur_h_pos =
                            f64::from(positions.iter().find(|(p, _)| p.is_empty()).unwrap().1);
                        cur_v_pos = f64::from(positions.iter().find(|(p, _)| p == &[0]).unwrap().1);
                        let sib = h_max - cur_h_pos;
                        assert!(
                            (sib - target_sibling).abs() <= 1.0,
                            "cycle {cycle} expand step {step}: sibling {sib} != {target_sibling}"
                        );
                        if snap {
                            assert_eq!(off_grid(root.0 + cur_h_pos, q), 0.0);
                            assert_eq!(off_grid(root.1 + cur_v_pos, q), 0.0);
                            let a = anchor.as_mut().unwrap();
                            a.last_max = h_max;
                            a.last_extent = cur_h_pos;
                        }
                    }
                    let expected_expanded =
                        *first_expanded_sib.get_or_insert(h_max_for(240.0) - cur_h_pos);
                    assert_eq!(
                        h_max_for(240.0) - cur_h_pos,
                        expected_expanded,
                        "expanded sibling drifted on cycle {cycle}"
                    );
                }
            }
        }
    }

    #[test]
    fn sidebar_anchor_zero_drift_in_off_mode_and_refreshes_on_external_change() {
        use crate::layout_fit::{
            Handle, SIBLING_MIN, VIDEO_UNLOCKED_MIN, anchored_horizontal_position_for_sibling,
        };

        let limit = |handle: &Handle| Some((VIDEO_UNLOCKED_MIN, handle.max - SIBLING_MIN));
        let mut cur_h_pos = 731.0;
        let target_sib = 1038.0 - 731.0;
        let mut anchor = None;

        for cycle in 0..20 {
            anchor = super::capture_or_reuse_anchor(anchor, cur_h_pos, 1038.0);
            let sibling_w = anchor.unwrap().sibling_width;
            for step in 1..=48 {
                let h_max = (1038.0 + (1214.0 - 1038.0) * (step as f64 / 48.0)).round();
                let handles = vec![Handle {
                    path: vec![],
                    orientation: Orientation::Horizontal,
                    video_in_start: true,
                    position: cur_h_pos,
                    max: h_max,
                    origin: 0.0,
                    handle: 1.0,
                }];
                let (_, pos, ext, max) = anchored_horizontal_position_for_sibling(
                    &handles,
                    sibling_w,
                    Some(h_max),
                    limit,
                )
                .unwrap();
                cur_h_pos = f64::from(pos);
                assert_eq!(
                    h_max - cur_h_pos,
                    target_sib,
                    "FitMode::Off expand cycle {cycle} step {step} moved sibling"
                );
                if step == 48 {
                    let a = anchor.as_mut().unwrap();
                    a.last_max = max;
                    a.last_extent = ext;
                }
            }

            anchor = super::capture_or_reuse_anchor(anchor, cur_h_pos, 1214.0);
            let sibling_w = anchor.unwrap().sibling_width;
            for step in 1..=48 {
                let h_max = (1214.0 + (1038.0 - 1214.0) * (step as f64 / 48.0)).round();
                let handles = vec![Handle {
                    path: vec![],
                    orientation: Orientation::Horizontal,
                    video_in_start: true,
                    position: cur_h_pos,
                    max: h_max,
                    origin: 0.0,
                    handle: 1.0,
                }];
                let (_, pos, ext, max) = anchored_horizontal_position_for_sibling(
                    &handles,
                    sibling_w,
                    Some(h_max),
                    limit,
                )
                .unwrap();
                cur_h_pos = f64::from(pos);
                assert_eq!(
                    h_max - cur_h_pos,
                    target_sib,
                    "FitMode::Off collapse cycle {cycle} step {step} moved sibling"
                );
                if step == 48 {
                    let a = anchor.as_mut().unwrap();
                    a.last_max = max;
                    a.last_extent = ext;
                }
            }
        }
        assert_eq!(cur_h_pos, 731.0);

        // External window resize (max delta > 2 px) or vertical resize changing extent
        // must refresh the anchor instead of reusing the stale sibling width.
        let refreshed = super::capture_or_reuse_anchor(anchor, 900.0, 1400.0).unwrap();
        assert!((refreshed.sibling_width - 500.0).abs() < 1e-12);
        let refreshed_ext = super::capture_or_reuse_anchor(Some(refreshed), 600.0, 1400.0).unwrap();
        assert!((refreshed_ext.sibling_width - 800.0).abs() < 1e-12);
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 1920x1200x24' cargo test -p bilinux sidebar_transition_right_panel_zero_jitter_widget_checks -- --ignored --exact --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn sidebar_transition_right_panel_zero_jitter_widget_checks() {
        use std::cell::RefCell;
        use std::rc::Rc;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        use gtk4::{glib, prelude::*};
        use libadwaita as adw;

        use crate::cover_cache::CoverCache;
        use crate::layout_build::{self, Built, PanelFactory};
        use crate::layout_config::{Node, PanelId, default_landscape};
        use crate::pages::player::{PageOptions, PageSource, PlayerPage};
        use crate::stats::Stats;
        use crate::widgets::vertical_tab_bar::{TabBarCallbacks, VerticalTabBar};

        adw::init().expect("display");
        crate::icons::install();
        crate::theme::install();
        if let Some(settings) = gtk4::Settings::default() {
            settings.set_gtk_enable_animations(true);
        }

        struct TestFactory {
            video: gtk4::Widget,
        }
        impl PanelFactory for TestFactory {
            fn create(&self, id: PanelId) -> gtk4::Widget {
                match id {
                    PanelId::Video => self.video.clone(),
                    _ => gtk4::Box::new(gtk4::Orientation::Vertical, 0).upcast(),
                }
            }
        }

        let pump = |ms: u64| {
            let ctx = glib::MainContext::default();
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(4));
            }
        };

        let count_reversals = |vals: &[i32]| -> usize {
            let mut revs = 0;
            let mut last = 0i8;
            for pair in vals.windows(2) {
                let d = (pair[1] > pair[0]) as i8 - (pair[1] < pair[0]) as i8;
                if d != 0 {
                    if last != 0 && d != last {
                        revs += 1;
                    }
                    last = d;
                }
            }
            revs
        };

        crate::pin_c_numeric_locale();
        let player = player::Player::new(&player::PlayerOptions {
            hwdec: "no".into(),
            extra: vec![("ao".into(), "null".into())],
            ..Default::default()
        })
        .expect("local player");
        let args = crate::Args {
            hwdec: "no".into(),
            video_path: crate::VideoPath::GlArea,
            looping: false,
            uri: None,
            dm_file: None,
        };
        let page = PlayerPage::new(
            Arc::clone(&player),
            &args,
            &Arc::new(Stats::default()),
            PageSource::File,
            PageOptions {
                show_back: false,
                has_external_header: true,
                title: "test".into(),
                on_back: None,
                owner_row: None,
                toasts: None,
            },
        );

        let mut tree = default_landscape().root;
        if let Node::Split { end, .. } = &mut tree {
            **end = Node::Tabs(vec![PanelId::Comments, PanelId::Related, PanelId::Parts]);
        }
        let Built {
            root: content_root,
            video_path,
            paneds,
            ..
        } = layout_build::build(
            &tree,
            &TestFactory {
                video: page.widget().clone(),
            },
            None,
        );
        let h_paned = layout_build::innermost_horizontal_paned(&paneds, &tree).expect("h paned");
        let right_panel = h_paned.end_child().expect("right panel");
        assert!(h_paned.resizes_start_child() && h_paned.resizes_end_child());

        let host = super::VideoLayoutHost::new(super::VideoLayoutOpen {
            player_page: Rc::clone(&page),
            layout_root: tree,
            paneds,
            video_path,
            family: super::FitFamily::Landscape,
            fit_available: true,
            autosave: false,
            persist_fit: false,
            initial_fit_user_off: Some(false),
            save_ratios: Box::new(|_| {}),
            fallback_dar: Box::new(|| Some(16.0 / 9.0)),
            toast: Box::new(|_| {}),
            on_expanded: None,
            on_picture_dar: None,
        });
        let weak_host = Rc::downgrade(&host);

        let client = bili_api::Client::new(bili_api::ClientConfig {
            persist_session: false,
            ..bili_api::ClientConfig::default()
        })
        .expect("client");
        let bar = VerticalTabBar::new(
            CoverCache::new(client),
            true,
            crate::appearance::DEFAULT_EXPANDED_WIDTH,
            TabBarCallbacks {
                on_width_saved: Rc::new(|_| {}),
                on_activate: Rc::new(|_| {}),
                on_close: Rc::new(|_| {}),
                on_close_others: Rc::new(|_| {}),
                on_close_below: Rc::new(|_| {}),
                on_toggle_collapsed: Rc::new(|_| {}),
                on_transition_changed: {
                    let host = Rc::downgrade(&host);
                    Rc::new(move |active, w| {
                        if let Some(host) = host.upgrade() {
                            host.set_sidebar_transition(active, w);
                        }
                    })
                },
                on_width_step: {
                    let host = Rc::downgrade(&host);
                    Rc::new(move |w| {
                        if let Some(host) = host.upgrade() {
                            host.on_sidebar_width_step(w);
                        }
                    })
                },
                on_focus_main: Rc::new(|| {}),
            },
        );
        let weak_bar = Rc::downgrade(&bar);

        let body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(0)
            .hexpand(true)
            .vexpand(true)
            .build();
        body.append(bar.widget());
        body.append(&content_root);
        let win = adw::ApplicationWindow::builder()
            .decorated(false)
            .default_width(1280)
            .default_height(1000)
            .content(&body)
            .build();
        host.connect_expansion(win.clone());
        win.present();
        pump(120);

        host.arm(Some(16.0 / 9.0));
        pump(120);

        // Push right panel to its narrowest allowed width and verify both
        // natural-min (1280x1000) and DAR-tight (1280x720) transitions have
        // zero direction reversals and keep right_panel.width() invariant.
        for (label, win_h) in [("tall-natural-min", 1000), ("tight-16x9", 720)] {
            win.set_default_size(1280, win_h);
            win.set_size_request(1280, win_h);
            pump(120);
            let max_pos = h_paned.max_position();
            h_paned.set_position(max_pos);
            pump(120);
            host.sidebar_anchor.set(None);
            let start_right = right_panel.width();
            assert!(start_right > 0, "{label}: right panel width must be > 0");

            for expand in [false, true] {
                let samples = Rc::new(RefCell::new(Vec::<i32>::new()));
                let clock = win.frame_clock().expect("frame clock");
                let samples_cb = Rc::clone(&samples);
                let rp_cb = right_panel.clone();
                let id = clock.connect_after_paint(move |_| {
                    samples_cb.borrow_mut().push(rp_cb.width());
                });
                bar.set_collapsed(expand);
                let deadline = Instant::now() + Duration::from_millis(800);
                while Instant::now() < deadline {
                    pump(10);
                    if !bar.is_transitioning() && !bar.test_has_active_anim() {
                        break;
                    }
                }
                pump(100);
                clock.disconnect(id);
                let seq = samples.borrow();
                let revs = count_reversals(&seq);
                eprintln!(
                    "sidebar probe {label} collapsed={expand}: start={start_right} end={} revs={revs} samples={:?}",
                    right_panel.width(),
                    *seq
                );
                assert_eq!(
                    revs, 0,
                    "{label} collapsed={expand}: right panel jittered: {:?}",
                    *seq
                );
                assert!(
                    (right_panel.width() - start_right).abs() <= 1,
                    "{label} collapsed={expand}: right panel drifted from {start_right} to {}",
                    right_panel.width()
                );
                assert!(
                    h_paned.resizes_start_child() && h_paned.resizes_end_child(),
                    "{label} collapsed={expand}: horizontal paned resize flags not restored"
                );
                if !expand {
                    for dx in [56.0, -56.0] {
                        bar.test_drag(dx);
                        pump(120);
                        assert!((right_panel.width() - start_right).abs() <= 1, "drag drift");
                        assert!(h_paned.resizes_start_child() && h_paned.resizes_end_child());
                    }
                }
            }
        }

        // Fullscreen entered mid-transition restores resize flags immediately.
        bar.set_collapsed(false);
        pump(20);
        host.test_apply_expanded(true);
        assert!(h_paned.resizes_start_child() && h_paned.resizes_end_child());
        host.test_apply_expanded(false);
        bar.set_fullscreen_hidden(true);
        bar.set_fullscreen_hidden(false);
        pump(60);

        // Teardown mid-transition restores resize flags and drops with zero cycles.
        bar.set_collapsed(true);
        pump(20);
        host.teardown();
        bar.teardown();
        page.teardown();
        assert!(h_paned.resizes_start_child() && h_paned.resizes_end_child());

        win.close();
        drop(host);
        drop(bar);
        drop(page);
        drop(player);
        pump(60);
        assert!(weak_host.upgrade().is_none(), "VideoLayoutHost leaked");
        assert!(weak_bar.upgrade().is_none(), "VerticalTabBar leaked");
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;
    use crate::app_coordinator::AppCoordinator;
    use crate::layout_config::{self, LayoutStore, TreeSlot};
    use crate::live::LiveSession;
    use crate::pages::settings::tests::{isolate_widget_test, settle};
    use crate::player_window::PlayerWindow;
    use crate::vod::playback::tests::LocalMock;
    use std::time::Duration;

    thread_local! {
        pub(super) static LAST_HOST: RefCell<std::rc::Weak<VideoLayoutHost>> = const { RefCell::new(std::rc::Weak::new()) };
    }
    const DAR: f64 = 16.0 / 9.0;
    struct Room {
        _sentinel: gtk4::Window,
        server: LocalMock,
        vod: RefCell<Vec<LocalMock>>,
        player: Rc<PlayerWindow>,
        store: Rc<LayoutStore>,
    }
    impl Room {
        fn new() -> Self {
            adw::init().unwrap();
            crate::pin_c_numeric_locale();
            layout_build::TEST_QUANTUM.set(Some(2.0));
            let app = adw::Application::builder()
                .application_id("io.github._12331ms.Bilinux.LiveLayoutTest")
                .flags(gtk4::gio::ApplicationFlags::NON_UNIQUE)
                .build();
            app.register(gtk4::gio::Cancellable::NONE).unwrap();
            let sentinel = gtk4::Window::builder().application(&app).build();
            let coord = AppCoordinator::new(
                &app,
                Duration::from_secs(60),
                "no".into(),
                crate::VideoPath::GlArea,
            )
            .unwrap();
            Self {
                _sentinel: sentinel,
                server: LocalMock::new(vec![]),
                vod: RefCell::default(),
                store: coord.layout().clone(),
                player: PlayerWindow::new(coord),
            }
        }
        fn open(&self, fit: bool, size: (i32, i32)) -> Rc<VideoLayoutHost> {
            playback_mode::update(|s| s.detail_default_fit = fit).unwrap();
            self.player
                .replace_active_live(LiveSession::test_offline(self.server.client()))
                .unwrap();
            let host = LAST_HOST.with(|s| s.borrow().upgrade().unwrap());
            resize(&host, size);
            assert_eq!(host.fit_user_off.get(), !fit);
            host
        }
    }
    impl Drop for Room {
        fn drop(&mut self) {
            self.player.close();
            settle(50);
        }
    }
    fn resize(host: &VideoLayoutHost, size: (i32, i32)) {
        let window = host
            .player_page
            .widget()
            .root()
            .unwrap()
            .downcast::<gtk4::Window>()
            .unwrap();
        settle(80);
        window.set_title(Some("layout fixture"));
        window.set_default_size(size.0, size.1);
        settle(60);
        assert!(
            std::process::Command::new("xdotool")
                .args([
                    "search",
                    "--onlyvisible",
                    "--name",
                    "layout fixture",
                    "windowmove",
                    "0",
                    "0",
                    "windowsize",
                    &size.0.to_string(),
                    &size.1.to_string()
                ])
                .status()
                .unwrap()
                .success()
        );
        settle(140);
        let surface = window.surface().unwrap();
        assert_eq!((surface.width(), surface.height()), size);
        eprintln!(
            "window {}x{} split {}x{}",
            window.width(),
            window.height(),
            split(host, &[]).width(),
            split(host, &[]).height()
        );
    }
    fn split(host: &VideoLayoutHost, path: &[u8]) -> gtk4::Paned {
        host.paneds
            .iter()
            .find(|(_, p)| p == path)
            .unwrap()
            .0
            .clone()
    }
    fn cell(host: &VideoLayoutHost) -> (i32, i32) {
        let video = host.player_page.widget();
        (video.width(), video.height())
    }
    fn dar(host: &VideoLayoutHost) {
        let before = cell(host);
        host.player_page.test_emit_display_aspect(DAR);
        settle(100);
        let (x, y) = layout_build::widget_surface_origin(host.player_page.widget());
        let (w, h) = cell(host);
        eprintln!(
            "DAR {before:?} -> {w}x{h} at {x},{y} mode={:?}",
            host.fit_mode.get()
        );
        if host.fit_user_off.get() {
            assert_eq!(before, (w, h));
        } else {
            assert_eq!(host.fit_mode.get(), FitMode::Landscape);
            assert_eq!(((x as i32 + w) % 2, (y as i32 + h) % 2), (0, 0));
            assert!(crate::layout_fit::holds_dar(w.into(), h.into(), DAR, 2.0));
        }
    }
    const DETAIL: TreeSlot = TreeSlot::Detail(layout_config::DetailKind::Landscape);

    fn narrow_page(
        room: &Room,
        slot: TreeSlot,
        ratios: (f64, f64),
        fit: bool,
    ) -> Rc<VideoLayoutHost> {
        room.store
            .save_ratios(slot, &[(vec![], ratios.0), (vec![0], ratios.1)])
            .unwrap();
        playback_mode::update(|s| s.detail_default_fit = fit).unwrap();
        // Always mount a fresh page, including consecutive detail cases.
        room.player
            .replace_active_live(LiveSession::test_offline(room.server.client()))
            .unwrap();
        if slot == DETAIL {
            use crate::vod::{
                page_tests,
                playback::tests::{full_body, season_body},
            };
            let path = crate::config::config_dir().join("silent.wav");
            page_tests::silent_wav(&path);
            let media = LocalMock::media(std::fs::read(&path).unwrap());
            let mut body = full_body();
            let dash = &mut body["result"]["video_info"]["dash"];
            for kind in ["video", "audio"] {
                for item in dash[kind].as_array_mut().unwrap() {
                    for key in ["baseUrl", "base_url"] {
                        item[key] = serde_json::json!(media.media_url());
                    }
                    for key in ["backupUrl", "backup_url"] {
                        item[key] = serde_json::json!([]);
                    }
                    item["width"] = 0.into();
                    item["height"] = 0.into();
                }
            }
            let server = LocalMock::new(vec![
                ("/pgc/view/web/season", vec![season_body()]),
                ("/pgc/player/web/v2/playurl", vec![body]),
            ]);
            room.player
                .replace_active_vod(page_tests::pgc(&server, None), None)
                .unwrap();
            *room.vod.borrow_mut() = vec![media, server];
        }
        let host = LAST_HOST.with(|s| s.borrow().upgrade().unwrap());
        assert_eq!(host.family, FitFamily::Landscape);
        let root = split(&host, &[]);
        // Match the odd X and even Y surface origin of the niri recording.
        root.set_margin_start(1);
        root.set_margin_top(1);
        at_base(&host, 769);
        assert_eq!(host.fit_mode.get(), FitMode::Off);
        dar(&host);
        host
    }

    fn at_base(host: &VideoLayoutHost, width: i32) {
        // Avoid an intermediate 1280px monitor-capped GTK allocation
        // when simulating a single niri maximize configure.
        split(host, &[]).set_size_request(width + 1, -1);
        resize(host, (width + 253, 1008));
        assert_eq!(layout_build::ratio_base(&split(host, &[])), Some(width));
        assert_eq!(layout_build::ratio_base(&split(host, &[0])), Some(948));
    }

    const HIGH: (f64, f64) = (0.8442, 0.8101);
    const LOW: (f64, f64) = (0.4459, 0.4283);

    fn check_narrow_start(slot: TreeSlot) {
        let room = Room::new();
        for (ratios, small, large) in [
            (HIGH, (589, 330), (1365, 768)),
            (LOW, (361, 204), (721, 406)),
        ] {
            let host = narrow_page(&room, slot, ratios, true);
            let bytes = std::fs::read(layout_config::layout_path()).unwrap();
            for (base, target) in [(769, small), (1617, large), (769, small), (1617, large)] {
                if layout_build::ratio_base(&split(&host, &[])) != Some(base) {
                    at_base(&host, base);
                }
                let (w, h) = cell(&host);
                let (x, y) = layout_build::widget_surface_origin(host.player_page.widget());
                let max = split(&host, &[]).max_position();
                eprintln!("{slot:?} {ratios:?} base={base} max={max} cell={w}x{h} origin={x},{y}");
                assert_eq!(std::fs::read(layout_config::layout_path()).unwrap(), bytes);
                assert!(w.abs_diff(target.0) <= 2 && h.abs_diff(target.1) <= 2);
                assert_eq!(((x as i32 + w) % 2, (y as i32 + h) % 2), (0, 0));
                assert!(crate::layout_fit::holds_dar(w.into(), h.into(), DAR, 2.));
                if ratios == HIGH {
                    assert_eq!(w, max);
                }
            }
        }
    }

    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn window_fill_live_layout_and_release() {
        if isolate_widget_test("video_layout::live_tests::window_fill_live_layout_and_release") {
            return;
        }
        use gtk4::gdk::{Key, ModifierType};
        let room = Room::new();
        let host = room.open(true, (1200, 680));
        dar(&host);
        let video = host.player_page.widget();
        let window = video.root().and_downcast::<gtk4::Window>().unwrap();
        let normal = cell(&host);
        let key = |k| {
            assert_eq!(
                host.player_page.on_key(k, ModifierType::empty()),
                glib::Propagation::Stop
            )
        };
        key(Key::t);
        settle(120);
        assert!(!window.is_fullscreen());
        assert_eq!(cell(&host), (window.width(), window.height()));
        assert!(host.is_expanded() && !host.fill_crop.get());
        let siblings = host.hidden_siblings.borrow().clone();
        assert!(!siblings.is_empty());
        assert!(siblings.iter().all(|(w, _)| !w.is_visible()));
        key(Key::Escape);
        assert!(
            !host.fill_crop.get(),
            "exit must not re-enable panscan before the restored cell allocates"
        );
        settle(160);
        assert_eq!(cell(&host), normal);
        assert!(host.fill_crop.get());
        assert!(
            siblings
                .iter()
                .all(|(w, visible)| w.is_visible() == *visible)
        );

        key(Key::t);
        let next = room.open(true, (1200, 680));
        assert!(host.torn_down.get() && !next.is_expanded());
        assert!(
            siblings
                .iter()
                .all(|(w, visible)| w.is_visible() == *visible)
        );
        dar(&next);
        assert_eq!(cell(&next), normal);
    }

    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn live_narrow_start_maximize() {
        if !isolate_widget_test("video_layout::live_tests::live_narrow_start_maximize") {
            check_narrow_start(TreeSlot::Live);
        }
    }
    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn detail_narrow_start_maximize() {
        if !isolate_widget_test("video_layout::live_tests::detail_narrow_start_maximize") {
            check_narrow_start(DETAIL);
        }
    }

    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn landscape_ratio_anchor_lifecycle() {
        if isolate_widget_test("video_layout::live_tests::landscape_ratio_anchor_lifecycle") {
            return;
        }
        let room = Room::new();
        let disk = || std::fs::read(layout_config::layout_path()).unwrap();
        for slot in [TreeSlot::Live, DETAIL] {
            let host = narrow_page(&room, slot, HIGH, true);
            let before = disk();
            host.test_apply_expanded(true);
            settle(80);
            host.test_apply_expanded(false);
            settle(120);
            at_base(&host, 1617);
            assert_eq!(cell(&host), (1365, 768));
            // Short window: the vertical cap also limits horizontal travel.
            split(&host, &[]).set_size_request(-1, -1);
            resize(&host, (1280, 720));
            assert!(cell(&host).0 < 900);
            at_base(&host, 1617);
            assert_eq!(cell(&host), (1365, 768));
            assert_eq!(before, disk());

            let host = narrow_page(&room, slot, HIGH, false);
            assert_eq!(cell(&host), (589, 768));
            at_base(&host, 1617);
            assert_eq!(cell(&host), (1365, 768));
            assert_eq!(before, disk());

            let host = narrow_page(&room, slot, HIGH, true);
            let locked = cell(&host);
            assert!(host.set_fit_locked_inner(false, false));
            settle(100);
            assert_eq!(cell(&host), locked);
            assert!(host.fill_crop.get());
            assert!(!host.use_saved_ratios.get());
            at_base(&host, 1617);
            assert!(cell(&host).0 < 1300);
            assert_eq!(cell(&host).1, locked.1);
            assert_eq!(before, disk());

            let host = narrow_page(&room, slot, LOW, true);
            let before = disk();
            room.player.toggle_sidebar_collapsed();
            settle(450);
            assert!(!host.use_saved_ratios.get());
            room.player.toggle_sidebar_collapsed();
            settle(450);
            at_base(&host, 1617);
            eprintln!("{slot:?} sidebar -> {:?}", cell(&host));
            assert!(cell(&host).0.abs_diff(721) > 10);
            assert_eq!(before, disk());

            let host = narrow_page(&room, slot, HIGH, true);
            let before = disk();
            drag(&host, &[], -80, false);
            assert!(!host.use_saved_ratios.get());
            let bytes = disk();
            assert_ne!(bytes, before);
            let saved = LayoutStore::load().0.current();
            let tree = match slot {
                TreeSlot::Live => &saved.live,
                TreeSlot::Detail(kind) => saved.detail.tree(kind),
            };
            let ratio = tree.split_at(&[]).unwrap().1;
            let target = crate::layout_fit::position_for_ratio(ratio, 1617);
            at_base(&host, 1617);
            eprintln!(
                "{slot:?} manual ratio={ratio} target={target} -> {:?}",
                cell(&host)
            );
            assert!(cell(&host).0.abs_diff(target) <= 2);
            assert_eq!(bytes, disk());
        }
    }

    fn mouse(x: i32, y: i32, action: &str) {
        let mut command = std::process::Command::new("xdotool");
        command.args(["mousemove", &x.to_string(), &y.to_string()]);
        command.args(action.split_whitespace());
        assert!(command.status().unwrap().success());
        settle(65);
    }
    fn drag(host: &VideoLayoutHost, path: &[u8], delta: i32, pan: bool) {
        let p = split(host, path);
        let (x, y) = layout_build::widget_surface_origin(p.upcast_ref());
        let old = p.position();
        let (x, y, dx, dy) = if p.orientation() == gtk4::Orientation::Horizontal {
            (x as i32 + old, y as i32 + 120, delta, 0)
        } else {
            (x as i32 + 120, y as i32 + old, 0, delta)
        };
        mouse(x, y, "mousedown 1");
        assert_eq!(host.user_drag.get(), !pan);
        mouse(x + dx / 2, y + dy / 2, "");
        mouse(x + dx, y + dy, "");
        assert!(host.user_drag.get());
        mouse(x + dx, y + dy, "mouseup 1");
        eprintln!(
            "drag {path:?} pan={pan} {old} -> {} at {x},{y} cell={:?} ratios={:?}",
            p.position(),
            cell(host),
            layout_build::current_ratios(&host.paneds)
        );
        assert_ne!(old, p.position());
        assert!(!host.user_drag.get());
    }
    fn check_saved(host: &VideoLayoutHost) {
        let disk = LayoutStore::load().0.current();
        for (path, r) in layout_build::current_ratios(&host.paneds) {
            assert_eq!(disk.live.split_at(&path).unwrap().1, r);
        }
    }
    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn live_drag_reopen() {
        if isolate_widget_test("video_layout::live_tests::live_drag_reopen") {
            return;
        }
        let room = Room::new();
        room.store
            .save_ratios(TreeSlot::Live, &[(vec![], 0.66)])
            .unwrap();
        for fit in [false, true] {
            let size = (1706, 1030);
            let mut host = room.open(fit, size);
            dar(&host);
            for path in [&[][..], &[0][..]] {
                drag(&host, path, -47, false);
                check_saved(&host);
                let before = cell(&host);
                host = room.open(fit, size);
                dar(&host);
                let after = cell(&host);
                assert!(
                    before.0.abs_diff(after.0) <= 2 && before.1.abs_diff(after.1) <= 2,
                    "{before:?} vs {after:?}"
                );
            }
        }
    }
    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn live_pan() {
        if isolate_widget_test("video_layout::live_tests::live_pan") {
            return;
        }
        let room = Room::new();
        room.store
            .save_ratios(TreeSlot::Live, &[(vec![], 0.66)])
            .unwrap();
        let host = room.open(true, (1706, 1030));
        dar(&host);
        let p = split(&host, &[]);
        // GtkPaned denies mouse events on its built-in touch controller.
        // Drive a GesturePan with the same split and update order via XTest.
        for (g, id) in host.drag_update_ids.take() {
            g.disconnect(id);
        }
        for (p, id) in host.paned_position_ids.take() {
            p.disconnect(id);
        }
        for g in layout_build::paned_drag_gestures(&p) {
            g.set_propagation_phase(gtk4::PropagationPhase::None);
        }
        let pan = gtk4::GesturePan::new(p.orientation());
        pan.set_touch_only(false);
        pan.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let initial = p.position();
        let weak = p.downgrade();
        pan.connect_drag_update(move |g, x, _| {
            if let Some(p) = weak.upgrade() {
                g.set_state(gtk4::EventSequenceState::Claimed);
                p.set_position(initial + x.round() as i32);
            }
        });
        p.add_controller(pan);
        host.connect_fit_follows();
        drag(&host, &[], -87, true);
        check_saved(&host);
    }
    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn live_release_teardown() {
        if isolate_widget_test("video_layout::live_tests::live_release_teardown") {
            return;
        }
        let room = Room::new();
        room.store
            .save_ratios(TreeSlot::Live, &[(vec![], 0.66)])
            .unwrap();
        let host = room.open(true, (1706, 1030));
        dar(&host);
        let p = split(&host, &[0]);
        for g in layout_build::paned_drag_gestures(&p) {
            let weak = Rc::downgrade(&host);
            g.connect_drag_end(move |_, _, _| {
                if let Some(h) = weak.upgrade()
                    && !h.ratio_save_queued.borrow().is_empty()
                {
                    h.teardown();
                }
            });
        }
        drag(&host, &[0], -43, false);
        assert!(host.torn_down.get());
        check_saved(&host);
    }

    fn expected(host: &VideoLayoutHost, path: &[u8], ratio: f64) -> i32 {
        let p = split(host, path);
        crate::layout_fit::position_for_ratio(ratio, layout_build::ratio_base(&p).unwrap())
            .clamp(p.min_position(), p.max_position())
    }
    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn live_restore_after_configure() {
        if isolate_widget_test("video_layout::live_tests::live_restore_after_configure") {
            return;
        }
        let room = Room::new();
        let size = (1706, 1030);
        let mut failures = Vec::new();
        for collapsed in [false, true] {
            if collapsed {
                room.player.toggle_sidebar_collapsed();
                settle(450);
            }
            for fit in [false, true] {
                for (h, v) in [(0.7992, 0.8403), (0.8101, 0.7555)] {
                    room.store
                        .save_ratios(TreeSlot::Live, &[(vec![], h), (vec![0], v)])
                        .unwrap();
                    let original = std::fs::read(layout_config::layout_path()).unwrap();
                    for small in [true, false] {
                        let host = room.open(fit, if small { (1280, 720) } else { size });
                        if small {
                            resize(&host, size);
                        }
                        let target = (expected(&host, &[], h), expected(&host, &[0], v));
                        let before = cell(&host);
                        dar(&host);
                        let after = cell(&host);
                        let max_w = f64::from(target.0).min(f64::from(target.1) * DAR);
                        eprintln!(
                            "collapsed={collapsed} fit={fit} small={small} target={target:?} max={max_w}"
                        );
                        if target.0.abs_diff(before.0) > 1
                            || target.1.abs_diff(before.1) > 1
                            || (fit
                                && (max_w - f64::from(after.0) > 4.0
                                    || after.0 > target.0
                                    || after.1 > target.1))
                        {
                            failures.push((collapsed, fit, small, target, before, after));
                        }
                        assert_eq!(
                            original,
                            std::fs::read(layout_config::layout_path()).unwrap()
                        );
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{failures:?}");
    }

    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn live_reused_window_clamp_and_drag() {
        if isolate_widget_test("video_layout::live_tests::live_reused_window_clamp_and_drag") {
            return;
        }
        let room = Room::new();
        let large = (1706, 1030);
        let small = (1280, 720);
        let ratio = 0.7555;
        // Mount the next page into an already large PlayerWindow.
        room.open(false, large);
        for fit in [false, true] {
            for manual in [false, true] {
                room.store
                    .save_ratios(TreeSlot::Live, &[(vec![], 0.66), (vec![0], ratio)])
                    .unwrap();
                let host = room.open(fit, large);
                let v = split(&host, &[0]);
                let initial = v.position();
                assert!(initial < v.max_position());
                resize(&host, small);
                assert_eq!(v.position(), v.max_position());
                if manual {
                    drag(&host, &[0], -71, false);
                    check_saved(&host);
                    assert!(!host.use_saved_ratios.get());
                }
                let saved = room.store.current().live.split_at(&[0]).unwrap().1;
                let bytes = std::fs::read(layout_config::layout_path()).unwrap();
                resize(&host, large);
                let restored = v.position();
                eprintln!(
                    "reused fit={fit} manual={manual} initial={initial} saved={saved} restored={restored}"
                );
                assert!(restored.abs_diff(expected(&host, &[0], saved)) <= 1);
                assert_eq!(restored != initial, manual);
                dar(&host);
                assert_eq!(std::fs::read(layout_config::layout_path()).unwrap(), bytes);
            }
        }
    }

    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn live_early_drag_and_program_changes() {
        if isolate_widget_test("video_layout::live_tests::live_early_drag_and_program_changes") {
            return;
        }
        let room = Room::new();
        room.store
            .save_ratios(TreeSlot::Live, &[(vec![], 0.63)])
            .unwrap();
        for fit in [false, true] {
            let host = room.open(fit, (1706, 1030));
            drag(&host, &[], -57, false);
            check_saved(&host);
            let bytes = std::fs::read(layout_config::layout_path()).unwrap();
            let before = cell(&host);
            dar(&host);
            let after = cell(&host);
            let (x, y) = layout_build::widget_surface_origin(host.player_page.widget());
            for dx in [after.0 + 90, 80] {
                mouse(x as i32 + dx, y as i32 + 80, "click 1");
                assert!(!host.user_drag.get());
            }
            host.player_page.test_show_osd();
            settle(250);
            let button = crate::pages::settings::tests::descendants(host.player_page.widget())
                .into_iter()
                .find(|w| {
                    w.is::<gtk4::Button>()
                        && w.is_mapped()
                        && matches!(w.tooltip_text().as_deref(), Some("暂停" | "播放"))
                })
                .unwrap();
            let (bx, by) = layout_build::widget_surface_origin(&button);
            mouse(
                bx as i32 + button.width() / 2,
                by as i32 + button.height() / 2,
                "click 1",
            );
            assert!(!host.user_drag.get());
            resize(&host, (1560, 940));
            room.player.toggle_sidebar_collapsed();
            settle(400);
            host.test_apply_expanded(true);
            settle(60);
            host.test_apply_expanded(false);
            settle(100);
            host.player_page.test_emit_display_aspect(1.6);
            settle(80);
            assert_eq!(bytes, std::fs::read(layout_config::layout_path()).unwrap());
            assert!(
                after.0.abs_diff(before.0) <= 2,
                "early drag {before:?} -> {after:?}"
            );
        }
    }

    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn live_nested_drag() {
        if isolate_widget_test("video_layout::live_tests::live_nested_drag") {
            return;
        }
        let room = Room::new();
        let mut cfg = room.store.current();
        if let Node::Split { start, .. } = &mut cfg.live.root
            && let Node::Split { orientation, .. } = start.as_mut()
        {
            *orientation = layout_config::Orientation::Horizontal;
        }
        room.store.replace_and_save(cfg).unwrap();
        let host = room.open(false, (1280, 720));
        drag(&host, &[], -69, false);
        check_saved(&host);
        let before = cell(&host);
        let again = room.open(false, (1280, 720));
        let after = cell(&again);
        assert!(
            before.0.abs_diff(after.0) <= 1,
            "nested {before:?} -> {after:?}"
        );
    }
    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn live_companion_only_release() {
        if isolate_widget_test("video_layout::live_tests::live_companion_only_release") {
            return;
        }
        let room = Room::new();
        room.store
            .save_ratios(TreeSlot::Live, &[(vec![], 0.66), (vec![0], 0.55)])
            .unwrap();
        let host = room.open(true, (1706, 1030));
        let h = split(&host, &[]);
        let v = split(&host, &[0]);
        // Start within crop tolerance but two pixels away from the
        // companion value computed when the horizontal drag returns.
        let (ox, oy) = layout_build::widget_surface_origin(h.upcast_ref());
        let w = 960 - (ox as i32).rem_euclid(2);
        let height = 540 + (oy as i32).rem_euclid(2) + 2;
        h.set_position(w);
        v.set_position(height);
        settle(100);
        let before = std::fs::read(layout_config::layout_path()).unwrap();
        dar(&host);
        assert_eq!(std::fs::read(layout_config::layout_path()).unwrap(), before);
        let start = cell(&host);
        let (x, y) = (ox as i32 + h.position(), oy as i32 + 120);
        mouse(x, y, "mousedown 1");
        mouse(x - 40, y, "");
        mouse(x, y, "");
        mouse(x, y, "mouseup 1");
        let after = cell(&host);
        assert_eq!(start.0, after.0);
        assert_ne!(start.1, after.1);
        check_saved(&host);
    }
}
