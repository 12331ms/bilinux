//! Favourite-folder list page, pushed from the mine overview's "收藏夹"
//! heading. A chip switch picks one of two views, each a virtualized list
//! of 106 px [`LibraryRow`]s with its own status page:
//!
//! - 「我创建的」: the user's own folders. HeaderBar 「新建」 and a row's
//!   overflow menu (重命名 / 删除) edit the list in place; they do not
//!   reload the mine-overview rail.
//! - 「我的订阅」: the folders and seasons the user subscribed to, mixed in
//!   one list. Nothing is requested for it until its chip is first
//!   selected. A row's trailing button unsubscribes without a confirm; an
//!   entry that is no longer available is dimmed and does not open.
//!
//! Loading mirrors the watch-later list (see `pages/later.rs` and the
//! home-feed spec): scroll-driven pages behind the shared [`ScrollTrigger`]
//! hysteresis, idle autofill for short content, id dedup, and a generation
//! counter that discards in-flight responses. No timers drive anything, and
//! a view that is not showing never pulls a page for its viewport.
//! `hidden` does not cancel loads — covering this page with a folder
//! contents page must not empty it.
//!
//! End detection differs per view. Created folders are total-first:
//! `data.count` from the first response tells the last page, so requests
//! never run past the end; an empty `list` and a three-empty-batch streak
//! are defensive fallbacks. Subscriptions end only on
//! [`CollectedPage::has_more`]: folders and seasons share the pages and
//! unknown entries are dropped, so neither the count nor a page without
//! entries says anything.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::OnceLock;

use bili_api::{
    COLLECTED_PS, Client, CollectedItem, CollectedKind, CollectedPage, FavFolder, FavFolderPage,
    PREVIEW_PS, SpaceCollection,
};
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib, graphene, gsk};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::cover_cache::CoverCache;
use crate::fav_dialogs;
use crate::feed_model::{ScrollTrigger, content_shorter_than_viewport};
use crate::pages::fav::FavContentView;
use crate::runtime;
use crate::subscribe_button::{OnSubscriptionChanged, SubTarget};
use crate::tab_open::TabOpenHooks;
use crate::theme;
use crate::vod;
use crate::widgets::chips::group_chip;
use crate::widgets::fav_folder_card::{
    BUSY, CollectedObject, FavFolderObject, FavFolderRow, SELECTED, folder_row_menu,
    present_folder_delete_confirm, sync_folder_menu,
};
use crate::widgets::stats_row::local_now;

/// Maximum width of the centered overview list and chip row.
const CLAMP_MAX: i32 = 880;
/// Viewport width at or below which the split view collapses to single-column.
const SPLIT_BREAKPOINT: &str = "max-width: 820px";
const SIDEBAR_MIN_W: f64 = 280.0;
const SIDEBAR_MAX_W: f64 = 340.0;
const SIDEBAR_FRACTION: f64 = 0.28;
const SPRING_DAMPING_RATIO: f64 = 1.0;
const SPRING_MASS: f64 = 1.0;
const SPRING_STIFFNESS: f64 = 340.0;
const SPRING_EPSILON: f64 = 0.002;
const PROGRESS_EPS: f64 = 1e-6;
const OVERVIEW_ROW_H: f64 = 106.0;
const COMPACT_ROW_H: f64 = 56.0;
const CONTENT_SLIDE_DX: f32 = 28.0;

fn lerp_f32(from: f32, to: f32, t: f64) -> f32 {
    let t = t.clamp(0.0, 1.0) as f32;
    from + (to - from) * t
}

fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let u = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    u * u * (3.0 - 2.0 * u)
}

fn sidebar_width_for(viewport_w: i32) -> i32 {
    let vw = viewport_w.max(0);
    let raw = (f64::from(vw) * SIDEBAR_FRACTION).round();
    raw.clamp(SIDEBAR_MIN_W, SIDEBAR_MAX_W).min(f64::from(vw)) as i32
}

fn divider_opacity(t: f64) -> f64 {
    smoothstep(0.30, 0.90, t)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct GpuMorphFrame {
    col_x: f32,
    col_w: f32,
    col_right: f32,
    out_scale: f32,
    out_alpha: f64,
    in_scale: f32,
    in_alpha: f64,
    content_dx: f32,
    divider_alpha: f64,
}

fn gpu_morph_frame(origin_x: f32, overview_w: f32, sidebar_w: f32, t: f64) -> GpuMorphFrame {
    let t = t.clamp(0.0, 1.0);
    let col_x = lerp_f32(origin_x, 0.0, t);
    let col_w = lerp_f32(overview_w, sidebar_w, t);
    let col_right = col_x + col_w;
    let out_scale = lerp_f32(1.0, 0.50, t);
    let out_alpha = 1.0 - smoothstep(0.06, 0.62, t);
    let in_scale = lerp_f32(1.28, 1.0, t);
    let in_alpha = smoothstep(0.02, 0.48, t);
    let content_dx = ((1.0 - t) as f32) * CONTENT_SLIDE_DX;
    let divider_alpha = divider_opacity(t);
    GpuMorphFrame {
        col_x,
        col_w,
        col_right,
        out_scale,
        out_alpha,
        in_scale,
        in_alpha,
        content_dx,
        divider_alpha,
    }
}

struct BakedLayer {
    texture: gdk::Texture,
    logical_w: f32,
    logical_h: f32,
}

enum MorphLayer {
    Texture(BakedLayer),
    Node(gsk::RenderNode),
}

struct OverviewSnapshot {
    layer: MorphLayer,
    origin_x: f32,
    width: f32,
    height: f32,
}

fn bake_render_node(
    widget: &gtk4::Widget,
    node: &gsk::RenderNode,
    logical_w: f32,
    logical_h: f32,
) -> Option<BakedLayer> {
    if logical_w <= 0.0 || logical_h <= 0.0 {
        return None;
    }
    let native = widget.native()?;
    let renderer = native.renderer()?;
    let scale = native
        .surface()
        .map(|s| s.scale() as f32)
        .filter(|s| s.is_finite() && *s >= 1.0)
        .unwrap_or(1.0);
    let phys_w = (logical_w * scale).ceil().max(1.0);
    let phys_h = (logical_h * scale).ceil().max(1.0);
    let render_node = if (scale - 1.0).abs() > 1e-3 {
        let s = gtk4::Snapshot::new();
        s.scale(scale, scale);
        s.append_node(node);
        s.to_node()?
    } else {
        node.clone()
    };
    let texture = renderer.render_texture(
        &render_node,
        Some(&graphene::Rect::new(0.0, 0.0, phys_w, phys_h)),
    );
    Some(BakedLayer {
        texture,
        logical_w,
        logical_h,
    })
}

struct MorphMetrics {
    started: std::time::Instant,
    last_frame: Option<std::time::Instant>,
    frames: u32,
    max_gap_ms: f64,
    baked_overview: bool,
}

impl MorphMetrics {
    fn maybe_start(baked_overview: bool) -> Option<Self> {
        if !std::env::var_os("BILINUX_STATS").is_some_and(|v| v == "1") {
            return None;
        }
        Some(Self {
            started: std::time::Instant::now(),
            last_frame: None,
            frames: 0,
            max_gap_ms: 0.0,
            baked_overview,
        })
    }

    fn record_frame(&mut self) {
        let now = std::time::Instant::now();
        if let Some(prev) = self.last_frame.replace(now) {
            let gap_ms = (now - prev).as_secs_f64() * 1000.0;
            if gap_ms > self.max_gap_ms {
                self.max_gap_ms = gap_ms;
            }
        }
        self.frames = self.frames.saturating_add(1);
    }

    fn finish(self, baked_sidebar: bool) {
        let dur_ms = self.started.elapsed().as_secs_f64() * 1000.0;
        let avg_ms = if self.frames > 1 {
            dur_ms / f64::from(self.frames - 1)
        } else {
            dur_ms
        };
        eprintln!(
            "fav morph: frames={} dur_ms={:.1} avg_ms={:.2} max_ms={:.2} baked_overview={} baked_sidebar={}",
            self.frames, dur_ms, avg_ms, self.max_gap_ms, self.baked_overview, baked_sidebar
        );
    }
}

/// Shared compact-mode state referenced weakly by recycled rows.
struct MorphState {
    compact: Cell<bool>,
    rows: RefCell<Vec<glib::WeakRef<FavFolderRow>>>,
}

impl MorphState {
    fn new() -> Self {
        Self {
            compact: Cell::new(false),
            rows: RefCell::new(Vec::new()),
        }
    }
}

mod split_layout_imp {
    use super::*;

    pub struct FavSplitLayout {
        pub(super) content_pane: gtk4::Box,
        pub(super) list_pane: gtk4::Box,
        pub(super) divider: gtk4::Box,
        pub(super) in_split: Cell<bool>,
        pub(super) collapsed: Cell<bool>,
        pub(super) show_content: Cell<bool>,
        pub(super) anim_progress: Cell<f64>,
        pub(super) overview_snapshot: RefCell<Option<OverviewSnapshot>>,
        pub(super) cached_overview: RefCell<Option<OverviewSnapshot>>,
        pub(super) sidebar_baked: RefCell<Option<BakedLayer>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FavSplitLayout {
        type ParentType = gtk4::Widget;
        type Type = super::FavSplitLayout;
        const NAME: &'static str = "BilinuxFavSplitLayout";

        fn new() -> Self {
            let content_pane = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .hexpand(true)
                .vexpand(true)
                .build();
            let list_pane = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .vexpand(true)
                .css_classes([theme::FAV_SIDEBAR])
                .build();
            let divider = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .vexpand(true)
                .can_target(false)
                .can_focus(false)
                .css_classes([theme::FAV_SIDEBAR_DIVIDER])
                .visible(false)
                .build();
            Self {
                content_pane,
                list_pane,
                divider,
                in_split: Cell::new(false),
                collapsed: Cell::new(false),
                show_content: Cell::new(false),
                anim_progress: Cell::new(1.0),
                overview_snapshot: RefCell::new(None),
                cached_overview: RefCell::new(None),
                sidebar_baked: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for FavSplitLayout {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPS: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPS.get_or_init(|| {
                vec![
                    glib::ParamSpecBoolean::builder("collapsed")
                        .readwrite()
                        .build(),
                ]
            })
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "collapsed" => self.collapsed.get().to_value(),
                other => unreachable!("unknown property {other}"),
            }
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            match pspec.name() {
                "collapsed" => {
                    let collapsed = value.get::<bool>().expect("collapsed bool");
                    self.obj().set_collapsed(collapsed);
                }
                other => unreachable!("unknown property {other}"),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            self.content_pane.set_parent(&*obj);
            self.list_pane.set_parent(&*obj);
            self.divider.set_parent(&*obj);
            self.sync_children();
        }

        fn dispose(&self) {
            *self.overview_snapshot.borrow_mut() = None;
            *self.cached_overview.borrow_mut() = None;
            *self.sidebar_baked.borrow_mut() = None;
            self.content_pane.unparent();
            self.list_pane.unparent();
            self.divider.unparent();
        }
    }

    impl WidgetImpl for FavSplitLayout {
        fn measure(&self, orientation: gtk4::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            if self.content_pane.should_layout() {
                let _ = self.content_pane.measure(orientation, for_size);
            }
            if self.list_pane.should_layout() {
                let _ = self.list_pane.measure(orientation, for_size);
            }
            if self.divider.should_layout() {
                let _ = self.divider.measure(orientation, for_size);
            }
            if orientation == gtk4::Orientation::Horizontal {
                (0, 320, -1, -1)
            } else {
                (0, 240, -1, -1)
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            let vw = width.max(0);
            let vh = height.max(0);
            let full = gtk4::Allocation::new(0, 0, vw, vh);
            if !self.in_split.get() {
                let overview_w = vw.min(CLAMP_MAX);
                let overview_x = (vw - overview_w) / 2;
                if self.list_pane.should_layout() {
                    self.list_pane.size_allocate(
                        &gtk4::Allocation::new(overview_x, 0, overview_w, vh),
                        baseline,
                    );
                }
                return;
            }
            if self.collapsed.get() {
                if self.content_pane.should_layout() {
                    self.content_pane.size_allocate(&full, baseline);
                }
                if self.list_pane.should_layout() {
                    self.list_pane.size_allocate(&full, baseline);
                }
                return;
            }
            // Final widths allocated once on entry; GPU morph never relayouts.
            let sidebar_w = sidebar_width_for(vw);
            let content_w = (vw - sidebar_w).max(0);
            if self.list_pane.should_layout() {
                self.list_pane
                    .size_allocate(&gtk4::Allocation::new(0, 0, sidebar_w, vh), baseline);
            }
            if self.content_pane.should_layout() {
                self.content_pane.size_allocate(
                    &gtk4::Allocation::new(sidebar_w, 0, content_w, vh),
                    baseline,
                );
            }
            if self.divider.should_layout() {
                let div_x = (sidebar_w - 1).clamp(0, (vw - 1).max(0));
                self.divider
                    .size_allocate(&gtk4::Allocation::new(div_x, 0, 1, vh), baseline);
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let t = self.anim_progress.get();
            if self.in_split.get()
                && !self.collapsed.get()
                && t < 1.0 - PROGRESS_EPS
                && let Some(snap) = self.overview_snapshot.borrow().as_ref()
            {
                let w = obj.width() as f32;
                let h = obj.height() as f32;
                let sidebar_w = sidebar_width_for(obj.width()) as f32;
                let f = gpu_morph_frame(snap.origin_x, snap.width, sidebar_w, t);

                // Bake the settled compact sidebar once on frame 0 so every
                // spring tick draws two GPU quads (zero glyph re-rasterization).
                if self.sidebar_baked.borrow().is_none() && self.list_pane.is_visible() {
                    let side_w = self.list_pane.width() as f32;
                    let side_h = self.list_pane.height() as f32;
                    if side_w > 0.0 && side_h > 0.0 {
                        let side_snap = gtk4::Snapshot::new();
                        obj.snapshot_child(&self.list_pane, &side_snap);
                        if let Some(node) = side_snap.to_node()
                            && let Some(baked) =
                                bake_render_node(obj.upcast_ref(), &node, side_w, side_h)
                        {
                            *self.sidebar_baked.borrow_mut() = Some(baked);
                        }
                    }
                }

                // Layer 1: right content pane curtain-revealed with zero
                // offscreen opacity layer so cards stay crisp and fast.
                if self.content_pane.is_visible() {
                    let reveal_w = (w - f.col_right).max(0.0);
                    if reveal_w > 0.0 {
                        snapshot.push_clip(&graphene::Rect::new(f.col_right, 0.0, reveal_w, h));
                        if f.content_dx.abs() > 1e-3 {
                            snapshot.save();
                            snapshot.translate(&graphene::Point::new(f.content_dx, 0.0));
                            obj.snapshot_child(&self.content_pane, snapshot);
                            snapshot.restore();
                        } else {
                            obj.snapshot_child(&self.content_pane, snapshot);
                        }
                        snapshot.pop();
                    }
                }

                // Layer 2: moving/shrinking folder list column (GPU texture crossfade).
                snapshot.push_clip(&graphene::Rect::new(f.col_x, 0.0, f.col_w.max(0.0), h));
                if f.in_alpha > 0.0 {
                    if let Some(baked) = self.sidebar_baked.borrow().as_ref() {
                        if f.in_alpha < 1.0 {
                            snapshot.push_opacity(f.in_alpha);
                        }
                        snapshot.append_texture(
                            &baked.texture,
                            &graphene::Rect::new(
                                f.col_x,
                                0.0,
                                baked.logical_w * f.in_scale,
                                baked.logical_h * f.in_scale,
                            ),
                        );
                        if f.in_alpha < 1.0 {
                            snapshot.pop();
                        }
                    } else if self.list_pane.is_visible() {
                        if f.in_alpha < 1.0 {
                            snapshot.push_opacity(f.in_alpha);
                        }
                        snapshot.save();
                        snapshot.translate(&graphene::Point::new(f.col_x, 0.0));
                        obj.snapshot_child(&self.list_pane, snapshot);
                        snapshot.restore();
                        if f.in_alpha < 1.0 {
                            snapshot.pop();
                        }
                    }
                }
                if f.out_alpha > 0.0 {
                    match &snap.layer {
                        MorphLayer::Texture(baked) => {
                            if f.out_alpha < 1.0 {
                                snapshot.push_opacity(f.out_alpha);
                            }
                            snapshot.append_texture(
                                &baked.texture,
                                &graphene::Rect::new(
                                    f.col_x,
                                    0.0,
                                    baked.logical_w * f.out_scale,
                                    baked.logical_h * f.out_scale,
                                ),
                            );
                            if f.out_alpha < 1.0 {
                                snapshot.pop();
                            }
                        }
                        MorphLayer::Node(node) => {
                            if f.out_alpha < 1.0 {
                                snapshot.push_opacity(f.out_alpha);
                            }
                            snapshot.save();
                            snapshot.translate(&graphene::Point::new(f.col_x, 0.0));
                            snapshot.scale(f.out_scale, f.out_scale);
                            snapshot.append_node(node);
                            snapshot.restore();
                            if f.out_alpha < 1.0 {
                                snapshot.pop();
                            }
                        }
                    }
                }
                snapshot.pop();

                // Layer 3: divider following the moving right edge.
                if self.divider.is_visible() && f.divider_alpha > 0.0 {
                    if f.divider_alpha < 1.0 {
                        snapshot.push_opacity(f.divider_alpha);
                    }
                    snapshot.save();
                    snapshot.translate(&graphene::Point::new(f.col_right - sidebar_w, 0.0));
                    obj.snapshot_child(&self.divider, snapshot);
                    snapshot.restore();
                    if f.divider_alpha < 1.0 {
                        snapshot.pop();
                    }
                }
                return;
            }
            if !self.in_split.get() {
                if self.list_pane.is_visible()
                    && !self.collapsed.get()
                    && let Some(bounds) = self.list_pane.compute_bounds(&*obj)
                    && bounds.width() > 0.0
                    && bounds.height() > 0.0
                {
                    let ox = bounds.x();
                    let oy = bounds.y();
                    let child_snap = gtk4::Snapshot::new();
                    child_snap.translate(&graphene::Point::new(-ox, -oy));
                    obj.snapshot_child(&self.list_pane, &child_snap);
                    if let Some(node) = child_snap.to_node() {
                        snapshot.save();
                        snapshot.translate(&graphene::Point::new(ox, oy));
                        snapshot.append_node(&node);
                        snapshot.restore();
                        *self.cached_overview.borrow_mut() = Some(OverviewSnapshot {
                            layer: MorphLayer::Node(node),
                            origin_x: ox,
                            width: bounds.width(),
                            height: bounds.height(),
                        });
                        return;
                    }
                }
                if self.list_pane.is_visible() {
                    obj.snapshot_child(&self.list_pane, snapshot);
                }
                return;
            }
            if self.content_pane.is_visible() {
                obj.snapshot_child(&self.content_pane, snapshot);
            }
            if self.list_pane.is_visible() {
                obj.snapshot_child(&self.list_pane, snapshot);
            }
            if self.divider.is_visible() {
                obj.snapshot_child(&self.divider, snapshot);
            }
        }
    }

    impl FavSplitLayout {
        pub(super) fn sync_children(&self) {
            let in_split = self.in_split.get();
            let collapsed = self.collapsed.get();
            let show_content = self.show_content.get();
            let (show_list, show_right, show_divider) = if !in_split {
                (true, false, false)
            } else if collapsed {
                (!show_content, show_content, false)
            } else {
                (true, true, true)
            };
            if self.list_pane.is_visible() != show_list {
                self.list_pane.set_visible(show_list);
            }
            if self.content_pane.is_visible() != show_right {
                self.content_pane.set_visible(show_right);
            }
            if self.divider.is_visible() != show_divider {
                self.divider.set_visible(show_divider);
            }
            let obj = self.obj();
            obj.queue_allocate();
            obj.queue_draw();
        }
    }
}

glib::wrapper! {
    /// Custom layout hosting the folder list and the right-hand `FavContentView`.
    /// Allocates final split widths once on entry and composites the overview →
    /// sidebar morph purely on the GPU (`queue_draw` only).
    pub struct FavSplitLayout(ObjectSubclass<split_layout_imp::FavSplitLayout>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl FavSplitLayout {
    fn new() -> Self {
        glib::Object::new()
    }

    fn content_pane(&self) -> &gtk4::Box {
        &self.imp().content_pane
    }

    fn list_pane(&self) -> &gtk4::Box {
        &self.imp().list_pane
    }

    #[cfg(test)]
    fn divider(&self) -> &gtk4::Box {
        &self.imp().divider
    }

    #[cfg(test)]
    fn has_overview_snapshot(&self) -> bool {
        self.imp().overview_snapshot.borrow().is_some()
    }

    #[cfg(test)]
    fn has_baked_overview(&self) -> bool {
        self.imp()
            .overview_snapshot
            .borrow()
            .as_ref()
            .is_some_and(|s| matches!(s.layer, MorphLayer::Texture(_)))
    }

    fn has_baked_sidebar(&self) -> bool {
        self.imp().sidebar_baked.borrow().is_some()
    }

    #[cfg(test)]
    fn anim_progress(&self) -> f64 {
        self.imp().anim_progress.get()
    }

    fn is_collapsed(&self) -> bool {
        self.imp().collapsed.get()
    }

    fn take_cached_overview(&self) -> Option<OverviewSnapshot> {
        self.imp().cached_overview.borrow_mut().take()
    }

    fn clear_cached_overview(&self) {
        *self.imp().cached_overview.borrow_mut() = None;
    }

    fn set_collapsed(&self, collapsed: bool) {
        if self.imp().collapsed.replace(collapsed) != collapsed {
            if collapsed {
                self.clear_cached_overview();
                *self.imp().sidebar_baked.borrow_mut() = None;
            }
            self.imp().sync_children();
            self.notify("collapsed");
        }
    }

    fn shows_content(&self) -> bool {
        self.imp().show_content.get()
    }

    fn set_show_content(&self, show_content: bool) {
        if self.imp().show_content.replace(show_content) != show_content {
            self.imp().sync_children();
        }
    }

    fn set_in_split(&self, in_split: bool) {
        if self.imp().in_split.replace(in_split) != in_split {
            self.imp().sync_children();
        }
    }

    fn begin_morph(&self, snap: OverviewSnapshot) {
        *self.imp().sidebar_baked.borrow_mut() = None;
        *self.imp().overview_snapshot.borrow_mut() = Some(snap);
        self.imp().anim_progress.set(0.0);
        self.queue_draw();
    }

    fn set_anim_progress(&self, raw_t: f64) {
        let t = raw_t.clamp(0.0, 1.0);
        if (self.imp().anim_progress.get() - t).abs() > PROGRESS_EPS {
            self.imp().anim_progress.set(t);
            self.queue_draw();
        }
    }

    fn finish_morph(&self) {
        let had_snap = self.imp().overview_snapshot.borrow_mut().take().is_some();
        let had_side = self.imp().sidebar_baked.borrow_mut().take().is_some();
        let had_prog = (self.imp().anim_progress.replace(1.0) - 1.0).abs() > PROGRESS_EPS;
        if had_snap || had_side || had_prog {
            self.queue_draw();
        }
    }
}

/// Consecutive batches without a new entry (all duplicates, all dropped, or
/// empty) after which pagination stops. For created folders the total
/// precheck is the primary end detector.
const MAX_EMPTY_BATCHES: u32 = 3;

const CREATED_EMPTY: &str = "还没有收藏夹";
const SUBS_EMPTY: &str = "还没有订阅的收藏夹或合集";

/// Identifies one in-flight page request so a late answer from a previous
/// generation can be discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FavFoldersTicket {
    pub generation: u32,
    pub page: u32,
}

/// Folder-list batch state. One request may be in flight at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FavFoldersPhase {
    Idle,
    Loading,
    Failed,
}

/// Pagination state machine of the created view. The page owns the
/// widgets; this struct owns every decision, so the rules are testable
/// without a main loop. Past-the-end requests are never sent (`count` math
/// and `end`).
#[derive(Debug)]
pub struct FavFoldersModel {
    phase: FavFoldersPhase,
    next_page: u32,
    generation: u32,
    seen: HashSet<i64>,
    /// Total folder count from the latest response, for the paging math;
    /// `None` until the first one (the first request always goes out).
    total: Option<i64>,
    /// What the page's counter shows: the first response's total, moved
    /// by the creates and deletes made since.
    count: Option<i64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl Default for FavFoldersModel {
    fn default() -> Self {
        Self::new()
    }
}

impl FavFoldersModel {
    pub fn new() -> Self {
        Self {
            phase: FavFoldersPhase::Idle,
            next_page: 1,
            generation: 0,
            seen: HashSet::new(),
            total: None,
            count: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
        }
    }

    /// Page `p` exists iff its first slot `(p-1)*ps` is below `total`.
    fn past_last_page(&self) -> bool {
        self.total.is_some_and(|t| {
            let t = u64::try_from(t.max(0)).unwrap_or(0);
            u64::from(self.next_page.saturating_sub(1)) * u64::from(PREVIEW_PS) >= t
        })
    }

    /// Begin loading the next page. Returns the ticket to hand back on
    /// completion, or `None` while a request is already in flight or the
    /// list is known to have ended (never request past the end).
    pub fn begin_load(&mut self) -> Option<FavFoldersTicket> {
        if self.phase == FavFoldersPhase::Loading || self.end {
            return None;
        }
        if self.past_last_page() {
            self.end = true;
            return None;
        }
        self.phase = FavFoldersPhase::Loading;
        Some(FavFoldersTicket {
            generation: self.generation,
            page: self.next_page,
        })
    }

    /// Merge a page: folder-id dedup (`id == 0` is kept, not keyed); the
    /// total math, an empty list, or a third consecutive all-duplicate
    /// batch marks the end. `None` means the ticket's generation no
    /// longer matches.
    pub fn loaded(
        &mut self,
        ticket: FavFoldersTicket,
        page: FavFolderPage,
    ) -> Option<Vec<FavFolder>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = FavFoldersPhase::Idle;
        self.total = Some(page.count);
        if self.count.is_none() {
            self.count = Some(page.count.max(0));
        }
        self.next_page = self.next_page.saturating_add(1);
        let server_empty = page.folders.is_empty();
        let mut fresh = Vec::new();
        for folder in page.folders {
            if folder.id > 0 {
                if self.seen.insert(folder.id) {
                    fresh.push(folder);
                }
            } else {
                fresh.push(folder);
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        let total = u64::try_from(page.count.max(0)).unwrap_or(0);
        let last = u64::from(ticket.page) * u64::from(PREVIEW_PS) >= total;
        self.end = last || server_empty || self.empty_streak >= MAX_EMPTY_BATCHES;
        Some(fresh)
    }

    /// Mark the in-flight request failed. Loading may start again. Returns
    /// `false` for a stale ticket.
    pub fn failed(&mut self, ticket: FavFoldersTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = FavFoldersPhase::Failed;
        true
    }

    /// Forget seen ids and start again at page 1. Used by the empty /
    /// failed status retry so a late answer from the previous attempt
    /// cannot land in the new list.
    pub fn restart(&mut self) {
        self.phase = FavFoldersPhase::Idle;
        self.next_page = 1;
        self.generation = self.generation.wrapping_add(1);
        self.seen.clear();
        self.total = None;
        self.count = None;
        self.end = false;
        self.empty_streak = 0;
        self.scroll = ScrollTrigger::new();
    }

    /// Record a folder created on this page: a later page cannot append
    /// it again, and the counter grows by one. `false` when the folder is
    /// already listed (a page carrying it arrived first), so the caller
    /// adds no second row.
    pub fn note_created(&mut self, id: i64) -> bool {
        if id > 0 && !self.seen.insert(id) {
            return false;
        }
        if let Some(count) = self.count.as_mut() {
            *count = count.saturating_add(1);
        }
        true
    }

    /// Record a folder deleted here or on its contents page. The id stays
    /// in `seen` so a lagging page cannot resurrect the row, and the
    /// counter drops by one (never below 0).
    pub fn note_removed(&mut self, id: i64) {
        if id > 0 {
            self.seen.insert(id);
        }
        if let Some(count) = self.count.as_mut() {
            *count = count.saturating_sub(1).max(0);
        }
    }

    /// Folder count for the page's counter; `None` until a page loaded.
    pub fn count(&self) -> Option<i64> {
        self.count
    }

    /// Near-bottom scroll trigger with hysteresis (see [`ScrollTrigger`]).
    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    /// Whether an unfilled viewport may pull the next page: false while a
    /// request is in flight or after the end was detected.
    pub fn can_autofill(&self) -> bool {
        !self.end && self.phase != FavFoldersPhase::Loading && !self.past_last_page()
    }

    pub fn end(&self) -> bool {
        self.end
    }
}

/// Identifies one in-flight page request of the subscriptions view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollectedTicket {
    pub generation: u32,
    pub page: u32,
}

/// Pagination state machine of the subscriptions view; same shape as
/// [`FavFoldersModel`], different end rule. The list ends only when a page
/// says there is no next one ([`CollectedPage::has_more`]). A page without
/// a new entry (all dropped by the API layer, or already listed) is not
/// the end: paging goes on, for at most [`MAX_EMPTY_BATCHES`] such pages in
/// a row.
///
/// The endpoint pages by number, and unsubscribing is what this view is
/// for: every entry removed here pulls the rest of the server's list one
/// slot up, so the page after the last one fetched would skip an entry per
/// removal. The model therefore tracks how far into the server's list it
/// has read and asks for the page holding the first unread slot; entries
/// that page repeats are dropped as duplicates.
#[derive(Debug)]
pub struct CollectedModel {
    loading: bool,
    /// Index, in the server's list, of the first entry no request has
    /// covered yet: whole pages until an entry is unsubscribed here.
    unfetched: u64,
    /// An entry was unsubscribed while a request was in flight; its answer
    /// may or may not have that shift in it.
    shifted_in_flight: bool,
    generation: u32,
    seen: HashSet<(CollectedKind, i64)>,
    /// Folders plus seasons: the first response's count, lowered by the
    /// entries unsubscribed here since.
    count: Option<i64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl Default for CollectedModel {
    fn default() -> Self {
        Self::new()
    }
}

impl CollectedModel {
    pub fn new() -> Self {
        Self {
            loading: false,
            unfetched: 0,
            shifted_in_flight: false,
            generation: 0,
            seen: HashSet::new(),
            count: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
        }
    }

    /// Begin loading the page that holds the first unread slot; `None`
    /// while a request is in flight or after the end.
    pub fn begin_load(&mut self) -> Option<CollectedTicket> {
        if self.loading || self.end {
            return None;
        }
        self.loading = true;
        self.shifted_in_flight = false;
        let page = self.unfetched / u64::from(COLLECTED_PS);
        Some(CollectedTicket {
            generation: self.generation,
            page: u32::try_from(page).unwrap_or(u32::MAX).saturating_add(1),
        })
    }

    /// Merge a page and return its new entries, deduplicated on
    /// `(kind, id)` (a folder and a season may share an id). `None` means
    /// the ticket's generation no longer matches.
    pub fn loaded(
        &mut self,
        ticket: CollectedTicket,
        page: CollectedPage,
    ) -> Option<Vec<CollectedItem>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.loading = false;
        if !std::mem::take(&mut self.shifted_in_flight) {
            // Otherwise the answer may predate the shift: leave the mark
            // where the removal put it and read that stretch again.
            self.unfetched = u64::from(ticket.page) * u64::from(COLLECTED_PS);
        }
        if self.count.is_none() {
            self.count = Some(page.count.max(0));
        }
        let mut fresh = Vec::new();
        for item in page.items {
            if self.seen.insert((item.kind, item.id)) {
                fresh.push(item);
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        self.end = !page.has_more || self.empty_streak >= MAX_EMPTY_BATCHES;
        Some(fresh)
    }

    /// Mark the in-flight request failed; the same page may load again.
    /// Returns `false` for a stale ticket.
    pub fn failed(&mut self, ticket: CollectedTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.loading = false;
        self.shifted_in_flight = false;
        true
    }

    /// Forget everything and start again at page 1; a late answer from the
    /// previous attempt is discarded.
    pub fn restart(&mut self) {
        self.loading = false;
        self.unfetched = 0;
        self.shifted_in_flight = false;
        self.generation = self.generation.wrapping_add(1);
        self.seen.clear();
        self.count = None;
        self.end = false;
        self.empty_streak = 0;
        self.scroll = ScrollTrigger::new();
    }

    /// A listed entry was unsubscribed here: the counter drops by one
    /// (never below 0) and the unread part of the server's list moves one
    /// slot up. Its key stays in `seen`, so a lagging page cannot bring
    /// the row back.
    pub fn generation(&self) -> u32 {
        self.generation
    }

    pub fn note_pending_removed(&mut self) {
        if let Some(count) = self.count.as_mut() {
            *count = count.saturating_sub(1).max(0);
        }
    }

    pub fn note_restored(&mut self) {
        if let Some(count) = self.count.as_mut() {
            *count = count.saturating_add(1);
        }
    }

    pub fn note_committed_removed(&mut self) {
        self.unfetched = self.unfetched.saturating_sub(1);
        if self.loading {
            self.shifted_in_flight = true;
        }
    }

    pub fn note_removed(&mut self) {
        self.note_pending_removed();
        self.note_committed_removed();
    }

    /// An entry not fetched yet was unsubscribed elsewhere: the counter
    /// drops by one; the unread part is not shifted (the entry lies past
    /// it). Its key goes into `seen`, so a page already in flight cannot
    /// list it. Ignored after the end (then it was never listed here).
    pub fn note_removed_unfetched(&mut self, kind: CollectedKind, id: i64) {
        if self.end || !self.seen.insert((kind, id)) {
            return;
        }
        if let Some(count) = self.count.as_mut() {
            *count = count.saturating_sub(1).max(0);
        }
    }

    /// Subscription count for the page's counter; `None` until a page
    /// loaded.
    pub fn count(&self) -> Option<i64> {
        self.count
    }

    /// Near-bottom scroll trigger with hysteresis (see [`ScrollTrigger`]).
    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    /// Whether an unfilled viewport may pull the next page.
    pub fn can_autofill(&self) -> bool {
        !self.end && !self.loading
    }

    pub fn end(&self) -> bool {
        self.end
    }
}

/// The two views behind the chip switch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Created,
    Subs,
}

impl View {
    /// Child name in the page's view stack.
    fn name(self) -> &'static str {
        match self {
            View::Created => "created",
            View::Subs => "subs",
        }
    }
}

type OnFolder = Rc<dyn Fn(&FavFolderObject)>;
type OnSubscription = Rc<dyn Fn(&CollectedObject)>;
type OnOpenCollection = Rc<dyn Fn(SpaceCollection, String, String)>;

/// Shell callbacks, connected right after construction, and the row
/// controls' way back to the page (the lists are built before it).
#[derive(Default)]
struct Handlers {
    open_fav: Option<Rc<dyn Fn(i64, String)>>,
    open_collection: Option<OnOpenCollection>,
    open_prepared: Option<Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>>,
    open_space: Option<Rc<dyn Fn(i64, String)>>,
    on_subscription_changed: Option<OnSubscriptionChanged>,
    on_rename: Option<OnFolder>,
    on_delete: Option<OnFolder>,
    on_unsubscribe: Option<OnSubscription>,
}

/// One view: a single virtualized list of morphable [`FavFolderRow`]s with its
/// own status page.
struct ListPane {
    /// `"list"` / `"status"`.
    stack: gtk4::Stack,
    list_view: gtk4::ListView,
    status: adw::StatusPage,
    spinner: gtk4::Spinner,
    retry_btn: gtk4::Button,
    items: gio::ListStore,
    vadj: gtk4::Adjustment,
    hadj: gtk4::Adjustment,
}

impl ListPane {
    /// `ScrolledWindow > ListView`: the list has to be the scrollable the
    /// window scrolls, or it builds every row. `PolicyType::External` keeps
    /// horizontal width unconstrained during the overview → sidebar morph.
    fn new(list_view: gtk4::ListView, items: gio::ListStore) -> Self {
        let scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&scrolled);
        scrolled.set_child(Some(&list_view));
        scrolled.set_policy(gtk4::PolicyType::External, gtk4::PolicyType::Automatic);
        scrolled.set_vexpand(true);
        let vadj = scrolled.vadjustment();
        let hadj = scrolled.hadjustment();

        let spinner = gtk4::Spinner::new();
        spinner.set_size_request(32, 32);
        let retry_btn = gtk4::Button::builder()
            .label("重试")
            .css_classes([crate::theme::STATUS_PILL])
            .build();
        let status = adw::StatusPage::builder()
            .title("加载中")
            .child(&spinner)
            .vexpand(true)
            .build();
        status.add_css_class(crate::theme::STATUS_PAGE);

        let stack = gtk4::Stack::new();
        stack.set_transition_type(gtk4::StackTransitionType::None);
        stack.set_vexpand(true);
        stack.add_named(&scrolled, Some("list"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");

        Self {
            stack,
            list_view,
            status,
            spinner,
            retry_btn,
            items,
            vadj,
            hadj,
        }
    }

    fn stop_spinners(&self) {
        self.spinner.stop();
    }

    fn sync_spinner(&self, active_view: bool, mapped: bool) {
        if !mapped || !active_view {
            self.stop_spinners();
            return;
        }
        let loading = self.stack.visible_child_name().as_deref() == Some("status")
            && self
                .status
                .child()
                .is_some_and(|child| child.is::<gtk4::Spinner>());
        if loading {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
    }

    fn show_list(&self) {
        self.stop_spinners();
        self.stack.set_visible_child_name("list");
    }

    fn show_loading(&self) {
        self.status.set_icon_name(None);
        self.status.set_title("加载中");
        self.status.set_description(None);
        self.status.set_child(Some(&self.spinner));
        if self.stack.is_mapped() {
            self.spinner.start();
        } else {
            self.stop_spinners();
        }
        self.stack.set_visible_child_name("status");
    }

    fn show_failed(&self, message: &str) {
        self.show_retry(Some(crate::icons::CLOUD_OFF), "加载失败", Some(message));
    }

    fn show_empty(&self, title: &str) {
        self.show_retry(Some(crate::icons::FOLDER), title, None);
    }

    fn show_retry(&self, icon: Option<&str>, title: &str, description: Option<&str>) {
        self.stop_spinners();
        self.status.set_icon_name(icon);
        self.status.set_title(title);
        self.status.set_description(description);
        self.status.set_child(Some(&self.retry_btn));
        self.stack.set_visible_child_name("status");
    }
}

pub struct FavFoldersPage {
    nav_page: adw::NavigationPage,
    toasts: adw::ToastOverlay,
    client: Client,
    cache: Rc<CoverCache>,
    up_mid: i64,
    own_mid: i64,
    tab_open: Option<TabOpenHooks>,
    offline: bool,
    handlers: Rc<RefCell<Handlers>>,
    header: adw::HeaderBar,
    sidebar_back_btn: gtk4::Button,
    title_label: gtk4::Label,
    add_btn: gtk4::Button,
    #[allow(dead_code)]
    breakpoint_bin: adw::BreakpointBin,
    split_layout: FavSplitLayout,
    in_split: Cell<bool>,
    morph: Rc<MorphState>,
    anim: RefCell<Option<adw::SpringAnimation>>,
    anim_gen: Cell<u64>,
    morph_active: Cell<bool>,
    active_fav: RefCell<Option<Rc<FavContentView>>>,
    active_media_id: Cell<Option<i64>>,
    chip_row: gtk4::Box,
    chip_created: gtk4::ToggleButton,
    chip_subs: gtk4::ToggleButton,
    count_label: gtk4::Label,
    sidebar_add_btn: gtk4::Button,
    views: gtk4::Stack,
    created: ListPane,
    subs: ListPane,
    created_model: RefCell<FavFoldersModel>,
    subs_model: RefCell<CollectedModel>,
    pending_unsubs: Rc<RefCell<HashSet<(CollectedKind, i64)>>>,
    /// The subscriptions chip has been selected once, which is what sends
    /// that view's first request.
    subs_opened: Cell<bool>,
    /// A subscription was added on another page: the subscriptions view
    /// reloads from page 1 the next time it shows.
    subs_stale: Cell<bool>,
    creating: Cell<bool>,
}

impl FavFoldersPage {
    /// Build the page and request the created folders; the subscriptions
    /// wait for their chip. Every widget callback holds a weak reference:
    /// the shell's slot is the only strong owner, so popping the page
    /// finalizes the whole subtree (see the widgets spec). Loads are not
    /// cancelled on `hidden`.
    pub fn new_with_initial(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        up_mid: i64,
        own_mid: i64,
        tab_open: Option<TabOpenHooks>,
        initial: Option<(i64, String)>,
    ) -> Rc<Self> {
        let page = Self::build(client, cache, toasts, up_mid, own_mid, tab_open, false);
        if let Some((media_id, title)) = initial {
            page.select_folder(media_id, title);
        }
        page.load_created();
        page
    }

    /// The page without its first request.
    #[cfg(test)]
    pub(crate) fn new_offline(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        up_mid: i64,
    ) -> Rc<Self> {
        Self::build(client, cache, toasts, up_mid, up_mid, None, true)
    }

    #[cfg(test)]
    pub(crate) fn new_offline_with_initial(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        up_mid: i64,
        initial: Option<(i64, String)>,
    ) -> Rc<Self> {
        let page = Self::build(client, cache, toasts, up_mid, up_mid, None, true);
        if let Some((media_id, title)) = initial {
            page.select_folder(media_id, title);
        }
        page
    }

    fn build(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        up_mid: i64,
        own_mid: i64,
        tab_open: Option<TabOpenHooks>,
        offline: bool,
    ) -> Rc<Self> {
        theme::install();

        let header = crate::widgets::page_chrome::header_bar();
        let title_label = gtk4::Label::new(Some("收藏夹"));
        header.set_title_widget(Some(&title_label));
        let sidebar_back_btn = gtk4::Button::builder()
            .icon_name(crate::icons::CHEVRON_LEFT)
            .tooltip_text("返回收藏夹列表")
            .css_classes(["flat", theme::ICON_BTN])
            .visible(false)
            .build();
        header.pack_start(&sidebar_back_btn);
        let add_btn = gtk4::Button::builder()
            .label("新建")
            .css_classes(["flat"])
            .build();
        header.pack_end(&add_btn);

        let chip_created = group_chip("我创建的");
        chip_created.set_active(true);
        let chip_subs = group_chip("我的订阅");
        chip_subs.set_group(Some(&chip_created));
        let count_label = gtk4::Label::builder()
            .css_classes(["caption", "dim-label"])
            .visible(false)
            .build();
        let sidebar_add_btn = gtk4::Button::builder()
            .icon_name(crate::icons::ADD)
            .tooltip_text("新建收藏夹")
            .css_classes(["flat", theme::ICON_BTN])
            .visible(false)
            .build();
        // Margins interpolate from 16/8 (overview) to 12/6 (compact sidebar).
        let chip_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .margin_start(16)
            .margin_end(16)
            .margin_top(8)
            .margin_bottom(8)
            .build();
        chip_row.append(&chip_created);
        chip_row.append(&chip_subs);
        chip_row.append(&gtk4::Box::builder().hexpand(true).build());
        chip_row.append(&count_label);
        chip_row.append(&sidebar_add_btn);
        let chip_bar = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .css_classes([theme::FAV_SIDEBAR_TOP])
            .build();
        chip_bar.append(&chip_row);

        let handlers = Rc::new(RefCell::new(Handlers::default()));
        let morph = Rc::new(MorphState::new());
        let created_items = gio::ListStore::new::<FavFolderObject>();
        let created_list = build_created_list(&created_items, &cache, &handlers, &morph);
        let created = ListPane::new(created_list, created_items);

        let subs_items = gio::ListStore::new::<CollectedObject>();
        let subs_list = build_subs_list(&subs_items, &cache, &handlers, &morph);
        let subs = ListPane::new(subs_list, subs_items);

        let views = gtk4::Stack::new();
        views.set_transition_type(gtk4::StackTransitionType::None);
        views.set_vexpand(true);
        views.add_named(&created.stack, Some(View::Created.name()));
        views.add_named(&subs.stack, Some(View::Subs.name()));

        let split_layout = FavSplitLayout::new();
        let list_pane = split_layout.list_pane();
        list_pane.append(&chip_bar);
        list_pane.append(&views);

        let breakpoint_bin = adw::BreakpointBin::builder()
            .width_request(320)
            .height_request(240)
            .child(&split_layout)
            .build();
        let bp = adw::Breakpoint::new(
            adw::BreakpointCondition::parse(SPLIT_BREAKPOINT)
                .expect("static split breakpoint condition parses"),
        );
        bp.add_setter(&split_layout, "collapsed", Some(&true.to_value()));
        breakpoint_bin.add_breakpoint(bp);

        let toolbar =
            crate::widgets::page_chrome::page_toolbar(&header, &[], breakpoint_bin.upcast_ref());

        let this = Rc::new(Self {
            nav_page: adw::NavigationPage::with_tag(&toolbar, "收藏夹", "fav_folders"),
            toasts,
            client,
            cache,
            up_mid,
            own_mid,
            tab_open,
            offline,
            handlers,
            header,
            sidebar_back_btn,
            title_label,
            add_btn,
            breakpoint_bin,
            split_layout,
            in_split: Cell::new(false),
            morph,
            anim: RefCell::new(None),
            anim_gen: Cell::new(0),
            morph_active: Cell::new(false),
            active_fav: RefCell::new(None),
            active_media_id: Cell::new(None),
            chip_row,
            chip_created,
            chip_subs,
            count_label,
            sidebar_add_btn,
            views,
            created,
            subs,
            created_model: RefCell::new(FavFoldersModel::new()),
            subs_model: RefCell::new(CollectedModel::new()),
            pending_unsubs: Rc::default(),
            subs_opened: Cell::new(false),
            subs_stale: Cell::new(false),
            creating: Cell::new(false),
        });
        this.bind_widgets();
        this
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    pub fn teardown(&self) {
        self.stop_animation();
        self.split_layout.clear_cached_overview();
        self.created.stop_spinners();
        self.subs.stop_spinners();
        self.unmount_active_fav();
    }

    #[cfg(test)]
    pub fn connect_open_fav(&self, f: Rc<dyn Fn(i64, String)>) {
        self.handlers.borrow_mut().open_fav = Some(f);
    }

    /// Open a subscribed season; arguments are `(collection, owner_name, owner_face)`.
    pub fn connect_open_collection(&self, f: OnOpenCollection) {
        self.handlers.borrow_mut().open_collection = Some(f);
    }

    pub fn connect_prepared(&self, f: Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>) {
        self.handlers.borrow_mut().open_prepared = Some(Rc::clone(&f));
        if let Some(active) = self.active_fav.borrow().as_ref() {
            active.connect_prepared(f);
        }
    }

    pub fn connect_open_space(&self, f: Rc<dyn Fn(i64, String)>) {
        self.handlers.borrow_mut().open_space = Some(Rc::clone(&f));
        if let Some(active) = self.active_fav.borrow().as_ref() {
            active.connect_open_space(f);
        }
    }

    pub fn connect_subscription_changed(&self, f: OnSubscriptionChanged) {
        self.handlers.borrow_mut().on_subscription_changed = Some(f);
    }

    fn in_split(&self) -> bool {
        self.in_split.get()
    }

    fn is_animating(&self) -> bool {
        self.morph_active.get()
    }

    fn content_host(&self) -> &gtk4::Box {
        self.split_layout.content_pane()
    }

    fn set_compact_mode(&self, compact: bool) {
        let was_compact = self.morph.compact.replace(compact);
        let (margin_x, margin_y, spacing) = if compact { (12, 6, 4) } else { (16, 8, 6) };
        if self.chip_row.margin_start() != margin_x {
            self.chip_row.set_margin_start(margin_x);
            self.chip_row.set_margin_end(margin_x);
        }
        if self.chip_row.margin_top() != margin_y {
            self.chip_row.set_margin_top(margin_y);
            self.chip_row.set_margin_bottom(margin_y);
        }
        if self.chip_row.spacing() != spacing {
            self.chip_row.set_spacing(spacing);
        }
        if self.created.hadj.value() != 0.0 {
            self.created.hadj.set_value(0.0);
        }
        if self.subs.hadj.value() != 0.0 {
            self.subs.hadj.set_value(0.0);
        }
        self.morph.rows.borrow_mut().retain(|weak| {
            if let Some(row) = weak.upgrade() {
                row.set_compact(compact);
                true
            } else {
                false
            }
        });
        if !was_compact && compact {
            let adj = &self.pane(self.current_view()).vadj;
            let anchor_y = adj.value();
            if anchor_y > 0.0 {
                let max_val = (adj.upper() - adj.page_size()).max(0.0);
                adj.set_value((anchor_y * (COMPACT_ROW_H / OVERVIEW_ROW_H)).clamp(0.0, max_val));
            }
        }
    }

    fn stop_animation(&self) {
        self.anim_gen.set(self.anim_gen.get().wrapping_add(1));
        self.morph_active.set(false);
        if let Some(anim) = self.anim.borrow_mut().take() {
            anim.pause();
        }
        self.split_layout.finish_morph();
    }

    fn start_gpu_morph(self: &Rc<Self>, mut snap: OverviewSnapshot) {
        let generation = self.anim_gen.get().wrapping_add(1);
        self.anim_gen.set(generation);
        if let Some(old) = self.anim.borrow_mut().take() {
            old.pause();
        }
        if let MorphLayer::Node(ref node) = snap.layer
            && let Some(baked) = bake_render_node(
                self.split_layout.upcast_ref(),
                node,
                snap.width,
                snap.height,
            )
        {
            snap.layer = MorphLayer::Texture(baked);
        }
        let baked_overview = matches!(snap.layer, MorphLayer::Texture(_));
        self.morph_active.set(true);
        // Pin frame 0 seamlessly at `t = 0.0` while the one-time split layout
        // completes and the sidebar texture bakes, then launch the critically
        // damped spring right after frame 0 paints.
        self.split_layout.begin_morph(snap);

        let weak_start = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(this) = weak_start.upgrade() else {
                return;
            };
            if this.anim_gen.get() != generation || !this.morph_active.get() {
                return;
            }
            let metrics = Rc::new(RefCell::new(MorphMetrics::maybe_start(baked_overview)));
            let weak_target = Rc::downgrade(&this);
            let target_metrics = Rc::clone(&metrics);
            let cb_target = adw::CallbackAnimationTarget::new(move |value| {
                if let Some(this) = weak_target.upgrade()
                    && this.anim_gen.get() == generation
                {
                    if let Some(m) = target_metrics.borrow_mut().as_mut() {
                        m.record_frame();
                    }
                    this.split_layout.set_anim_progress(value);
                }
            });
            let anim = adw::SpringAnimation::new(
                &this.split_layout,
                0.0,
                1.0,
                adw::SpringParams::new(SPRING_DAMPING_RATIO, SPRING_MASS, SPRING_STIFFNESS),
                cb_target,
            );
            anim.set_epsilon(SPRING_EPSILON);
            anim.set_clamp(true);
            let weak_done = Rc::downgrade(&this);
            let done_metrics = Rc::clone(&metrics);
            anim.connect_done(move |_| {
                if let Some(this) = weak_done.upgrade()
                    && this.anim_gen.get() == generation
                {
                    let baked_sidebar = this.split_layout.has_baked_sidebar();
                    if let Some(m) = done_metrics.borrow_mut().take() {
                        m.finish(baked_sidebar);
                    }
                    *this.anim.borrow_mut() = None;
                    this.morph_active.set(false);
                    this.split_layout.finish_morph();
                    this.autofill_if_short(this.current_view());
                }
            });
            // Store before `play()` and hold no RefCell borrow across `play()`
            // because libadwaita completes synchronously when animations are off.
            *this.anim.borrow_mut() = Some(anim.clone());
            anim.play();
        });
    }

    fn sync_header_chrome(&self) {
        let in_split = self.in_split.get();
        let collapsed_content =
            in_split && self.split_layout.is_collapsed() && self.split_layout.shows_content();
        self.sidebar_back_btn.set_visible(collapsed_content);
        self.header.set_show_back_button(!collapsed_content);
        let is_created = self.current_view() == View::Created;
        self.add_btn.set_visible(!in_split && is_created);
        self.sidebar_add_btn.set_visible(in_split && is_created);
        if collapsed_content && let Some(active) = self.active_fav.borrow().as_ref() {
            self.title_label.set_label(&active.title());
        } else {
            self.title_label.set_label("收藏夹");
        }
    }

    fn sync_spinners(&self) {
        let mapped = self.nav_page.is_mapped();
        let view = self.current_view();
        self.created.sync_spinner(view == View::Created, mapped);
        self.subs.sync_spinner(view == View::Subs, mapped);
    }

    fn unmount_active_fav(&self) {
        let Some(old) = self.active_fav.borrow_mut().take() else {
            return;
        };
        old.teardown();
        self.header.remove(old.more_btn());
        self.header.remove(old.search_btn());
        self.header.remove(old.view_toggle_btn());
        self.nav_page
            .insert_action_group("fav", None::<&gio::ActionGroup>);
        self.content_host().remove(old.widget());
    }

    fn return_to_overview(&self) {
        self.stop_animation();
        self.unmount_active_fav();
        self.active_media_id.set(None);
        self.sync_selected_flags(None);
        self.in_split.set(false);
        self.set_compact_mode(false);
        self.split_layout.set_in_split(false);
        self.split_layout.set_show_content(false);
        self.sync_header_chrome();
        self.sync_spinners();
    }

    fn sync_selected_flags(&self, selected_id: Option<i64>) {
        let n_created = self.created.items.n_items();
        for i in 0..n_created {
            if let Some(obj) = self.created.items.item(i).and_downcast::<FavFolderObject>() {
                obj.set_selected(selected_id == Some(obj.item().id));
            }
        }
        let n_subs = self.subs.items.n_items();
        for i in 0..n_subs {
            if let Some(obj) = self.subs.items.item(i).and_downcast::<CollectedObject>() {
                let item = obj.item();
                obj.set_selected(
                    item.kind == CollectedKind::Folder && selected_id == Some(item.id),
                );
            }
        }
    }

    /// Open `media_id` inside the split view's right content pane (switching
    /// out of overview mode if needed).
    pub fn select_folder(self: &Rc<Self>, media_id: i64, title: String) {
        if media_id <= 0 {
            return;
        }
        if self.in_split() && self.active_media_id.get() == Some(media_id) {
            self.split_layout.set_show_content(true);
            self.sync_header_chrome();
            return;
        }
        let was_in_split = self.in_split();
        let overview_snap = if !was_in_split {
            let should_animate = self.nav_page.is_mapped()
                && !self.split_layout.is_collapsed()
                && gtk4::Settings::default().is_some_and(|s| s.is_gtk_enable_animations());
            if should_animate {
                self.split_layout.take_cached_overview()
            } else {
                self.split_layout.clear_cached_overview();
                None
            }
        } else {
            None
        };

        self.unmount_active_fav();
        self.active_media_id.set(Some(media_id));
        self.sync_selected_flags(Some(media_id));

        let content = if self.offline {
            #[cfg(test)]
            {
                FavContentView::new_offline(
                    self.client.clone(),
                    Rc::clone(&self.cache),
                    self.toasts.clone(),
                    media_id,
                    &title,
                    self.own_mid,
                )
            }
            #[cfg(not(test))]
            unreachable!()
        } else {
            FavContentView::new(
                self.client.clone(),
                Rc::clone(&self.cache),
                self.toasts.clone(),
                media_id,
                &title,
                self.own_mid,
                self.tab_open.clone(),
            )
        };

        {
            let handlers = self.handlers.borrow();
            if let Some(cb) = handlers.open_prepared.clone() {
                content.connect_prepared(cb);
            }
            if let Some(cb) = handlers.open_space.clone() {
                content.connect_open_space(cb);
            }
        }
        {
            let this = Rc::downgrade(self);
            content.connect_folder_edited(Rc::new(move |id, new_title, intro, privacy| {
                if let Some(this) = this.upgrade() {
                    this.apply_folder_edit(id, new_title, intro, privacy);
                }
            }));
        }
        {
            let this = Rc::downgrade(self);
            content.connect_folder_deleted(Rc::new(move |id| {
                if let Some(this) = this.upgrade() {
                    this.remove_id(id);
                }
            }));
        }
        {
            let this = Rc::downgrade(self);
            content.connect_title_changed(Rc::new(move |_| {
                if let Some(this) = this.upgrade() {
                    this.sync_header_chrome();
                }
            }));
        }
        {
            let this = Rc::downgrade(self);
            content.connect_subscription_changed(Rc::new(move |target, subscribed| {
                if let Some(this) = this.upgrade() {
                    this.note_subscription(target, subscribed);
                    if let Some(cb) = this.handlers.borrow().on_subscription_changed.clone() {
                        cb(target, subscribed);
                    }
                }
            }));
        }

        self.content_host().append(content.widget());
        self.header.pack_end(content.more_btn());
        self.header.pack_end(content.search_btn());
        self.header.pack_end(content.view_toggle_btn());
        self.nav_page
            .insert_action_group("fav", Some(content.action_group()));
        content
            .search_bar()
            .set_key_capture_widget(Some(&self.nav_page));

        *self.active_fav.borrow_mut() = Some(content);
        if !was_in_split {
            self.in_split.set(true);
            self.set_compact_mode(true);
            self.split_layout.set_in_split(true);
            self.split_layout.set_show_content(true);
            self.sync_header_chrome();
            if let Some(snap) = overview_snap {
                self.start_gpu_morph(snap);
            } else {
                self.stop_animation();
            }
        } else {
            self.split_layout.set_show_content(true);
            self.sync_header_chrome();
        }
        self.sync_spinners();
    }

    fn toast(&self, message: &str) {
        crate::toasts::show(&self.toasts, message);
    }

    fn window(&self) -> Option<gtk4::Window> {
        self.nav_page.root().and_downcast::<gtk4::Window>()
    }

    fn pane(&self, view: View) -> &ListPane {
        match view {
            View::Created => &self.created,
            View::Subs => &self.subs,
        }
    }

    fn current_view(&self) -> View {
        if self.chip_subs.is_active() {
            View::Subs
        } else {
            View::Created
        }
    }

    fn bind_widgets(self: &Rc<Self>) {
        {
            let this = Rc::downgrade(self);
            self.nav_page.connect_map(move |_| {
                if let Some(this) = this.upgrade() {
                    this.sync_spinners();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.nav_page.connect_unmap(move |_| {
                if let Some(this) = this.upgrade() {
                    this.stop_animation();
                    this.split_layout.clear_cached_overview();
                    this.created.stop_spinners();
                    this.subs.stop_spinners();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.sidebar_back_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.split_layout.set_show_content(false);
                    this.sync_header_chrome();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.split_layout
                .connect_notify_local(Some("collapsed"), move |layout, _| {
                    if let Some(this) = this.upgrade() {
                        if layout.is_collapsed() {
                            this.stop_animation();
                        }
                        this.sync_header_chrome();
                    }
                });
        }
        {
            let this = Rc::downgrade(self);
            let keys = gtk4::EventControllerKey::new();
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gtk4::gdk::Key::Escape
                    && let Some(this) = this.upgrade()
                {
                    if let Some(active) = this.active_fav.borrow().as_ref()
                        && active.handle_escape()
                    {
                        return glib::Propagation::Stop;
                    }
                    if this.in_split()
                        && this.split_layout.is_collapsed()
                        && this.split_layout.shows_content()
                    {
                        this.split_layout.set_show_content(false);
                        this.sync_header_chrome();
                        return glib::Propagation::Stop;
                    }
                }
                glib::Propagation::Proceed
            });
            self.nav_page.add_controller(keys);
        }
        {
            let mut handlers = self.handlers.borrow_mut();
            let this = Rc::downgrade(self);
            handlers.on_rename = Some(Rc::new(move |obj| {
                if let Some(this) = this.upgrade() {
                    this.prompt_rename(obj);
                }
            }));
            let this = Rc::downgrade(self);
            handlers.on_delete = Some(Rc::new(move |obj| {
                if let Some(this) = this.upgrade() {
                    this.prompt_delete(obj);
                }
            }));
            let this = Rc::downgrade(self);
            handlers.on_unsubscribe = Some(Rc::new(move |obj| {
                if let Some(this) = this.upgrade() {
                    this.start_unsubscribe(obj);
                }
            }));
        }
        {
            // Back on top after a page that subscribed to something.
            let this = Rc::downgrade(self);
            self.nav_page.connect_shown(move |_| {
                if let Some(this) = this.upgrade() {
                    this.reload_subs_if_stale();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.add_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.prompt_create();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.sidebar_add_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.prompt_create();
                }
            });
        }
        for (chip, view) in [
            (&self.chip_created, View::Created),
            (&self.chip_subs, View::Subs),
        ] {
            let this = Rc::downgrade(self);
            chip.connect_toggled(move |chip| {
                if !chip.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.select_view(view);
                }
            });
        }
        for view in [View::Created, View::Subs] {
            let pane = self.pane(view);
            {
                let this = Rc::downgrade(self);
                pane.retry_btn.connect_clicked(move |_| {
                    if let Some(this) = this.upgrade() {
                        this.retry(view);
                    }
                });
            }
            {
                let this = Rc::downgrade(self);
                pane.list_view.connect_activate(move |_, position| {
                    if let Some(this) = this.upgrade() {
                        this.on_row_activated(view, position);
                    }
                });
            }
            {
                let this = Rc::downgrade(self);
                pane.vadj.connect_value_changed(move |_| {
                    if let Some(this) = this.upgrade() {
                        this.on_scroll(view);
                    }
                });
            }
            {
                let this = Rc::downgrade(self);
                pane.vadj.connect_changed(move |_| {
                    if let Some(this) = this.upgrade() {
                        this.autofill_if_short(view);
                    }
                });
            }
        }
    }

    /// A chip became active. The subscriptions load on their first visit;
    /// after that a switch only swaps the visible list.
    fn select_view(self: &Rc<Self>, view: View) {
        let leaving = match view {
            View::Created => View::Subs,
            View::Subs => View::Created,
        };
        self.pane(leaving).stop_spinners();
        self.add_btn
            .set_visible(!self.in_split() && view == View::Created);
        self.sidebar_add_btn
            .set_visible(self.in_split() && view == View::Created);
        self.park_focus(self.pane(leaving));
        self.views.set_visible_child_name(view.name());
        self.sync_count();
        self.sync_spinners();
        if view == View::Subs && !self.subs_opened.replace(true) {
            self.subs_stale.set(false);
            self.load_subs();
        } else if !self.reload_subs_if_stale() {
            // A page that arrived while the view was hidden did not get to
            // fill the viewport.
            self.autofill_if_short(view);
        }
    }

    /// Start the subscriptions over when another page subscribed to
    /// something since they loaded and they are the showing view. Returns
    /// whether it did.
    fn reload_subs_if_stale(self: &Rc<Self>) -> bool {
        if self.current_view() != View::Subs || !self.subs_stale.replace(false) {
            return false;
        }
        tracing::debug!("fav folders: subscriptions reload after a change elsewhere");
        self.park_focus(&self.subs);
        self.subs_model.borrow_mut().restart();
        self.subs.items.remove_all();
        self.sync_count();
        self.load_subs();
        true
    }

    /// A subscription changed on another page (folder contents, season or
    /// player page). An unsubscribed entry leaves this list like one
    /// unsubscribed here (if it is listed); a new one shows up when the
    /// subscriptions reload, the next time they show. Before their first
    /// visit there is nothing to update.
    pub fn note_subscription(self: &Rc<Self>, target: SubTarget, subscribed: bool) {
        if !self.subs_opened.get() {
            return;
        }
        if subscribed {
            self.subs_stale.set(true);
            return;
        }
        let (kind, id) = match target {
            SubTarget::Folder(id) => (CollectedKind::Folder, id),
            SubTarget::Season(id) => (CollectedKind::Season, id),
        };
        self.drop_subscription(kind, id);
    }

    /// Call before `pane` is hidden or loses the control that may hold the
    /// focus (chip switch, retry, last row removed). A focus left inside
    /// would vanish with its widget, the window would have none, and the
    /// next Tab would restart at the rail; parked in the header (the chips
    /// are not focusable), Tab reaches the new content without passing the
    /// rail.
    fn park_focus(&self, pane: &ListPane) {
        let Some(window) = self.window() else {
            return;
        };
        let Some(focus) = GtkWindowExt::focus(&window) else {
            return;
        };
        if !focus.is_ancestor(&pane.stack) {
            return;
        }
        if !self.header.child_focus(gtk4::DirectionType::TabForward) {
            GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
        }
    }

    /// 「N 个」 for the showing view, hidden until its first page loaded.
    fn sync_count(&self) {
        let count = match self.current_view() {
            View::Created => self.created_model.borrow().count(),
            View::Subs => self.subs_model.borrow().count(),
        };
        if let Some(count) = count {
            self.count_label.set_label(&format!("{count} 个"));
        }
        self.count_label.set_visible(count.is_some());
    }

    pub fn refresh(self: &Rc<Self>) {
        if self.is_animating()
            || self.creating.get()
            || !self.pending_unsubs.borrow().is_empty()
            || (0..self.created.items.n_items()).any(|i| {
                self.created
                    .items
                    .item(i)
                    .and_downcast::<FavFolderObject>()
                    .is_some_and(|obj| obj.busy())
            })
        {
            return;
        }
        // In split mode the visible folder owns its own filters and batch selection.
        let content = self.active_fav.borrow().clone();
        if let Some(content) = content
            && (!self.split_layout.is_collapsed() || self.split_layout.shows_content())
        {
            content.refresh();
            return;
        }
        self.retry(self.current_view());
    }

    fn retry(self: &Rc<Self>, view: View) {
        // The spinner is about to replace the (possibly focused) button.
        let pane = self.pane(view);
        self.park_focus(pane);
        match view {
            View::Created => self.created_model.borrow_mut().restart(),
            View::Subs => {
                self.subs_stale.set(false);
                self.subs_model.borrow_mut().restart();
            }
        }
        pane.items.remove_all();
        pane.vadj.set_value(0.0);
        self.sync_count();
        self.load(view);
    }

    fn load(self: &Rc<Self>, view: View) {
        match view {
            View::Created => self.load_created(),
            View::Subs => self.load_subs(),
        }
    }

    fn on_scroll(self: &Rc<Self>, view: View) {
        if self.is_animating() || view != self.current_view() {
            return;
        }
        let adj = &self.pane(view).vadj;
        let (upper, value, page) = (adj.upper(), adj.value(), adj.page_size());
        let load = match view {
            View::Created => self
                .created_model
                .borrow_mut()
                .scroll_should_load(upper, value, page),
            View::Subs => self
                .subs_model
                .borrow_mut()
                .scroll_should_load(upper, value, page),
        };
        if load {
            self.load(view);
        }
    }

    /// Pull the next page when the showing view's list does not fill its
    /// viewport. A view that is not showing, or shows its status page, has
    /// no viewport to fill and asks for nothing.
    fn autofill_if_short(self: &Rc<Self>, view: View) {
        if self.is_animating() || view != self.current_view() {
            return;
        }
        let pane = self.pane(view);
        if pane.stack.visible_child_name().as_deref() != Some("list") {
            return;
        }
        let adj = &pane.vadj;
        if !content_shorter_than_viewport(adj.upper(), adj.page_size()) {
            return;
        }
        let fill = match view {
            View::Created => self.created_model.borrow().can_autofill(),
            View::Subs => self.subs_model.borrow().can_autofill(),
        };
        if fill {
            self.load(view);
        }
    }

    fn autofill_when_idle(self: &Rc<Self>, view: View) {
        let this = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(this) = this.upgrade() {
                this.autofill_if_short(view);
            }
        });
    }

    fn on_row_activated(self: &Rc<Self>, view: View, position: u32) {
        let item = self.pane(view).items.item(position);
        match view {
            View::Created => {
                if let Some(obj) = item.and_downcast::<FavFolderObject>() {
                    let folder = obj.item();
                    self.open_fav(folder.id, &folder.title);
                }
            }
            View::Subs => {
                if let Some(obj) = item.and_downcast::<CollectedObject>() {
                    self.open_subscription(obj.item());
                }
            }
        }
    }

    fn open_fav(self: &Rc<Self>, media_id: i64, title: &str) {
        if media_id <= 0 {
            return;
        }
        if let Some(open) = self.handlers.borrow().open_fav.clone() {
            open(media_id, title.to_owned());
            return;
        }
        self.select_folder(media_id, title.to_owned());
    }

    /// A subscribed folder opens in the split view's right pane (read-only
    /// there, since it is someone else's); a season opens the season page. An
    /// entry that is no longer available does not open.
    fn open_subscription(self: &Rc<Self>, item: &CollectedItem) {
        if item.invalid {
            return;
        }
        match item.kind {
            CollectedKind::Folder => self.open_fav(item.id, &item.title),
            CollectedKind::Season => {
                let Some(collection) = item.to_collection() else {
                    self.toast("暂不支持");
                    return;
                };
                let open = self.handlers.borrow().open_collection.clone();
                let Some(open) = open else {
                    tracing::error!("shell did not connect open_collection");
                    return;
                };
                open(collection, item.upper_name.clone(), item.upper_face.clone());
            }
        }
    }

    fn load_created(self: &Rc<Self>) {
        let Some(ticket) = self.created_model.borrow_mut().begin_load() else {
            return;
        };
        if self.created.items.n_items() == 0 {
            self.created.show_loading();
        }
        let client = self.client.clone();
        let up_mid = self.up_mid;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.fav_folders(up_mid, ticket.page).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_created_loaded(ticket, page),
                Ok(Err(ref e)) => this.on_created_failed(ticket, &folders_error_message(e)),
                Err(e) => this.on_created_failed(ticket, &format!("fav_folders join: {e}")),
            }
        });
    }

    fn on_created_loaded(self: &Rc<Self>, ticket: FavFoldersTicket, page: FavFolderPage) {
        let Some(fresh) = self.created_model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        let selected = self.active_media_id.get();
        for folder in fresh {
            let obj = FavFolderObject::new(folder);
            obj.set_selected(selected == Some(obj.item().id));
            self.created.items.append(&obj);
        }
        self.sync_count();
        if self.created.items.n_items() > 0 {
            self.created.show_list();
        } else if self.created_model.borrow().end() {
            self.created.show_empty(CREATED_EMPTY);
            return;
        } else {
            // Nothing listed yet and not the end (a page of rows deleted
            // here): the spinner stays, and with no list showing autofill
            // would never ask for the next page. The model caps the streak.
            self.refill_created();
            return;
        }
        if self.created_model.borrow().can_autofill() {
            self.autofill_when_idle(View::Created);
        }
    }

    fn on_created_failed(&self, ticket: FavFoldersTicket, message: &str) {
        if !self.created_model.borrow_mut().failed(ticket) {
            return;
        }
        if self.created.items.n_items() == 0 {
            self.created.show_failed(message);
        } else {
            self.toast(message);
        }
    }

    fn load_subs(self: &Rc<Self>) {
        let Some(ticket) = self.subs_model.borrow_mut().begin_load() else {
            return;
        };
        if self.subs.items.n_items() == 0 {
            self.subs.show_loading();
        }
        let client = self.client.clone();
        let up_mid = self.up_mid;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.fav_collected(up_mid, ticket.page).await })
                    .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_subs_loaded(ticket, page),
                Ok(Err(ref e)) => this.on_subs_failed(ticket, &folders_error_message(e)),
                Err(e) => this.on_subs_failed(ticket, &format!("fav_collected join: {e}")),
            }
        });
    }

    fn on_subs_loaded(self: &Rc<Self>, ticket: CollectedTicket, page: CollectedPage) {
        let Some(fresh) = self.subs_model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        let none_fresh = fresh.is_empty();
        let selected = self.active_media_id.get();
        for item in fresh {
            let obj = CollectedObject::new(item);
            let inner = obj.item();
            obj.set_selected(inner.kind == CollectedKind::Folder && selected == Some(inner.id));
            self.subs.items.append(&obj);
        }
        self.sync_count();
        let ended = self.subs_model.borrow().end();
        if self.subs.items.n_items() > 0 {
            self.subs.show_list();
        } else if ended {
            self.subs.show_empty(SUBS_EMPTY);
        }
        if ended {
            return;
        }
        if none_fresh {
            // Not the last page, yet nothing new on it: later pages may
            // still hold entries, and no viewport change would ask for
            // them. The model caps the streak.
            self.load_subs();
        } else {
            self.autofill_when_idle(View::Subs);
        }
    }

    fn on_subs_failed(&self, ticket: CollectedTicket, message: &str) {
        if !self.subs_model.borrow_mut().failed(ticket) {
            return;
        }
        if self.subs.items.n_items() == 0 {
            self.subs.show_failed(message);
        } else {
            self.toast(message);
        }
    }

    fn prompt_create(self: &Rc<Self>) {
        if self.creating.get() {
            return;
        }
        let this = Rc::downgrade(self);
        fav_dialogs::present_folder_title_dialog(
            self.window().as_ref(),
            "新建收藏夹",
            "",
            "创建",
            move |title| {
                if let Some(this) = this.upgrade() {
                    this.start_create(title);
                }
            },
        );
    }

    fn prompt_rename(self: &Rc<Self>, obj: &FavFolderObject) {
        let folder = obj.item();
        if folder.id <= 0 || obj.busy() {
            return;
        }
        let media_id = folder.id;
        let this = Rc::downgrade(self);
        fav_dialogs::present_folder_title_dialog(
            self.window().as_ref(),
            "重命名",
            &folder.title,
            "保存",
            move |title| {
                if let Some(this) = this.upgrade() {
                    this.start_rename(media_id, title);
                }
            },
        );
    }

    fn prompt_delete(self: &Rc<Self>, obj: &FavFolderObject) {
        let folder = obj.item();
        if folder.id <= 0 || folder.is_default() || obj.busy() {
            return;
        }
        let media_id = folder.id;
        let this = Rc::downgrade(self);
        present_folder_delete_confirm(self.window().as_ref(), &folder.title, move || {
            if let Some(this) = this.upgrade() {
                this.start_delete(media_id);
            }
        });
    }

    fn start_create(self: &Rc<Self>, title: String) {
        if title.trim().is_empty() || self.creating.get() {
            return;
        }
        self.creating.set(true);
        self.add_btn.set_sensitive(false);
        self.sidebar_add_btn.set_sensitive(false);
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move { client.fav_folder_add(&title).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.creating.set(false);
            this.add_btn.set_sensitive(true);
            this.sidebar_add_btn.set_sensitive(true);
            match result {
                Ok(Ok(folder)) => this.prepend_folder(folder),
                Ok(Err(e)) => this.toast(&folders_error_message(&e)),
                Err(e) => {
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "fav folder add join failed");
                }
            }
        });
    }

    /// Rename through `fav_folder_edit`, sending the folder's intro, cover
    /// and privacy back unchanged. The folder is looked up by id again
    /// when the answer arrives: its row may be gone by then.
    fn start_rename(self: &Rc<Self>, media_id: i64, title: String) {
        if title.trim().is_empty() {
            return;
        }
        let Some((_, obj)) = self.find_created(media_id) else {
            return;
        };
        if obj.busy() {
            return;
        }
        obj.set_busy(true);
        let folder = obj.item();
        let intro = folder.intro.clone();
        let cover = folder.cover.clone();
        let privacy = folder.privacy();
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        let title_for_req = title.clone();
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move {
                client
                    .fav_folder_edit(media_id, &title_for_req, &intro, &cover, privacy)
                    .await
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(())) => this.apply_title(media_id, title),
                Ok(Err(e)) => {
                    this.clear_created_busy(media_id);
                    this.toast(&folders_error_message(&e));
                }
                Err(e) => {
                    this.clear_created_busy(media_id);
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "fav folder edit join failed");
                }
            }
        });
    }

    fn start_delete(self: &Rc<Self>, media_id: i64) {
        let Some((_, obj)) = self.find_created(media_id) else {
            return;
        };
        if obj.busy() || obj.item().is_default() {
            return;
        }
        obj.set_busy(true);
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move { client.fav_folder_del(media_id).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(())) => this.remove_id(media_id),
                Ok(Err(e)) => {
                    this.clear_created_busy(media_id);
                    this.toast(&folders_error_message(&e));
                }
                Err(e) => {
                    this.clear_created_busy(media_id);
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "fav folder del join failed");
                }
            }
        });
    }

    /// Remove locally while the countdown leaves the server subscription intact.
    fn start_unsubscribe(self: &Rc<Self>, obj: &CollectedObject) {
        let item = obj.item().clone();
        let key = (item.kind, item.id);
        if obj.busy() || self.pending_unsubs.borrow().contains(&key) {
            return;
        }
        let Some(orig_idx) = self.find_subscription(item.kind, item.id) else {
            return;
        };
        let generation = self.subs_model.borrow().generation();
        self.remove_row(View::Subs, orig_idx);
        self.subs_model.borrow_mut().note_pending_removed();
        self.sync_count();
        self.sync_active_subscription(item.kind, item.id, false);
        if self.subs.items.n_items() == 0 {
            self.subs.show_empty(SUBS_EMPTY);
        }
        self.pending_unsubs.borrow_mut().insert(key);
        let pending = crate::toasts::PendingRemoval::new(&self.pending_unsubs, key);
        let page = Rc::downgrade(self);
        let on_undo = {
            let page = page.clone();
            let item = item.clone();
            let pending = Rc::clone(&pending);
            move || {
                pending.finish();
                if let Some(page) = page.upgrade() {
                    page.restore_unsubscribed(orig_idx, &item, generation);
                }
            }
        };
        let client = self.client.clone();
        let overlay = self.toasts.downgrade();
        let on_commit = move || {
            let task = runtime::spawn(async move {
                match key.0 {
                    CollectedKind::Folder => client.fav_folder_subscribe(key.1, false).await,
                    CollectedKind::Season => client.fav_season_subscribe(key.1, false).await,
                }
            });
            runtime::spawn_for_identity(async move {
                let message = match task.await {
                    Ok(Ok(())) => {
                        pending.finish();
                        if let Some(page) = page.upgrade()
                            && page.subs_model.borrow().generation() == generation
                        {
                            page.subs_model.borrow_mut().note_committed_removed();
                            if page.subs.items.n_items() == 0 && !page.subs_model.borrow().end() {
                                page.load_subs();
                            }
                        }
                        return;
                    }
                    Ok(Err(e)) => folders_error_message(&e),
                    Err(_) => "后台任务失败".to_owned(),
                };
                pending.finish();
                if let Some(page) = page.upgrade() {
                    page.restore_unsubscribed(orig_idx, &item, generation);
                    page.toast(&message);
                } else if let Some(overlay) = overlay.upgrade() {
                    crate::toasts::show(&overlay, &message);
                }
            });
        };
        crate::toasts::show_with_undo(&self.toasts, "已取消订阅", "撤销", on_undo, on_commit);
    }

    fn sync_active_subscription(&self, kind: CollectedKind, id: i64, subscribed: bool) {
        if kind == CollectedKind::Folder
            && let Some(active) = self.active_fav.borrow().as_ref()
            && active.media_id() == id
        {
            active.sync_external_subscription(subscribed);
        }
    }

    fn restore_unsubscribed(&self, orig_idx: u32, item: &CollectedItem, generation: u32) {
        if self.subs_model.borrow().generation() != generation
            || self.find_subscription(item.kind, item.id).is_some()
        {
            return;
        }
        self.subs.items.insert(
            orig_idx.min(self.subs.items.n_items()),
            &CollectedObject::new(item.clone()),
        );
        self.subs_model.borrow_mut().note_restored();
        self.subs.show_list();
        self.sync_count();
        self.sync_active_subscription(item.kind, item.id, true);
    }

    /// Take a listed entry out and count it out; the list then refills or
    /// shows its empty state.
    fn drop_subscription(self: &Rc<Self>, kind: CollectedKind, id: i64) {
        if kind == CollectedKind::Folder
            && let Some(active) = self.active_fav.borrow().as_ref()
            && active.media_id() == id
        {
            active.sync_external_subscription(false);
        }
        let Some(position) = self.find_subscription(kind, id) else {
            self.subs_model
                .borrow_mut()
                .note_removed_unfetched(kind, id);
            self.sync_count();
            return;
        };
        self.remove_row(View::Subs, position);
        self.subs_model.borrow_mut().note_removed();
        self.sync_count();
        if self.subs.items.n_items() == 0 {
            if self.subs_model.borrow().end() {
                self.subs.show_empty(SUBS_EMPTY);
            } else {
                self.load_subs();
            }
        }
    }

    fn prepend_folder(&self, folder: FavFolder) {
        if !self.created_model.borrow_mut().note_created(folder.id) {
            return;
        }
        self.created.items.insert(0, &FavFolderObject::new(folder));
        self.created.show_list();
        self.sync_count();
    }

    /// A new title needs a new object: a row is filled once per object.
    fn apply_title(&self, media_id: i64, title: String) {
        if let Some((position, obj)) = self.find_created(media_id) {
            let mut folder = obj.item().clone();
            folder.title = title.clone();
            let replacement = FavFolderObject::new(folder);
            replacement.set_selected(obj.selected());
            self.created.items.splice(position, 1, &[replacement]);
        }
        if let Some(active) = self.active_fav.borrow().as_ref()
            && active.media_id() == media_id
        {
            active.sync_external_title(&title);
        }
    }

    /// Mirror an edit made inside the embedded right-hand `FavContentView` back
    /// onto the created-folders list store (preserving selection).
    fn apply_folder_edit(&self, media_id: i64, title: String, intro: String, privacy: i64) {
        if let Some((position, obj)) = self.find_created(media_id) {
            let mut folder = obj.item().clone();
            folder.title = title;
            folder.intro = intro;
            folder.attr = (folder.attr & !1) | privacy;
            let replacement = FavFolderObject::new(folder);
            replacement.set_selected(obj.selected());
            self.created.items.splice(position, 1, &[replacement]);
        }
    }

    fn clear_created_busy(&self, media_id: i64) {
        if let Some((_, obj)) = self.find_created(media_id) {
            obj.set_busy(false);
        }
    }

    fn find_created(&self, media_id: i64) -> Option<(u32, FavFolderObject)> {
        let items = &self.created.items;
        (0..items.n_items()).find_map(|position| {
            let obj = items.item(position).and_downcast::<FavFolderObject>()?;
            (obj.item().id == media_id).then_some((position, obj))
        })
    }

    fn find_subscription(&self, kind: CollectedKind, id: i64) -> Option<u32> {
        let items = &self.subs.items;
        (0..items.n_items()).find(|&position| {
            items
                .item(position)
                .and_downcast::<CollectedObject>()
                .is_some_and(|obj| obj.item().kind == kind && obj.item().id == id)
        })
    }

    fn remove_row(&self, view: View, position: u32) {
        let pane = self.pane(view);
        if pane.items.n_items() == 1 {
            // The list is about to give way to the status page.
            self.park_focus(pane);
        }
        pane.items.remove(position);
    }

    /// Drop the row after a local delete or after the contents page
    /// deleted this folder, and count the folder out either way (it may
    /// sit on a page that has not loaded yet). When the deleted folder is
    /// currently open in split view, switch to a neighbouring valid folder
    /// or fall back to the overview list.
    pub fn remove_id(self: &Rc<Self>, media_id: i64) {
        let removed_pos = self.find_created(media_id).map(|(pos, _)| pos);
        if let Some(position) = removed_pos {
            self.remove_row(View::Created, position);
        }
        self.created_model.borrow_mut().note_removed(media_id);
        self.sync_count();
        if self.active_media_id.get() == Some(media_id) {
            let next = {
                let n = self.created.items.n_items();
                if n == 0 {
                    None
                } else {
                    let start = removed_pos.unwrap_or(0).min(n - 1);
                    let candidates = (start..n).chain((0..start).rev());
                    candidates.into_iter().find_map(|i| {
                        let obj = self
                            .created
                            .items
                            .item(i)
                            .and_downcast::<FavFolderObject>()?;
                        let f = obj.item();
                        (f.id > 0).then(|| (f.id, f.title.clone()))
                    })
                }
            };
            match next {
                Some((next_id, next_title)) => self.select_folder(next_id, next_title),
                None => self.return_to_overview(),
            }
        }
        if self.created.items.n_items() == 0 {
            self.refill_created();
        }
    }

    /// The created list has no rows left: ask for the next page, or show
    /// the empty state when there is none (`begin_load` may only find out
    /// now, from the total, that the list has ended).
    fn refill_created(self: &Rc<Self>) {
        if !self.created_model.borrow().end() {
            self.load_created();
        }
        if self.created_model.borrow().end() {
            self.created.show_empty(CREATED_EMPTY);
        }
    }
}

pub(crate) fn folders_error_message(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::CsrfInvalid { .. } => "登录已过期，请重新登录".to_owned(),
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        bili_api::Error::NotLoggedIn => "请先登录".to_owned(),
        e => e.to_string(),
    }
}

/// The object a recycled row shows right now. Row controls ask when they
/// are clicked: a row outlives the object it was first bound to.
fn current_item<T: IsA<glib::Object>>(list_item: &glib::WeakRef<gtk4::ListItem>) -> Option<T> {
    list_item.upgrade()?.item().and_downcast()
}

/// Run `apply` on the row whenever the object it shows flips [`BUSY`] (and
/// when it gets another object). `bind` cannot do this: it runs once per
/// object. The watch holds `list_item` weakly and ends with it.
fn watch_busy<T: IsA<glib::Object>>(
    list_item: &gtk4::ListItem,
    apply: impl Fn(&FavFolderRow, &T) + 'static,
) {
    let weak = list_item.downgrade();
    gtk4::ListItem::this_expression("item")
        .chain_property::<T>(BUSY)
        .watch(Some(list_item), move || {
            let Some(list_item) = weak.upgrade() else {
                return;
            };
            let row = list_item.child().and_downcast::<FavFolderRow>();
            let obj = list_item.item().and_downcast::<T>();
            if let (Some(row), Some(obj)) = (row, obj) {
                apply(&row, &obj);
            }
        });
}

fn watch_selected<T: IsA<glib::Object>>(
    list_item: &gtk4::ListItem,
    apply: impl Fn(&FavFolderRow, &T) + 'static,
) {
    let weak = list_item.downgrade();
    gtk4::ListItem::this_expression("item")
        .chain_property::<T>(SELECTED)
        .watch(Some(list_item), move || {
            let Some(list_item) = weak.upgrade() else {
                return;
            };
            let row = list_item.child().and_downcast::<FavFolderRow>();
            let obj = list_item.item().and_downcast::<T>();
            if let (Some(row), Some(obj)) = (row, obj) {
                apply(&row, &obj);
            }
        });
}

/// The single virtualized `ListView` both views share: single-click
/// activation, unified morphable row styling, and rows reset when recycled.
fn folder_list(items: &gio::ListStore, factory: gtk4::SignalListItemFactory) -> gtk4::ListView {
    factory.connect_unbind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        if let Some(row) = list_item.child().and_downcast::<FavFolderRow>() {
            if let Some(menu) = row.custom_tail().and_downcast::<gtk4::MenuButton>() {
                menu.popdown();
            }
            row.unbind();
        }
    });
    let selection = gtk4::NoSelection::new(Some(items.clone()));
    let list_view = gtk4::ListView::new(Some(selection), Some(factory));
    list_view.set_single_click_activate(true);
    list_view.set_hexpand(true);
    list_view.set_vexpand(true);
    list_view.add_css_class(theme::FAV_SIDEBAR_LIST);
    list_view
}

/// Created folders: rows with an overflow menu (重命名 / 删除) as their
/// trailing control. The menu is built once per recycled row and looks up
/// the folder it acts on when an entry is clicked.
fn build_created_list(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    handlers: &Rc<RefCell<Handlers>>,
    morph: &Rc<MorphState>,
) -> gtk4::ListView {
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup({
        let handlers = Rc::clone(handlers);
        let morph = Rc::clone(morph);
        move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let row = FavFolderRow::new();
            row.set_compact(morph.compact.get());
            {
                let mut rows = morph.rows.borrow_mut();
                rows.retain(|w| w.upgrade().is_some());
                rows.push(row.downgrade());
            }
            let menu = folder_row_menu();
            row.set_custom_tail(Some(menu.button.upcast_ref()));
            let connect = |action: &gio::SimpleAction, pick: fn(&Handlers) -> Option<OnFolder>| {
                let list_item = list_item.downgrade();
                let handlers = Rc::clone(&handlers);
                action.connect_activate(move |_, _| {
                    let handler = pick(&handlers.borrow());
                    let obj = current_item::<FavFolderObject>(&list_item);
                    if let (Some(handler), Some(obj)) = (handler, obj) {
                        handler(&obj);
                    }
                });
            };
            connect(&menu.rename, |handlers| handlers.on_rename.clone());
            connect(&menu.delete, |handlers| handlers.on_delete.clone());
            let delete_action = menu.delete.clone();
            watch_busy::<FavFolderObject>(list_item, move |row, obj| {
                sync_folder_menu(row, obj, &delete_action);
            });
            watch_selected::<FavFolderObject>(list_item, |row, obj| {
                row.set_selected(obj.selected());
            });
            list_item.set_child(Some(&row));
        }
    });
    {
        let cache = Rc::clone(cache);
        let morph = Rc::clone(morph);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let row = list_item.child().and_downcast::<FavFolderRow>();
            let obj = list_item.item().and_downcast::<FavFolderObject>();
            if let (Some(row), Some(obj)) = (row, obj) {
                let (now, utc_offset) = local_now();
                row.bind_folder(&obj, &cache, now, utc_offset);
                row.set_compact(morph.compact.get());
            }
        });
    }
    folder_list(items, factory)
}

/// Subscriptions: the row's built-in trailing button unsubscribes the
/// entry the row shows when it is clicked.
fn build_subs_list(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    handlers: &Rc<RefCell<Handlers>>,
    morph: &Rc<MorphState>,
) -> gtk4::ListView {
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup({
        let handlers = Rc::clone(handlers);
        let morph = Rc::clone(morph);
        move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let row = FavFolderRow::new();
            row.set_compact(morph.compact.get());
            {
                let mut rows = morph.rows.borrow_mut();
                rows.retain(|w| w.upgrade().is_some());
                rows.push(row.downgrade());
            }
            {
                let list_item = list_item.downgrade();
                let handlers = Rc::clone(&handlers);
                row.connect_action_clicked(move |_| {
                    let handler = handlers.borrow().on_unsubscribe.clone();
                    let obj = current_item::<CollectedObject>(&list_item);
                    if let (Some(handler), Some(obj)) = (handler, obj) {
                        handler(&obj);
                    }
                });
            }
            watch_busy::<CollectedObject>(list_item, |row, obj| row.set_action_busy(obj.busy()));
            watch_selected::<CollectedObject>(list_item, |row, obj| {
                row.set_selected(obj.selected());
            });
            list_item.set_child(Some(&row));
        }
    });
    {
        let cache = Rc::clone(cache);
        let morph = Rc::clone(morph);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let row = list_item.child().and_downcast::<FavFolderRow>();
            let obj = list_item.item().and_downcast::<CollectedObject>();
            if let (Some(row), Some(obj)) = (row, obj) {
                let (now, utc_offset) = local_now();
                row.bind_collected(&obj, &cache, now, utc_offset);
                row.set_compact(morph.compact.get());
            }
        });
    }
    folder_list(items, factory)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(id: i64) -> FavFolder {
        FavFolder {
            id,
            title: id.to_string(),
            intro: String::new(),
            cover: String::new(),
            media_count: 0,
            attr: 2,
            mtime: 0,
        }
    }

    fn page(count: i64, ids: &[i64]) -> FavFolderPage {
        FavFolderPage {
            folders: ids.iter().copied().map(folder).collect(),
            count,
        }
    }

    const FOLDER: CollectedKind = CollectedKind::Folder;
    const SEASON: CollectedKind = CollectedKind::Season;

    fn sub(kind: CollectedKind, id: i64) -> CollectedItem {
        CollectedItem {
            kind,
            id,
            title: format!("订阅 {id}"),
            cover: String::new(),
            intro: String::new(),
            upper_mid: 1000,
            upper_name: "测试UP".into(),
            upper_face: String::new(),
            media_count: 8,
            mtime: 1_700_000_000,
            invalid: false,
        }
    }

    fn subs(count: i64, has_more: bool, keys: &[(CollectedKind, i64)]) -> CollectedPage {
        CollectedPage {
            items: keys.iter().map(|&(kind, id)| sub(kind, id)).collect(),
            count,
            has_more,
        }
    }

    fn keys(items: &[CollectedItem]) -> Vec<(CollectedKind, i64)> {
        items.iter().map(|item| (item.kind, item.id)).collect()
    }

    #[test]
    fn begin_load_pages_and_blocks_in_flight() {
        let mut m = FavFoldersModel::new();
        let t1 = m.begin_load().expect("idle");
        assert_eq!(t1.page, 1);
        assert!(m.begin_load().is_none(), "second begin must merge");
        m.loaded(t1, page(41, &[1])).expect("fresh generation");
        let t2 = m.begin_load().expect("idle");
        assert_eq!(t2.page, 2);
    }

    #[test]
    fn loaded_dedups_ids_across_pages() {
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(41, &[1, 2, 1])).expect("fresh");
        assert_eq!(fresh.iter().map(|f| f.id).collect::<Vec<_>>(), [1, 2]);
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(41, &[2, 3])).expect("fresh");
        assert_eq!(fresh.iter().map(|f| f.id).collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn zero_id_rows_are_kept() {
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(2, &[0, 0])).expect("fresh");
        assert_eq!(fresh.len(), 2, "id 0 is not a dedup key");
    }

    #[test]
    fn total_ends_the_list_and_blocks_requests_past_it() {
        // total=41, ps=20: pages 1..=3 exist; after page 3 nothing follows.
        let mut m = FavFoldersModel::new();
        for p in 1..=2 {
            let t = m.begin_load().expect("page exists");
            assert_eq!(t.page, p);
            m.loaded(t, page(41, &[i64::from(p)])).expect("fresh");
            assert!(!m.end(), "page {p} is not the last");
            assert!(m.can_autofill());
        }
        let t = m.begin_load().expect("page 3 exists");
        assert_eq!(t.page, 3);
        m.loaded(t, page(41, &[3])).expect("fresh");
        assert!(m.end(), "3*20 >= 41: last page reached");
        assert!(!m.can_autofill());
        assert!(
            m.begin_load().is_none(),
            "total says nothing exists past the last page"
        );
    }

    #[test]
    fn zero_total_ends_after_first_page() {
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("first page always loads");
        let fresh = m.loaded(t, page(0, &[])).expect("fresh");
        assert!(fresh.is_empty());
        assert!(m.end(), "total 0: nothing to load");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn exact_multiple_total_ends_on_last_page() {
        // total=40, ps=20: page 2 is the last (2*20 >= 40).
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(40, &[1])).expect("fresh");
        assert!(!m.end());
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(40, &[2])).expect("fresh");
        assert!(m.end());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn empty_page_ends_even_if_total_says_more() {
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(100, &[])).expect("fresh");
        assert!(m.end(), "empty list is the end");
        assert!(
            m.begin_load().is_none(),
            "must not probe past an empty page"
        );
    }

    #[test]
    fn three_duplicate_batches_end() {
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(i64::MAX, &[1])).expect("fresh");
        for i in 2..=3 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, page(i64::MAX, &[1])).expect("fresh");
            assert!(m.can_autofill(), "chain continues before three empties {i}");
        }
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(i64::MAX, &[1])).expect("fresh");
        assert!(m.end(), "third duplicate batch ends");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn failed_allows_retry_of_same_page() {
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        let t = m.begin_load().expect("idle after failure");
        assert_eq!(t.page, 1, "failed page is retried");
        m.loaded(t, page(20, &[1])).expect("fresh");
    }

    #[test]
    fn restart_after_empty_loads_page_one() {
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(0, &[])).expect("fresh");
        assert!(m.end());
        assert!(m.begin_load().is_none());
        m.restart();
        let t = m.begin_load().expect("retry after empty");
        assert_eq!(t.page, 1);
        assert!(!m.end());
    }

    #[test]
    fn restart_drops_stale_in_flight_answer() {
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(40, &[1])).expect("fresh");
        let stale = m.begin_load().expect("idle");
        m.restart();
        assert!(m.loaded(stale, page(40, &[99])).is_none(), "stale dropped");
        assert!(!m.failed(stale));
        let t = m.begin_load().expect("idle after restart");
        assert_eq!(t.page, 1);
        let again = m.loaded(t, page(40, &[1])).expect("fresh");
        assert_eq!(again.len(), 1, "seen was cleared by restart");
    }

    #[test]
    fn autofill_blocked_while_loading() {
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        assert!(!m.can_autofill());
        m.loaded(t, page(40, &[1])).expect("fresh");
        assert!(m.can_autofill());
    }

    #[test]
    fn note_created_dedups_later_pages() {
        let mut m = FavFoldersModel::new();
        assert!(m.note_created(99));
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(2, &[99, 1])).expect("fresh");
        assert_eq!(fresh.iter().map(|f| f.id).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn note_created_skips_a_folder_a_page_already_listed() {
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(2, &[99, 1])).expect("fresh");
        assert!(!m.note_created(99), "already a row");
        assert_eq!(m.count(), Some(2), "and already in the server's count");
        assert!(m.note_created(100));
        assert_eq!(m.count(), Some(3));
        assert!(m.note_created(0), "a folder without an id is not keyed");
        assert_eq!(m.count(), Some(4));
    }

    #[test]
    fn count_is_the_first_total_moved_by_local_creates_and_deletes() {
        let mut m = FavFoldersModel::new();
        assert_eq!(m.count(), None, "unknown before the first page");
        assert!(m.note_created(7));
        m.note_removed(8);
        assert_eq!(m.count(), None, "nothing to move yet");

        let t = m.begin_load().expect("idle");
        m.loaded(t, page(41, &[1, 2])).expect("fresh");
        assert_eq!(m.count(), Some(41));
        assert!(m.note_created(50));
        assert_eq!(m.count(), Some(42));
        m.note_removed(1);
        m.note_removed(2);
        assert_eq!(m.count(), Some(40));

        // A later page pages on with its own total; the counter keeps the
        // local view.
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(39, &[3])).expect("fresh");
        assert_eq!(m.count(), Some(40));

        m.restart();
        assert_eq!(m.count(), None, "a reload starts from the server again");
    }

    #[test]
    fn count_never_drops_below_zero() {
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(1, &[1])).expect("fresh");
        m.note_removed(1);
        m.note_removed(2);
        assert_eq!(m.count(), Some(0));

        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(-3, &[])).expect("fresh");
        assert_eq!(m.count(), Some(0), "a negative server total shows as 0");
    }

    #[test]
    fn note_removed_keeps_a_lagging_page_from_resurrecting_the_row() {
        let mut m = FavFoldersModel::new();
        let t = m.begin_load().expect("idle");
        // Deleted on the contents page while the first page is in flight.
        m.note_removed(5);
        let fresh = m.loaded(t, page(3, &[5, 6])).expect("fresh");
        assert_eq!(fresh.iter().map(|f| f.id).collect::<Vec<_>>(), [6]);
    }

    #[test]
    fn collected_begin_load_pages_and_blocks_in_flight() {
        let mut m = CollectedModel::new();
        let t1 = m.begin_load().expect("idle");
        assert_eq!((t1.generation, t1.page), (0, 1));
        assert!(m.begin_load().is_none(), "one request at a time");
        assert!(!m.can_autofill(), "nor an autofill while it is in flight");
        m.loaded(t1, subs(40, true, &[(FOLDER, 1)])).expect("fresh");
        assert!(m.can_autofill());
        let t2 = m.begin_load().expect("idle");
        assert_eq!(t2.page, 2);
    }

    #[test]
    fn collected_dedups_on_kind_and_id_across_pages() {
        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(
                t,
                subs(
                    40,
                    true,
                    &[(FOLDER, 5), (SEASON, 5), (FOLDER, 5), (SEASON, 6)],
                ),
            )
            .expect("fresh");
        assert_eq!(
            keys(&fresh),
            [(FOLDER, 5), (SEASON, 5), (SEASON, 6)],
            "a folder and a season may share an id"
        );
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(t, subs(40, true, &[(SEASON, 6), (FOLDER, 6), (SEASON, 5)]))
            .expect("fresh");
        assert_eq!(keys(&fresh), [(FOLDER, 6)]);
    }

    #[test]
    fn collected_ends_when_the_page_has_no_next() {
        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        // The count claims far more; only `has_more` decides.
        let fresh = m
            .loaded(t, subs(999, false, &[(FOLDER, 1)]))
            .expect("fresh");
        assert_eq!(fresh.len(), 1);
        assert!(m.end());
        assert!(!m.can_autofill());
        assert!(
            m.begin_load().is_none(),
            "nothing is requested past the end"
        );
    }

    #[test]
    fn collected_page_without_entries_is_not_the_end_while_has_more() {
        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        // Every entry of this page was dropped by the API layer.
        let fresh = m.loaded(t, subs(40, true, &[])).expect("fresh");
        assert!(fresh.is_empty());
        assert!(!m.end(), "an empty page with a next one is not the end");
        assert!(m.can_autofill());
        let t = m.begin_load().expect("paging goes on");
        assert_eq!(t.page, 2);
        let fresh = m.loaded(t, subs(40, false, &[(SEASON, 9)])).expect("fresh");
        assert_eq!(keys(&fresh), [(SEASON, 9)]);
        assert!(m.end());
    }

    #[test]
    fn collected_caps_consecutive_pages_without_new_entries() {
        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, subs(i64::MAX, true, &[(FOLDER, 1)]))
            .expect("fresh");

        // Two pages without anything new, then a new entry: the streak
        // starts over.
        for _ in 0..2 {
            let t = m.begin_load().expect("idle");
            let fresh = m
                .loaded(t, subs(i64::MAX, true, &[(FOLDER, 1)]))
                .expect("fresh");
            assert!(fresh.is_empty());
            assert!(!m.end());
        }
        let t = m.begin_load().expect("idle");
        m.loaded(t, subs(i64::MAX, true, &[(FOLDER, 2)]))
            .expect("fresh");
        assert!(!m.end());

        // Three in a row end the list even though the server claims more.
        for streak in 1..=MAX_EMPTY_BATCHES {
            assert!(!m.end(), "still paging before page {streak} of the streak");
            let t = m.begin_load().expect("idle");
            let page = if streak % 2 == 0 {
                subs(i64::MAX, true, &[])
            } else {
                subs(i64::MAX, true, &[(FOLDER, 2)])
            };
            assert!(m.loaded(t, page).expect("fresh").is_empty());
        }
        assert!(m.end(), "the third page in a row without a new entry ends");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn collected_failed_allows_retry_of_same_page() {
        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        assert!(m.can_autofill());
        assert_eq!(m.count(), None);
        let t = m.begin_load().expect("idle after failure");
        assert_eq!(t.page, 1, "the failed page is retried");
        m.loaded(t, subs(1, false, &[(FOLDER, 1)])).expect("fresh");
        assert_eq!(m.count(), Some(1));
    }

    #[test]
    fn collected_restart_drops_stale_in_flight_answer() {
        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, subs(40, true, &[(FOLDER, 1)])).expect("fresh");
        let stale = m.begin_load().expect("idle");
        m.restart();
        assert_eq!(m.count(), None);
        assert!(
            m.loaded(stale, subs(40, false, &[(FOLDER, 99)])).is_none(),
            "a stale answer is dropped"
        );
        assert!(!m.failed(stale), "and so is a stale failure");
        assert!(!m.end(), "the stale answer did not end the new list");
        let t = m.begin_load().expect("idle after restart");
        assert_eq!((t.generation, t.page), (1, 1));
        let again = m.loaded(t, subs(40, true, &[(FOLDER, 1)])).expect("fresh");
        assert_eq!(again.len(), 1, "seen was cleared by restart");
    }

    #[test]
    fn collected_unfetched_removal_lowers_the_count_only() {
        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, subs(40, true, &[(FOLDER, 1), (SEASON, 2)]))
            .expect("fresh");
        // Unsubscribed elsewhere, not listed yet; a listed one is a no-op.
        m.note_removed_unfetched(SEASON, 30);
        m.note_removed_unfetched(FOLDER, 1);
        assert_eq!(m.count(), Some(39));
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 2, "the unread part did not move");
        let fresh = m
            .loaded(t, subs(40, false, &[(SEASON, 30), (FOLDER, 31)]))
            .expect("fresh");
        assert_eq!(
            fresh.iter().map(|i| i.id).collect::<Vec<_>>(),
            [31],
            "a lagging page cannot list it"
        );
        // After the end it was never listed: nothing changes.
        m.note_removed_unfetched(FOLDER, 77);
        assert_eq!(m.count(), Some(39));
    }

    #[test]
    fn collected_count_is_the_first_page_count_lowered_by_removals() {
        let mut m = CollectedModel::new();
        assert_eq!(m.count(), None, "unknown before the first page");
        m.note_removed();
        assert_eq!(m.count(), None);

        let t = m.begin_load().expect("idle");
        m.loaded(t, subs(37, true, &[(FOLDER, 1), (SEASON, 2)]))
            .expect("fresh");
        assert_eq!(m.count(), Some(37), "folders plus seasons");
        m.note_removed();
        assert_eq!(m.count(), Some(36));

        // A later page reports the server's newer count; the counter keeps
        // counting down from the first one.
        let t = m.begin_load().expect("idle");
        m.loaded(t, subs(36, false, &[(FOLDER, 3)])).expect("fresh");
        assert_eq!(m.count(), Some(36));

        // The removed entry stays known: a lagging page cannot list it again.
        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, subs(1, true, &[(FOLDER, 1)])).expect("fresh");
        m.note_removed();
        m.note_removed();
        assert_eq!(m.count(), Some(0), "never below 0");
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, subs(1, false, &[(FOLDER, 1)])).expect("fresh");
        assert!(fresh.is_empty());

        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, subs(-5, false, &[])).expect("fresh");
        assert_eq!(m.count(), Some(0), "a negative server count shows as 0");
    }

    /// A full page of folders `first..first + 20`.
    fn full_page(first: i64, has_more: bool) -> CollectedPage {
        let keys: Vec<_> = (first..first + i64::from(COLLECTED_PS))
            .map(|id| (FOLDER, id))
            .collect();
        subs(100, has_more, &keys)
    }

    #[test]
    fn collected_unsubscribing_pulls_paging_back_so_nothing_is_skipped() {
        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        assert_eq!(m.loaded(t, full_page(1, true)).expect("fresh").len(), 20);

        // One of the 20 listed entries is gone: the server's entry 21 now
        // sits in the last slot of page 1, so page 1 is read again.
        m.note_removed();
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 1, "page 2 would skip the entry that moved up");
        let fresh = m.loaded(t, full_page(2, true)).expect("fresh");
        assert_eq!(keys(&fresh), [(FOLDER, 21)], "the rest were already listed");
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 2, "paging goes on from there");
        m.loaded(t, full_page(22, true)).expect("fresh");

        // Three more gone after two pages: 40 - 3 = 37, still on page 2.
        for _ in 0..3 {
            m.note_removed();
        }
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 2);
        m.loaded(t, full_page(25, true)).expect("fresh");
        assert_eq!(m.begin_load().expect("idle").page, 3);
    }

    #[test]
    fn collected_emptied_list_reads_from_the_first_page_again() {
        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, full_page(1, true)).expect("fresh");
        for _ in 0..25 {
            m.note_removed();
        }
        assert_eq!(m.count(), Some(75));
        let t = m.begin_load().expect("more pages remain");
        assert_eq!(t.page, 1, "what was page 2 is page 1 now");
        let fresh = m.loaded(t, full_page(21, false)).expect("fresh");
        assert_eq!(fresh.len(), 20);
        assert!(m.end());
    }

    #[test]
    fn collected_removal_during_a_request_reads_that_stretch_again() {
        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, full_page(1, true)).expect("fresh");
        let in_flight = m.begin_load().expect("idle");
        assert_eq!(in_flight.page, 2);
        // Unsubscribed while page 2 is on its way: its answer may have
        // been cut before or after the list moved up.
        m.note_removed();
        assert_eq!(
            m.loaded(in_flight, full_page(22, true))
                .expect("fresh")
                .len(),
            20
        );
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 1, "entry 21 may sit in page 1's last slot now");
        let fresh = m.loaded(t, full_page(2, true)).expect("fresh");
        assert_eq!(keys(&fresh), [(FOLDER, 21)]);
        // Page 2 again holds nothing new; then paging is back in step.
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 2);
        assert!(m.loaded(t, full_page(22, true)).expect("fresh").is_empty());
        assert!(!m.end());
        assert_eq!(m.begin_load().expect("idle").page, 3);

        // A failed request keeps the shift too.
        let mut m = CollectedModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, full_page(1, true)).expect("fresh");
        let in_flight = m.begin_load().expect("idle");
        m.note_removed();
        assert!(m.failed(in_flight));
        assert_eq!(m.begin_load().expect("idle").page, 1);
    }

    /// Run the main loop for `ms` of real time, so frames, idles and
    /// answers from the runtime thread all get their turn.
    fn settle(ms: u64) {
        let ctx = glib::MainContext::default();
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        while std::time::Instant::now() < until {
            while ctx.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Diagnostics only: the window as rendered, when `BILINUX_DIAG_DIR`
    /// is set.
    fn save_png(win: &gtk4::Window, name: &str) {
        let Some(dir) = std::env::var_os("BILINUX_DIAG_DIR") else {
            return;
        };
        let paintable = gtk4::WidgetPaintable::new(Some(win));
        let snap = gtk4::Snapshot::new();
        paintable.snapshot(&snap, f64::from(win.width()), f64::from(win.height()));
        let node = snap.to_node().expect("render node");
        let texture = win
            .renderer()
            .expect("renderer")
            .render_texture(&node, None);
        let path = std::path::Path::new(&dir).join(name);
        texture.save_to_png(&path).expect("png");
        eprintln!("wrote {}", path.display());
    }

    /// The rows a list has built, top to bottom.
    fn rows(list: &gtk4::ListView) -> Vec<FavFolderRow> {
        let mut out = Vec::new();
        let mut child = list.first_child();
        while let Some(item) = child {
            if let Some(row) = item.first_child().and_downcast::<FavFolderRow>() {
                out.push(row);
            }
            child = item.next_sibling();
        }
        out
    }

    /// The outer height shared by the rows laid out in the viewport (rows
    /// outside it have no allocation yet). Whatever a row carries (lock,
    /// second caption line, type badge, menu or icon button), it must not
    /// change the row's height.
    fn uniform_row_height(list: &gtk4::ListView) -> f32 {
        let heights: Vec<f32> = rows(list)
            .iter()
            .filter(|row| row.height() > 0)
            .map(|row| row.compute_bounds(list).expect("row bounds").height())
            .collect();
        assert!(heights.len() >= 4, "rows in the viewport: {heights:?}");
        assert!(
            heights.iter().all(|&height| height == heights[0]),
            "{heights:?}"
        );
        heights[0]
    }

    fn row_title(row: &FavFolderRow) -> String {
        row.test_parts().0.label().to_string()
    }

    fn row_titled(list: &gtk4::ListView, title: &str) -> FavFolderRow {
        rows(list)
            .into_iter()
            .find(|row| row_title(row) == title)
            .unwrap_or_else(|| panic!("no row titled {title}"))
    }

    fn row_menu(row: &FavFolderRow) -> gtk4::MenuButton {
        row.custom_tail()
            .and_downcast::<gtk4::MenuButton>()
            .expect("overflow menu")
    }

    /// Native two-section `MenuModel` of a created-folder row: 「重命名」 / 「删除」.
    fn assert_folder_menu_sections(menu: &gtk4::MenuButton) {
        assert!(
            !menu.must_always_show_arrow(),
            "overflow menu must not show dropdown arrow"
        );
        assert!(
            menu.popover().is_some_and(|p| !p.has_arrow()),
            "overflow menu popover must disable speech-bubble arrow"
        );
        let model = menu.menu_model().expect("folder menu model");
        assert_eq!(model.n_items(), 2, "rename section + delete section");
        let rename_section = model
            .item_link(0, gio::MENU_LINK_SECTION)
            .expect("rename section");
        assert_eq!(rename_section.n_items(), 1);
        assert_eq!(
            rename_section
                .item_attribute_value(0, gio::MENU_ATTRIBUTE_LABEL, None)
                .and_then(|v| v.get::<String>())
                .as_deref(),
            Some("重命名")
        );
        let delete_section = model
            .item_link(1, gio::MENU_LINK_SECTION)
            .expect("delete section");
        assert_eq!(delete_section.n_items(), 1);
        assert_eq!(
            delete_section
                .item_attribute_value(0, gio::MENU_ATTRIBUTE_LABEL, None)
                .and_then(|v| v.get::<String>())
                .as_deref(),
            Some("删除")
        );
        assert_eq!(
            delete_section
                .item_attribute_value(0, "hidden-when", None)
                .and_then(|v| v.get::<String>())
                .as_deref(),
            Some("action-disabled")
        );
    }

    fn find_entry_row(widget: &gtk4::Widget) -> Option<adw::EntryRow> {
        if let Some(row) = widget.downcast_ref::<adw::EntryRow>() {
            return Some(row.clone());
        }
        let mut child = widget.first_child();
        while let Some(node) = child {
            if let Some(found) = find_entry_row(&node) {
                return Some(found);
            }
            child = node.next_sibling();
        }
        None
    }

    fn window_focus(win: &gtk4::Window) -> Option<gtk4::Widget> {
        GtkWindowExt::focus(win)
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn fav_folders_page_widget_checks() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};

        // GLib takes one log writer per process; Xvfb checks run one per
        // process.
        let criticals = Arc::new(AtomicU32::new(0));
        {
            let criticals = Arc::clone(&criticals);
            glib::log_set_writer_func(move |level, fields| {
                if level == glib::LogLevel::Critical {
                    criticals.fetch_add(1, Ordering::Relaxed);
                }
                glib::log_writer_default(level, fields)
            });
        }
        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();
        crate::pages::home::install_css();

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        // up_mid 0: bili-api refuses both list calls before building a
        // request, so the check stays offline.
        let page = FavFoldersPage::new_offline(client, cache, adw::ToastOverlay::new(), 0);

        // 1. Both views: ScrolledWindow > ListView directly (External h-policy).
        for pane in [&page.created, &page.subs] {
            let scrolled = pane.list_view.parent().expect("scrolled parent");
            assert!(
                scrolled.is::<gtk4::ScrolledWindow>(),
                "ListView must be the direct child of ScrolledWindow"
            );
            assert!(pane.list_view.is_single_click_activate());
            assert!(pane.list_view.has_css_class(theme::FAV_SIDEBAR_LIST));
        }
        assert_eq!(page.views.visible_child_name().as_deref(), Some("created"));
        assert!(page.add_btn.is_visible());
        assert!(!page.count_label.is_visible(), "no count before a page");

        let opened_favs: Rc<RefCell<Vec<(i64, String)>>> = Rc::default();
        let opened_seasons: Rc<RefCell<Vec<(i64, i64, String)>>> = Rc::default();
        {
            let opened = Rc::clone(&opened_favs);
            page.connect_open_fav(Rc::new(move |id, title| {
                opened.borrow_mut().push((id, title));
            }));
            let opened = Rc::clone(&opened_seasons);
            page.connect_open_collection(Rc::new(move |collection, owner, _face| {
                opened
                    .borrow_mut()
                    .push((collection.id, collection.mid, owner));
            }));
        }
        // Stand-ins for the write flows: they would only be refused (no
        // login), but the check wants to see which object a control hands
        // over.
        let renamed: Rc<RefCell<Vec<String>>> = Rc::default();
        let deleted: Rc<RefCell<Vec<String>>> = Rc::default();
        let unsubscribed: Rc<RefCell<Vec<(CollectedKind, i64)>>> = Rc::default();
        {
            let mut handlers = page.handlers.borrow_mut();
            let renamed = Rc::clone(&renamed);
            handlers.on_rename = Some(Rc::new(move |obj| {
                renamed.borrow_mut().push(obj.item().title.clone());
            }));
            let deleted = Rc::clone(&deleted);
            handlers.on_delete = Some(Rc::new(move |obj| {
                deleted.borrow_mut().push(obj.item().title.clone());
            }));
            let unsubscribed = Rc::clone(&unsubscribed);
            handlers.on_unsubscribe = Some(Rc::new(move |obj| {
                unsubscribed
                    .borrow_mut()
                    .push((obj.item().kind, obj.item().id));
            }));
        }

        // 2. Created view: 300 folders in fifteen pages. More than the
        // 200 rows a `ListView` keeps around its anchor, so the count of
        // built rows shows whether the list is virtualized.
        let created_folder = |id: i64| FavFolder {
            id,
            title: format!("夹 {id}"),
            intro: String::new(),
            cover: String::new(),
            media_count: id,
            // 1: the default folder (public). 2: private. Others: public.
            attr: match id {
                1 => 0,
                2 => 3,
                _ => 2,
            },
            mtime: if id == 3 { 0 } else { 1_700_000_000 },
        };
        let win = gtk4::Window::builder()
            .default_width(960)
            .default_height(700)
            .child(page.nav_page())
            .build();
        for first in (1..=281).step_by(20) {
            let ticket = page.created_model.borrow_mut().begin_load().expect("page");
            page.on_created_loaded(
                ticket,
                FavFolderPage {
                    folders: (first..first + 20).map(created_folder).collect(),
                    count: 300,
                },
            );
        }
        assert_eq!(page.created.items.n_items(), 300);
        assert!(page.created_model.borrow().end());
        win.present();
        settle(300);
        assert_eq!(
            page.created.stack.visible_child_name().as_deref(),
            Some("list")
        );
        assert_eq!(page.count_label.label(), "300 个");
        assert!(page.count_label.is_visible());
        let built = rows(&page.created.list_view).len();
        assert!(
            (1..300).contains(&built),
            "a virtualized list does not build a row per folder: {built} of 300"
        );

        // The hidden view asked for nothing: its status page was never
        // touched and its model never left page 1.
        assert!(!page.subs_opened.get());
        assert_eq!(page.subs.status.title(), "加载中");
        assert!(!page.subs.spinner.is_spinning());
        assert_eq!(page.subs_model.borrow().unfetched, 0);
        assert!(!page.subs_model.borrow().loading);

        let row_height = uniform_row_height(&page.created.list_view);
        let default_row = row_titled(&page.created.list_view, "夹 1");
        let captions = default_row.test_captions();
        assert!(captions.sub1_line.is_visible());
        assert_eq!(captions.sub1.label(), "1 个内容 · 公开");
        assert!(!captions.sub1_icon.is_visible(), "public: no lock");
        assert_eq!(captions.sub2.label(), "默认收藏夹");
        assert!(!captions.type_badge.is_visible());
        assert!(!default_row.test_parts().2.is_visible(), "menu replaces it");
        let default_menu = row_menu(&default_row);
        assert!(default_menu.is_visible() && default_menu.is_sensitive());
        assert!(default_menu.has_css_class(theme::FAV_SIDEBAR_ACTION));
        assert_folder_menu_sections(&default_menu);
        // Default folder cannot be deleted: `folder.delete` stays disabled.
        let _ = default_menu.activate_action("folder.delete", None);
        settle(20);
        assert!(
            deleted.borrow().is_empty(),
            "the default folder cannot be deleted"
        );

        let private_row = row_titled(&page.created.list_view, "夹 2");
        let captions = private_row.test_captions();
        assert_eq!(captions.sub1.label(), "2 个内容 · 私密");
        assert!(captions.sub1_icon.is_visible(), "private: lock");
        assert_eq!(
            captions.sub1_icon.icon_name().as_deref(),
            Some(crate::icons::LOCK)
        );
        assert!(captions.sub2.label().starts_with("更新于 "));
        let private_menu = row_menu(&private_row);
        assert_folder_menu_sections(&private_menu);

        let no_mtime_row = row_titled(&page.created.list_view, "夹 3");
        assert!(
            !no_mtime_row.test_captions().sub2.is_visible(),
            "no update time: line 2 is hidden"
        );

        save_png(&win, "fav-folders-created.png");

        // 3. The native PopoverMenu and its actions act on the row's folder
        // and never activate the row.
        private_menu.popup();
        settle(100);
        let popover = private_menu.popover().expect("popover");
        assert!(popover.is::<gtk4::PopoverMenu>());
        assert!(popover.is_visible());
        private_menu
            .activate_action("folder.rename", None)
            .expect("rename action");
        private_menu.popdown();
        settle(50);
        assert!(!popover.is_visible());
        private_menu
            .activate_action("folder.delete", None)
            .expect("delete action");
        settle(50);
        assert_eq!(*renamed.borrow(), ["夹 2"]);
        assert_eq!(*deleted.borrow(), ["夹 2"]);
        assert!(opened_favs.borrow().is_empty(), "no row was activated");

        // 4. Busy greys the bound row's menu out in place.
        let (_, busy_obj) = page.find_created(2).expect("folder 2");
        busy_obj.set_busy(true);
        assert!(!private_menu.is_sensitive());
        busy_obj.set_busy(false);
        assert!(private_menu.is_sensitive());
        assert_eq!(row_title(&private_row), "夹 2", "same row, not rebuilt");

        // 5. Recycled rows: after scrolling to the end every menu still
        // hands over the folder its row shows now.
        let adj = &page.created.vadj;
        adj.set_value(adj.upper() - adj.page_size());
        settle(300);
        let scrolled_rows = rows(&page.created.list_view);
        assert!(
            scrolled_rows.iter().any(|row| row_title(row) == "夹 300"),
            "scrolled to the last folder"
        );
        // (The first few stay built: the list keeps the rows around its
        // focus position, where the menu was opened.)
        assert!(
            scrolled_rows.iter().all(|row| row_title(row) != "夹 50"),
            "rows far above the viewport were recycled"
        );
        assert!(scrolled_rows.len() < 300);
        renamed.borrow_mut().clear();
        for row in &scrolled_rows {
            row_menu(row)
                .activate_action("folder.rename", None)
                .expect("rename action");
        }
        assert_eq!(
            *renamed.borrow(),
            scrolled_rows.iter().map(row_title).collect::<Vec<_>>()
        );
        assert!(opened_favs.borrow().is_empty());
        adj.set_value(0.0);
        settle(300);

        // 6. Row activation opens the folder; rename and delete results
        // land through the list store.
        page.created
            .list_view
            .emit_by_name::<()>("activate", &[&1u32]);
        assert_eq!(*opened_favs.borrow(), [(2, "夹 2".to_owned())]);
        opened_favs.borrow_mut().clear();

        page.apply_title(2, "改名后".to_owned());
        settle(100);
        let renamed_row = row_titled(&page.created.list_view, "改名后");
        assert!(row_menu(&renamed_row).is_sensitive());
        assert!(renamed_row.test_captions().sub1_icon.is_visible());

        page.remove_id(2);
        settle(100);
        assert!(page.find_created(2).is_none());
        assert_eq!(page.count_label.label(), "299 个");
        page.prepend_folder(created_folder(999));
        settle(100);
        assert_eq!(page.count_label.label(), "300 个");
        assert_eq!(row_title(&rows(&page.created.list_view)[0]), "夹 999");

        // 7. Focus inside the list is parked before the view is hidden.
        let first_item = rows(&page.created.list_view)[0]
            .parent()
            .expect("list item widget");
        assert!(first_item.grab_focus());
        assert!(window_focus(&win).is_some_and(|f| f.is_ancestor(&page.created.stack)));

        // 8. First visit of 「我的订阅」 sends its first request.
        page.chip_subs.set_active(true);
        assert_eq!(page.views.visible_child_name().as_deref(), Some("subs"));
        assert!(
            !page.add_btn.is_visible(),
            "「新建」 is for created folders"
        );
        assert!(!page.count_label.is_visible(), "no count before a page");
        assert!(page.subs_opened.get());
        assert!(page.subs_model.borrow().loading, "the chip sent a request");
        assert!(page.subs.spinner.is_spinning());
        assert!(
            !window_focus(&win).is_some_and(|f| f.is_ancestor(&page.created.stack)),
            "focus left the hidden list"
        );
        // Offline, the request is refused: the view offers a retry.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while page.subs.status.title() == "加载中" && std::time::Instant::now() < deadline {
            settle(20);
        }
        assert_eq!(page.subs.status.title(), "加载失败");
        assert!(!page.subs.spinner.is_spinning());
        assert!(page.subs.retry_btn.parent().is_some());

        // 9. Subscriptions: folders and seasons in one list.
        let collected = |kind: CollectedKind, id: i64| CollectedItem {
            kind,
            id,
            title: format!("订阅 {id}"),
            cover: String::new(),
            intro: String::new(),
            upper_mid: 1000,
            upper_name: "测试UP".into(),
            upper_face: String::new(),
            media_count: 8,
            mtime: 1_700_000_000,
            invalid: false,
        };
        let mut no_creator = collected(SEASON, 3);
        no_creator.upper_mid = 0;
        no_creator.upper_name.clear();
        let mut gone = collected(SEASON, 4);
        gone.invalid = true;
        gone.upper_mid = 0;
        gone.upper_name.clear();
        gone.media_count = 0;
        gone.mtime = 0;
        let mut untitled = collected(FOLDER, 5);
        untitled.title.clear();
        page.subs_model.borrow_mut().restart();
        let ticket = page.subs_model.borrow_mut().begin_load().expect("page");
        page.on_subs_loaded(
            ticket,
            CollectedPage {
                items: vec![
                    collected(FOLDER, 1),
                    collected(SEASON, 2),
                    no_creator,
                    gone,
                    untitled,
                ],
                count: 5,
                has_more: false,
            },
        );
        settle(300);
        assert_eq!(
            page.subs.stack.visible_child_name().as_deref(),
            Some("list")
        );
        assert_eq!(page.count_label.label(), "5 个");
        assert!(page.count_label.is_visible());
        let snapshot = page
            .subs
            .items
            .item(1)
            .and_downcast::<CollectedObject>()
            .unwrap();
        page.start_unsubscribe(&snapshot);
        assert_eq!(page.subs.items.n_items(), 4);
        assert_eq!(page.count_label.label(), "4 个");
        let undo = crate::toasts::undo_toast_for_test(&page.toasts);
        undo.emit_by_name::<()>("button-clicked", &[]);
        undo.dismiss();
        assert!(page.pending_unsubs.borrow().is_empty());
        assert_eq!(page.subs.items.n_items(), 5);
        assert_eq!(page.count_label.label(), "5 个");
        settle(900);
        let sub_rows = rows(&page.subs.list_view);
        assert_eq!(
            sub_rows.iter().map(row_title).collect::<Vec<_>>(),
            ["订阅 1", "订阅 2", "订阅 3", "订阅 4", "收藏夹"],
            "an entry without a title shows its type"
        );

        assert_eq!(
            uniform_row_height(&page.subs.list_view),
            row_height,
            "both views use the same row height"
        );
        let folder_captions = sub_rows[0].test_captions();
        assert_eq!(folder_captions.type_badge.label(), "收藏夹");
        assert!(folder_captions.type_badge.is_visible());
        assert!(
            !folder_captions
                .type_badge
                .has_css_class(theme::DYN_BADGE_LIVE)
        );
        assert_eq!(folder_captions.sub1.label(), "测试UP");
        assert!(!folder_captions.sub1_icon.is_visible());
        assert!(
            folder_captions
                .sub2
                .label()
                .starts_with("8 个内容 · 更新于 ")
        );
        assert!(sub_rows[0].custom_tail().is_none());

        let season_captions = sub_rows[1].test_captions();
        assert_eq!(season_captions.type_badge.label(), "合集");
        assert!(
            season_captions
                .type_badge
                .has_css_class(theme::DYN_BADGE_LIVE)
        );
        assert!(
            season_captions
                .sub2
                .label()
                .starts_with("8 个视频 · 更新于 ")
        );

        let gone_captions = sub_rows[3].test_captions();
        assert!(sub_rows[3].has_css_class(theme::LIBRARY_ROW_INVALID));
        assert!(!sub_rows[0].has_css_class(theme::LIBRARY_ROW_INVALID));
        assert!(
            !gone_captions.sub1_line.is_visible(),
            "no creator: no line 1"
        );
        assert_eq!(gone_captions.sub2.label(), "已失效");
        assert_eq!(gone_captions.type_badge.label(), "合集");

        save_png(&win, "fav-folders-subs.png");

        // 10. The unsubscribe button hands over its row's entry, stays
        // available on an invalid one, and never activates the row.
        for row in &sub_rows {
            let button = row.test_parts().2;
            assert!(button.is_visible() && button.is_sensitive());
            assert!(button.has_css_class(theme::FAV_SIDEBAR_ACTION));
            assert_eq!(button.tooltip_text().as_deref(), Some("取消订阅"));
        }
        sub_rows[3].test_parts().2.emit_clicked();
        sub_rows[0].test_parts().2.emit_clicked();
        settle(50);
        assert_eq!(*unsubscribed.borrow(), [(SEASON, 4), (FOLDER, 1)]);
        assert!(opened_favs.borrow().is_empty() && opened_seasons.borrow().is_empty());

        let busy_sub = page
            .subs
            .items
            .item(0)
            .and_downcast::<CollectedObject>()
            .expect("first subscription");
        busy_sub.set_busy(true);
        assert!(!sub_rows[0].test_parts().2.is_sensitive());
        assert!(sub_rows[1].test_parts().2.is_sensitive());
        busy_sub.set_busy(false);
        assert!(sub_rows[0].test_parts().2.is_sensitive());

        // 11. Activation: a folder opens the contents page, a season the
        // season page; one without a creator or no longer available opens
        // nothing.
        for position in 0..5u32 {
            page.subs
                .list_view
                .emit_by_name::<()>("activate", &[&position]);
        }
        assert_eq!(
            *opened_favs.borrow(),
            [(1, "订阅 1".to_owned()), (5, String::new())]
        );
        assert_eq!(
            *opened_seasons.borrow(),
            [(2, 1000, "测试UP".to_owned())],
            "only the season with a creator opens"
        );

        // 12. Unsubscribed entries leave the list and the count; the last
        // one leaves the empty state.
        page.drop_subscription(SEASON, 2);
        settle(100);
        assert_eq!(page.subs.items.n_items(), 4);
        assert_eq!(page.count_label.label(), "4 个");
        assert!(
            rows(&page.subs.list_view)
                .iter()
                .all(|row| row_title(row) != "订阅 2")
        );
        for (kind, id) in [(FOLDER, 1), (SEASON, 3), (SEASON, 4), (FOLDER, 5)] {
            page.drop_subscription(kind, id);
        }
        settle(100);
        assert_eq!(
            page.subs.stack.visible_child_name().as_deref(),
            Some("status")
        );
        assert_eq!(page.subs.status.title(), "还没有订阅的收藏夹或合集");
        assert_eq!(page.count_label.label(), "0 个");

        // A list emptied before its end asks for more instead (offline:
        // the request is refused again).
        page.subs_model.borrow_mut().restart();
        let ticket = page.subs_model.borrow_mut().begin_load().expect("page");
        page.on_subs_loaded(
            ticket,
            CollectedPage {
                items: vec![collected(SEASON, 7)],
                count: 21,
                has_more: true,
            },
        );
        settle(100);
        assert_eq!(page.count_label.label(), "21 个");
        // A viewport autofill may already have asked; let it be refused.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while page.subs_model.borrow().loading && std::time::Instant::now() < deadline {
            settle(20);
        }
        assert_eq!(page.subs.items.n_items(), 1);
        page.drop_subscription(SEASON, 7);
        assert_eq!(page.subs.items.n_items(), 0);
        assert_eq!(page.count_label.label(), "20 个");
        assert!(
            page.subs_model.borrow().loading,
            "an emptied list that has not ended loads on"
        );
        assert_eq!(page.subs.status.title(), "加载中");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while page.subs.status.title() == "加载中" && std::time::Instant::now() < deadline {
            settle(20);
        }
        assert_eq!(page.subs.status.title(), "加载失败");
        // Leave the view empty and ended for the checks below.
        page.subs_model.borrow_mut().restart();
        let ticket = page.subs_model.borrow_mut().begin_load().expect("page");
        page.on_subs_loaded(
            ticket,
            CollectedPage {
                items: Vec::new(),
                count: 0,
                has_more: false,
            },
        );
        assert_eq!(page.subs.status.title(), "还没有订阅的收藏夹或合集");
        assert_eq!(page.count_label.label(), "0 个");

        // 13. Back to 「我创建的」: its button and its own count return,
        // and nothing reloads.
        page.chip_created.set_active(true);
        assert_eq!(page.views.visible_child_name().as_deref(), Some("created"));
        assert!(page.add_btn.is_visible());
        assert_eq!(page.count_label.label(), "300 个");
        assert_eq!(
            page.created.stack.visible_child_name().as_deref(),
            Some("list")
        );
        page.chip_subs.set_active(true);
        assert_eq!(
            page.subs.status.title(),
            "还没有订阅的收藏夹或合集",
            "a later visit only swaps the view"
        );
        assert!(!page.subs_model.borrow().loading);
        page.chip_created.set_active(true);

        // 14. Subscription changes on other pages.
        page.chip_subs.set_active(true);
        page.subs_model.borrow_mut().restart();
        let ticket = page.subs_model.borrow_mut().begin_load().expect("page");
        page.on_subs_loaded(
            ticket,
            CollectedPage {
                items: vec![collected(FOLDER, 11), collected(SEASON, 12)],
                count: 2,
                has_more: false,
            },
        );
        settle(100);
        assert_eq!(page.count_label.label(), "2 个");
        // Unsubscribed elsewhere: the row goes, silently.
        page.note_subscription(SubTarget::Season(12), false);
        assert_eq!(page.subs.items.n_items(), 1);
        assert_eq!(page.count_label.label(), "1 个");
        // Not listed (or a folder with a season's id): nothing changes.
        page.note_subscription(SubTarget::Folder(12), false);
        page.note_subscription(SubTarget::Season(99), false);
        assert_eq!(page.subs.items.n_items(), 1);
        assert_eq!(page.count_label.label(), "1 个");
        // Subscribed elsewhere: the list reloads the next time it shows,
        // not while another view is up.
        page.note_subscription(SubTarget::Folder(13), true);
        assert!(page.subs_stale.get());
        assert_eq!(page.subs.items.n_items(), 1, "no reload yet");
        page.chip_created.set_active(true);
        assert!(page.subs_stale.get());
        assert_eq!(page.subs.items.n_items(), 1);
        page.chip_subs.set_active(true);
        assert!(!page.subs_stale.get());
        assert_eq!(page.subs.items.n_items(), 0, "reloading from page 1");
        assert!(page.subs_model.borrow().loading);
        assert!(!page.count_label.is_visible());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while page.subs.status.title() == "加载中" && std::time::Instant::now() < deadline {
            settle(20);
        }
        assert_eq!(page.subs.status.title(), "加载失败", "offline: refused");
        // Back on top (a covering page popped) with the view showing.
        page.note_subscription(SubTarget::Season(14), true);
        page.nav_page.emit_by_name::<()>("shown", &[]);
        assert!(!page.subs_stale.get());
        assert!(page.subs_model.borrow().loading, "reloaded on shown");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while page.subs_model.borrow().loading && std::time::Instant::now() < deadline {
            settle(20);
        }
        page.chip_created.set_active(true);
        // Before the first visit there is nothing to update.
        let fresh = FavFoldersPage::new_offline(
            Client::new(bili_api::ClientConfig::default()).expect("client"),
            CoverCache::new(Client::new(bili_api::ClientConfig::default()).expect("client")),
            adw::ToastOverlay::new(),
            0,
        );
        fresh.note_subscription(SubTarget::Folder(13), true);
        fresh.note_subscription(SubTarget::Folder(13), false);
        assert!(!fresh.subs_stale.get());
        assert!(!fresh.subs_model.borrow().loading);

        // 15. Title dialog: a blank title disables the confirm response.
        let created_titles: Rc<RefCell<Vec<String>>> = Rc::default();
        let dialog = {
            let created_titles = Rc::clone(&created_titles);
            fav_dialogs::present_folder_title_dialog(
                Some(&win),
                "新建收藏夹",
                "",
                "创建",
                move |title| created_titles.borrow_mut().push(title),
            )
        };
        settle(200);
        assert!(!dialog.is_response_enabled("confirm"));
        let entry = find_entry_row(dialog.upcast_ref()).expect("boxed-list entry row");
        assert!(
            entry.parent().is_some_and(|p| p.is::<gtk4::ListBox>()),
            "the entry row sits in a boxed list"
        );
        assert!(
            window_focus(dialog.upcast_ref()).is_some_and(|f| f.is_ancestor(&entry)),
            "the dialog opens with the cursor in the title"
        );
        entry.set_text("   ");
        assert!(!dialog.is_response_enabled("confirm"));
        entry.set_text("  新收藏夹 ");
        assert!(dialog.is_response_enabled("confirm"));
        dialog.response("confirm");
        settle(100);
        assert_eq!(*created_titles.borrow(), ["新收藏夹"]);

        let rename = fav_dialogs::present_folder_title_dialog(
            Some(&win),
            "重命名",
            "旧名字",
            "保存",
            |_| {},
        );
        settle(200);
        assert!(rename.is_response_enabled("confirm"));
        let entry = find_entry_row(rename.upcast_ref()).expect("entry row");
        assert_eq!(entry.text(), "旧名字");
        rename.close();
        win.close();
        settle(100);

        fav_folders_split_widget_checks();

        assert_eq!(
            criticals.load(Ordering::Relaxed),
            0,
            "GLib logged a CRITICAL during the check"
        );
    }

    fn fav_folders_split_widget_checks() {
        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let page = FavFoldersPage::new_offline(
            client.clone(),
            Rc::clone(&cache),
            adw::ToastOverlay::new(),
            42,
        );
        let weak_page = Rc::downgrade(&page);

        let nav = adw::NavigationView::new();
        let root = adw::NavigationPage::builder()
            .tag("root")
            .title("我的")
            .child(&gtk4::Box::new(gtk4::Orientation::Vertical, 0))
            .build();
        nav.add(&root);
        let win = gtk4::Window::builder()
            .default_width(1280)
            .default_height(720)
            .child(&nav)
            .build();
        win.present();
        nav.push(page.nav_page());
        settle(150);

        // Starts in centered overview.
        assert!(!page.in_split());
        assert!(!page.morph.compact.get());
        assert!(!page.split_layout.has_overview_snapshot());
        assert!(page.add_btn.is_visible());
        assert!(!page.sidebar_add_btn.is_visible());
        assert!(!page.sidebar_back_btn.is_visible());
        assert!(page.header.shows_back_button());

        let ticket = page.created_model.borrow_mut().begin_load().expect("t");
        page.on_created_loaded(
            ticket,
            FavFolderPage {
                folders: vec![
                    FavFolder {
                        id: 101,
                        title: "默认收藏夹".into(),
                        intro: String::new(),
                        cover: String::new(),
                        media_count: 3,
                        attr: 0,
                        mtime: 1_700_000_000,
                    },
                    FavFolder {
                        id: 102,
                        title: "工作资料".into(),
                        intro: "旧简介".into(),
                        cover: String::new(),
                        media_count: 5,
                        attr: 2,
                        mtime: 1_700_000_100,
                    },
                ],
                count: 2,
            },
        );
        settle(150);

        let overview_bounds = page
            .split_layout
            .list_pane()
            .compute_bounds(&page.split_layout)
            .expect("overview bounds");
        let overview_x = overview_bounds.x();
        assert!(
            overview_x > 0.0,
            "overview list must be centered: x={overview_x}"
        );
        assert_eq!(overview_bounds.width(), 880.0);
        let first_row = row_titled(&page.created.list_view, "默认收藏夹");
        assert_eq!(first_row.test_cover_size(), (160, 90));
        assert!(first_row.test_captions().sub2.is_visible());
        assert_eq!(
            first_row
                .compute_bounds(&page.created.list_view)
                .expect("row bounds")
                .height(),
            106.0
        );

        // Clicking first folder switches to split view with a pure-GPU morph
        // (final widths allocated once; zero per-frame relayout).
        let settings = gtk4::Settings::default().expect("settings");
        let prev_anim = settings.is_gtk_enable_animations();
        settings.set_gtk_enable_animations(true);

        // Simulate `:active` removal + `queue_resize()` invalidating the cached
        // allocation immediately before `activate` fires on real mouse clicks.
        first_row.queue_draw();
        page.split_layout.list_pane().queue_resize();
        page.created
            .list_view
            .emit_by_name::<()>("activate", &[&0u32]);
        assert!(page.in_split());
        assert!(page.is_animating());
        assert!(page.morph.compact.get());
        assert!(
            page.split_layout.has_overview_snapshot(),
            "overview snapshot captured before switching to compact sidebar"
        );
        assert!(
            page.split_layout.has_baked_overview(),
            "overview snapshot baked to HiDPI texture"
        );
        assert!(!page.add_btn.is_visible());
        assert!(page.sidebar_add_btn.is_visible());
        assert_eq!(page.active_media_id.get(), Some(101));

        // Let frame 0 run (final widths + sidebar bake), then advance progress
        // mid-flight and verify widths stay locked at final 340 / 940.
        settle(30);
        if page.is_animating() {
            assert!(
                page.split_layout.has_baked_sidebar(),
                "compact sidebar baked to HiDPI texture on frame 0"
            );
        }
        page.split_layout.set_anim_progress(0.5);
        settle(10);
        let mid_list = page
            .split_layout
            .list_pane()
            .compute_bounds(&page.split_layout)
            .expect("mid list bounds");
        let mid_content = page
            .content_host()
            .compute_bounds(&page.split_layout)
            .expect("mid content bounds");
        assert_eq!(mid_list.x(), 0.0, "list_pane allocated once at final x=0");
        assert_eq!(
            mid_list.width(),
            340.0,
            "list_pane allocated once at final width"
        );
        assert_eq!(
            mid_content.width(),
            940.0,
            "content pane stays at final width during GPU morph"
        );

        // Wait for the critically damped SpringAnimation to settle cleanly.
        settle(600);
        assert!(!page.is_animating());
        assert!(!page.split_layout.has_overview_snapshot());
        assert!(!page.split_layout.has_baked_sidebar());
        assert!((page.split_layout.anim_progress() - 1.0).abs() < 1e-6);
        let settled_list = page
            .split_layout
            .list_pane()
            .compute_bounds(&page.split_layout)
            .expect("settled list bounds");
        let settled_content = page
            .content_host()
            .compute_bounds(&page.split_layout)
            .expect("settled content bounds");
        assert_eq!(settled_list.x(), 0.0);
        assert_eq!(settled_list.width(), 340.0);
        assert_eq!(settled_content.x(), 340.0);
        assert_eq!(settled_content.width(), 940.0);
        let first_row = row_titled(&page.created.list_view, "默认收藏夹");
        assert!(first_row.is_compact());
        assert_eq!(first_row.test_cover_size(), (72, 40));
        assert!(!first_row.test_captions().sub2.is_visible());
        assert!(page.split_layout.divider().is_visible());
        assert!((page.split_layout.divider().opacity() - 1.0).abs() < 1e-6);

        assert!(
            page.created
                .items
                .item(0)
                .and_downcast::<FavFolderObject>()
                .unwrap()
                .selected()
        );
        assert!(
            !page
                .created
                .items
                .item(1)
                .and_downcast::<FavFolderObject>()
                .unwrap()
                .selected()
        );
        assert!(
            page.content_host().first_child().is_some(),
            "FavContentView mounted in split right pane"
        );
        assert!(!page.split_layout.is_collapsed());
        assert!(!page.sidebar_back_btn.is_visible());
        assert!(page.header.shows_back_button());

        // Switching to second folder swaps content and moves selection without duplicates.
        page.created
            .list_view
            .emit_by_name::<()>("activate", &[&1u32]);
        settle(150);
        assert_eq!(page.active_media_id.get(), Some(102));
        assert!(
            !page
                .created
                .items
                .item(0)
                .and_downcast::<FavFolderObject>()
                .unwrap()
                .selected()
        );
        assert!(
            page.created
                .items
                .item(1)
                .and_downcast::<FavFolderObject>()
                .unwrap()
                .selected()
        );
        let first_child = page.content_host().first_child().expect("content");
        assert!(
            first_child.next_sibling().is_none(),
            "no duplicate mounted content views"
        );

        // Bidirectional sync: sidebar rename -> active right pane title.
        page.apply_title(102, "新名字".to_owned());
        assert_eq!(page.active_fav.borrow().as_ref().unwrap().title(), "新名字");
        assert_eq!(
            page.created
                .items
                .item(1)
                .and_downcast::<FavFolderObject>()
                .unwrap()
                .item()
                .title,
            "新名字"
        );

        // Right-pane edit -> sidebar store item updates preserving selection.
        page.apply_folder_edit(102, "编辑后".to_owned(), "新简介".to_owned(), 1);
        let obj1 = page
            .created
            .items
            .item(1)
            .and_downcast::<FavFolderObject>()
            .unwrap();
        assert_eq!(obj1.item().title, "编辑后");
        assert_eq!(obj1.item().intro, "新简介");
        assert!(!obj1.item().is_public());
        assert!(obj1.selected(), "edit preserves selected highlight");

        // Narrow window (<= 820px) collapses split, shows sidebar back button.
        win.set_default_size(700, 640);
        settle(200);
        assert!(page.split_layout.is_collapsed());
        assert!(page.split_layout.shows_content());
        assert!(page.sidebar_back_btn.is_visible());
        assert!(!page.header.shows_back_button());
        page.sidebar_back_btn.emit_clicked();
        settle(100);
        assert!(!page.split_layout.shows_content());
        assert!(!page.sidebar_back_btn.is_visible());
        assert!(page.header.shows_back_button());

        // Restore wide width and verify delete switches to neighbor then back to overview.
        win.set_default_size(1280, 720);
        settle(200);
        page.remove_id(102);
        settle(100);
        assert!(page.in_split());
        assert_eq!(page.active_media_id.get(), Some(101));
        page.remove_id(101);
        settle(100);
        assert!(
            !page.in_split(),
            "deleting last folder falls back to overview"
        );
        assert!(!page.morph.compact.get());
        assert!(!page.split_layout.has_overview_snapshot());
        assert!(page.active_fav.borrow().is_none());

        // With gtk-enable-animations = false, activating settles synchronously.
        settings.set_gtk_enable_animations(false);
        page.created_model.borrow_mut().restart();
        let ticket = page.created_model.borrow_mut().begin_load().expect("t");
        page.on_created_loaded(
            ticket,
            FavFolderPage {
                folders: vec![FavFolder {
                    id: 103,
                    title: "无动画测试".into(),
                    intro: String::new(),
                    cover: String::new(),
                    media_count: 1,
                    attr: 2,
                    mtime: 0,
                }],
                count: 1,
            },
        );
        settle(50);
        page.select_folder(103, "无动画测试".to_owned());
        assert!(!page.is_animating());
        assert!(!page.split_layout.has_overview_snapshot());
        settings.set_gtk_enable_animations(prev_anim);

        // Zero-cycle teardown check (also cancels active animation cleanly).
        page.return_to_overview();
        settle(30);
        page.select_folder(103, "无动画测试".to_owned());
        page.teardown();
        assert!(!page.is_animating());
        assert!(!page.split_layout.has_overview_snapshot());
        let _ = nav.pop();
        win.close();
        drop(page);
        drop(nav);
        drop(root);
        drop(win);
        settle(100);
        assert!(
            weak_page.upgrade().is_none(),
            "FavFoldersPage must drop cleanly with zero cycles"
        );

        // Pre-selected entry opens directly in split mode without animating.
        let init_page = FavFoldersPage::new_offline_with_initial(
            client,
            cache,
            adw::ToastOverlay::new(),
            42,
            Some((202, "预设夹".to_owned())),
        );
        assert!(init_page.in_split());
        assert!(init_page.morph.compact.get());
        assert!(!init_page.is_animating());
        assert!(!init_page.split_layout.has_overview_snapshot());
        assert_eq!(init_page.active_media_id.get(), Some(202));
        let ticket = init_page
            .created_model
            .borrow_mut()
            .begin_load()
            .expect("t");
        init_page.on_created_loaded(
            ticket,
            FavFolderPage {
                folders: vec![
                    FavFolder {
                        id: 201,
                        title: "夹A".into(),
                        intro: String::new(),
                        cover: String::new(),
                        media_count: 1,
                        attr: 0,
                        mtime: 0,
                    },
                    FavFolder {
                        id: 202,
                        title: "预设夹".into(),
                        intro: String::new(),
                        cover: String::new(),
                        media_count: 2,
                        attr: 2,
                        mtime: 0,
                    },
                ],
                count: 2,
            },
        );
        assert!(
            !init_page
                .created
                .items
                .item(0)
                .and_downcast::<FavFolderObject>()
                .unwrap()
                .selected()
        );
        assert!(
            init_page
                .created
                .items
                .item(1)
                .and_downcast::<FavFolderObject>()
                .unwrap()
                .selected()
        );
        let weak_init = Rc::downgrade(&init_page);
        init_page.teardown();
        drop(init_page);
        settle(50);
        assert!(weak_init.upgrade().is_none());
    }

    #[test]
    fn gpu_morph_frame_and_opacity_curves() {
        assert_eq!(sidebar_width_for(1280), 340);
        assert_eq!(sidebar_width_for(1000), 280);
        assert_eq!(sidebar_width_for(900), 280);
        assert_eq!(sidebar_width_for(200), 200);

        let f0 = gpu_morph_frame(200.0, 880.0, 340.0, 0.0);
        assert!((f0.col_x - 200.0).abs() < 1e-4);
        assert!((f0.col_w - 880.0).abs() < 1e-4);
        assert!((f0.out_scale - 1.0).abs() < 1e-4);
        assert!((f0.out_alpha - 1.0).abs() < 1e-6);
        assert!((f0.in_scale - 1.28).abs() < 1e-4);
        assert!((f0.in_alpha - 0.0).abs() < 1e-6);
        assert!((f0.content_dx - CONTENT_SLIDE_DX).abs() < 1e-4);
        assert_eq!(f0.divider_alpha, 0.0);

        let f_mid = gpu_morph_frame(200.0, 880.0, 340.0, 0.4);
        assert!(f_mid.col_x > 0.0 && f_mid.col_x < 200.0);
        assert!(f_mid.col_w > 340.0 && f_mid.col_w < 880.0);
        assert!(f_mid.out_scale > 0.50 && f_mid.out_scale < 1.0);
        assert!(f_mid.in_scale > 1.0 && f_mid.in_scale < 1.28);
        assert!(f_mid.out_alpha + f_mid.in_alpha >= 0.99);

        let f1 = gpu_morph_frame(200.0, 880.0, 340.0, 1.0);
        assert!((f1.col_x - 0.0).abs() < 1e-4);
        assert!((f1.col_w - 340.0).abs() < 1e-4);
        assert!((f1.out_scale - 0.50).abs() < 1e-4);
        assert!((f1.out_alpha - 0.0).abs() < 1e-6);
        assert!((f1.in_scale - 1.0).abs() < 1e-4);
        assert!((f1.in_alpha - 1.0).abs() < 1e-6);
        assert_eq!(f1.content_dx, 0.0);
        assert_eq!(f1.divider_alpha, 1.0);

        assert_eq!(smoothstep(0.0, 1.0, -0.5), 0.0);
        assert_eq!(smoothstep(0.0, 1.0, 0.0), 0.0);
        assert!((smoothstep(0.0, 1.0, 0.5) - 0.5).abs() < 1e-6);
        assert_eq!(smoothstep(0.0, 1.0, 1.0), 1.0);
        assert_eq!(smoothstep(0.0, 1.0, 1.5), 1.0);

        assert_eq!(divider_opacity(0.0), 0.0);
        assert_eq!(divider_opacity(0.30), 0.0);
        assert!((divider_opacity(0.60) - 0.5).abs() < 1e-6);
        assert_eq!(divider_opacity(0.90), 1.0);
        assert_eq!(divider_opacity(1.0), 1.0);
    }
}
