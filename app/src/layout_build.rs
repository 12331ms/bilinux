//! Turn a detail [`Node`] tree into GTK widgets.
//!
//! Real pages and the layout-editor preview share this constructor. The
//! only difference is the [`PanelFactory`]: a real factory builds live
//! panels, a placeholder factory builds static stand-ins.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk4::glib;
use gtk4::graphene;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::layout_config::{Node, NodePath, Orientation, PanelId};
use crate::layout_fit;

/// Builds the widget for one leaf panel.
pub trait PanelFactory {
    fn create(&self, id: PanelId) -> gtk4::Widget;
}

/// Optional split-widget callback for [`build`]. The layout editor reads
/// [`Built::paneds`] instead; the real detail page passes `None`.
pub type OnPaned<'a> = Option<&'a mut dyn FnMut(&gtk4::Paned, &[u8])>;

/// Result of walking a detail tree: the root widget, the path of containers
/// from that root down to the video panel (for fullscreen sibling hiding),
/// and any `ViewStack` pages so a later empty panel can hide its tab.
pub struct Built {
    pub root: gtk4::Widget,
    pub video_path: Vec<gtk4::Widget>,
    /// ViewStack pages keyed by panel: the detail page brings the comments
    /// tab forward for anchored opens; also read by ignored GTK tests and
    /// the layout editor preview.
    pub tab_pages: HashMap<PanelId, adw::ViewStackPage>,
    /// Splits in tree order, for the layout editor to write ratios back.
    pub paneds: Vec<(gtk4::Paned, NodePath)>,
}

/// Construct the widget tree for `node`. `video` is created at most once,
/// via the factory; callers must not reparent it afterwards.
///
/// `on_paned` is invoked once per split after the tree is built. Both
/// current callers pass `None`; the layout editor wires [`Built::paneds`].
pub fn build(node: &Node, factory: &dyn PanelFactory, mut on_paned: OnPaned<'_>) -> Built {
    let mut path = Vec::new();
    let mut tab_pages = HashMap::new();
    let mut video_path = Vec::new();
    let mut paneds = Vec::new();
    let mut node_path = Vec::new();
    let root = build_node(
        node,
        factory,
        &mut path,
        &mut tab_pages,
        &mut video_path,
        &mut paneds,
        &mut node_path,
    );
    if let Some(cb) = on_paned.as_mut() {
        for (paned, path) in &paneds {
            cb(paned, path);
        }
    }
    Built {
        root,
        video_path,
        tab_pages,
        paneds,
    }
}

fn build_node(
    node: &Node,
    factory: &dyn PanelFactory,
    path: &mut Vec<gtk4::Widget>,
    tab_pages: &mut HashMap<PanelId, adw::ViewStackPage>,
    video_path: &mut Vec<gtk4::Widget>,
    paneds: &mut Vec<(gtk4::Paned, NodePath)>,
    node_path: &mut NodePath,
) -> gtk4::Widget {
    match node {
        Node::Panel(id) => {
            let widget = factory.create(*id);
            widget.set_hexpand(true);
            widget.set_vexpand(true);
            if *id == PanelId::Video {
                let mut chain = path.clone();
                chain.push(widget.clone());
                *video_path = chain;
            }
            widget
        }
        Node::Split {
            orientation,
            ratio,
            start,
            end,
        } => {
            let paned = gtk4::Paned::new(gtk_orientation(*orientation));
            paned.set_wide_handle(false);
            paned.add_css_class(crate::theme::PANEL_PANED);
            paned.set_hexpand(true);
            paned.set_vexpand(true);
            paned.set_resize_start_child(true);
            paned.set_resize_end_child(true);
            // Only the video side refuses to shrink: a comments StatusPage's
            // min height would otherwise eat the start child (A2 vertical
            // split showed ~182px of video).
            paned.set_shrink_start_child(!contains_video(start));
            paned.set_shrink_end_child(!contains_video(end));
            path.push(paned.clone().upcast());
            paneds.push((paned.clone(), node_path.clone()));
            node_path.push(0);
            let start_w = build_node(
                start, factory, path, tab_pages, video_path, paneds, node_path,
            );
            node_path.pop();
            node_path.push(1);
            let end_w = build_node(end, factory, path, tab_pages, video_path, paneds, node_path);
            node_path.pop();
            path.pop();
            paned.set_start_child(Some(&start_w));
            paned.set_end_child(Some(&end_w));
            apply_ratio_once(&paned, *ratio);
            paned.upcast()
        }
        Node::Tabs(ids) => {
            let column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            column.add_css_class(crate::theme::PANEL_SURFACE);
            column.set_hexpand(true);
            column.set_vexpand(true);
            let stack = adw::ViewStack::new();
            stack.set_vexpand(true);
            stack.set_hexpand(true);
            let switcher = adw::ViewSwitcher::new();
            switcher.set_policy(adw::ViewSwitcherPolicy::Wide);
            switcher.set_halign(gtk4::Align::Fill);
            switcher.set_hexpand(true);
            switcher.set_valign(gtk4::Align::Center);
            switcher.set_stack(Some(&stack));
            let tab_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            tab_bar.add_css_class(crate::theme::PANEL_TABS);
            tab_bar.set_hexpand(true);
            tab_bar.append(&switcher);
            column.append(&tab_bar);
            column.append(&stack);
            for id in ids {
                if *id == PanelId::Video {
                    // Video cannot live in a ViewStack (hidden pages still
                    // occupy mpv). Normalize already rejects this; skip.
                    continue;
                }
                let widget = factory.create(*id);
                widget.set_hexpand(true);
                widget.set_vexpand(true);
                widget.add_css_class(crate::theme::IN_TABS);
                let page = stack.add_titled_with_icon(
                    &widget,
                    Some(id.id()),
                    panel_title(*id),
                    panel_icon(*id),
                );
                tab_pages.insert(*id, page);
            }
            column.upcast()
        }
    }
}

fn panel_title(id: PanelId) -> &'static str {
    id.title()
}

fn panel_icon(id: PanelId) -> &'static str {
    match id {
        PanelId::Intro | PanelId::LiveInfo => crate::icons::INFO,
        PanelId::Parts => crate::icons::PLAYLIST,
        PanelId::Comments | PanelId::LiveChat => crate::icons::COMMENT,
        PanelId::Related => crate::icons::RELATED,
        PanelId::Video => crate::icons::VIDEO,
    }
}

fn contains_video(node: &Node) -> bool {
    match node {
        Node::Panel(PanelId::Video) => true,
        Node::Panel(_) => false,
        Node::Split { start, end, .. } => contains_video(start) || contains_video(end),
        Node::Tabs(_) => false,
    }
}

fn gtk_orientation(orientation: Orientation) -> gtk4::Orientation {
    match orientation {
        Orientation::Horizontal => gtk4::Orientation::Horizontal,
        Orientation::Vertical => gtk4::Orientation::Vertical,
    }
}

/// `GtkPaned:max-position` is usable only after the widget has a size.
/// Unallocated paneds report [`i32::MAX`] (the GObject property default);
/// multiplying that by `ratio` locks the handle at the far end.
pub fn usable_max_position(paned: &gtk4::Paned) -> Option<i32> {
    let max = paned.max_position();
    if (1..i32::MAX).contains(&max) {
        Some(max)
    } else {
        None
    }
}

fn snap_quantum_of_paneds(paneds: &[(gtk4::Paned, NodePath)]) -> f64 {
    paneds
        .first()
        .map(|(p, _)| snap_quantum_of(p.upcast_ref()))
        .unwrap_or(1.0)
}

#[cfg(test)]
thread_local! {
    pub(crate) static TEST_QUANTUM: Cell<Option<f64>> = const { Cell::new(None) };
}

pub fn snap_quantum_of(widget: &gtk4::Widget) -> f64 {
    #[cfg(test)]
    if let Some(q) = TEST_QUANTUM.get() {
        return q;
    }
    widget
        .native()
        .and_then(|n| n.surface())
        .map(|s| layout_fit::snap_quantum(s.scale()))
        .unwrap_or(1.0)
}

/// Handle thickness along the split: paned size minus both children.
pub fn paned_handle_extent(paned: &gtk4::Paned) -> i32 {
    let (Some(start), Some(end)) = (paned.start_child(), paned.end_child()) else {
        return 0;
    };
    match paned.orientation() {
        gtk4::Orientation::Horizontal => paned.width() - start.width() - end.width(),
        _ => paned.height() - start.height() - end.height(),
    }
    .max(0)
}

/// Widget top-left in surface coordinates (native + CSD transform).
pub fn widget_surface_origin(widget: &gtk4::Widget) -> (f64, f64) {
    let Some(native) = widget.native() else {
        return (0.0, 0.0);
    };
    let Some(point) = widget.compute_point(&native, &graphene::Point::new(0.0, 0.0)) else {
        return (0.0, 0.0);
    };
    let (sx, sy) = native.surface_transform();
    (f64::from(point.x()) + sx, f64::from(point.y()) + sy)
}

/// Live video rectangle and its grid-aligned inner cell (fit input).
/// The widget itself is never inset: handle edges are snapped by writing
/// the handle, window edges are left off-grid (see `detail-fit.md`).
pub(crate) fn video_grid_cell(video: &gtk4::Widget, q: f64) -> layout_fit::GridCell {
    layout_fit::grid_inner_cell(widget_surface_origin(video), widget_size(video), q)
}

fn widget_size(widget: &gtk4::Widget) -> (f64, f64) {
    (
        f64::from(widget.width().max(0)),
        f64::from(widget.height().max(0)),
    )
}

/// GtkPaned's own position range for `handle`, so a grid target is
/// chosen inside it instead of being clamped off the grid by GTK.
fn gtk_limit(
    paneds: &[(gtk4::Paned, NodePath)],
) -> impl Fn(&layout_fit::Handle) -> Option<(f64, f64)> {
    move |h| {
        let (paned, _) = paneds.iter().find(|(_, p)| *p == h.path)?;
        let max = usable_max_position(paned)?;
        let min = paned.min_position().clamp(0, max);
        Some((f64::from(min), f64::from(max)))
    }
}

/// Where the cell's four surface edges land after a write, as px past
/// the grid: near `nx`/`ny`, far `ne`/`nb`. Handle edges are 0;
/// window-bounded edges may not be (diagnostics only).
#[derive(Clone, Copy, Debug, Default)]
struct EdgeResidue {
    nx: f64,
    ny: f64,
    ne: f64,
    nb: f64,
}

/// Write the innermost handle per axis for a `tw`×`th` cell, each edge it
/// moves on the grid, inside `limit` (GtkPaned's position range).
fn write_grid_cell(
    video: &gtk4::Widget,
    paneds: &[(gtk4::Paned, NodePath)],
    handles: &[layout_fit::Handle],
    tw: f64,
    th: f64,
    q: f64,
    limit: impl Fn(&layout_fit::Handle) -> Option<(f64, f64)>,
) -> EdgeResidue {
    let root = root_surface_origin(paneds);
    let positions = layout_fit::grid_positions_for_size(handles, tw, th, root, q, limit);
    let (origin, size) = (widget_surface_origin(video), widget_size(video));
    let mut edges = [origin.0, origin.1, origin.0 + size.0, origin.1 + size.1];
    for (axis, root_axis) in [
        (Orientation::Horizontal, root.0),
        (Orientation::Vertical, root.1),
    ] {
        let Some(h) = handles
            .iter()
            .filter(|h| h.orientation == axis)
            .max_by_key(|h| h.path.len())
        else {
            continue;
        };
        let Some((_, pos)) = positions.iter().find(|(p, _)| *p == h.path) else {
            continue;
        };
        let edge = layout_fit::edge_offset(h, root_axis) + f64::from(*pos);
        let i = usize::from(axis == Orientation::Vertical) + if h.video_in_start { 2 } else { 0 };
        edges[i] = edge;
    }
    let off = |v: f64| layout_fit::off_grid(v, q);
    apply_positions(paneds, positions, None);
    EdgeResidue {
        nx: off(edges[0]),
        ny: off(edges[1]),
        ne: off(edges[2]),
        nb: off(edges[3]),
    }
}

/// Base lengths of the two handles that determine the video cell.
pub(crate) fn landscape_ratio_base(
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
) -> Option<(i32, i32)> {
    let base = |axis| {
        let (paned, _) = paneds
            .iter()
            .filter(|(_, path)| {
                layout_fit::split_video_side(node, path).is_some_and(|(o, _)| o == axis)
            })
            .max_by_key(|(_, path)| path.len())?;
        ratio_base(paned)
    };
    Some((base(Orientation::Horizontal)?, base(Orientation::Vertical)?))
}

/// Shrink the live video cell to `dar` and write GTK `position` only,
/// never `LayoutConfig`. Use handle extents to preserve the exact size
/// even when a window-bounded edge has an odd surface coordinate.
pub(crate) fn apply_fit_to_video_q(
    video: &gtk4::Widget,
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    dar: f64,
    q: f64,
    grid: layout_fit::GridCell,
) {
    fit_landscape_box(video, paneds, node, dar, q, LandscapeBox::Current(grid));
}

pub(crate) fn refit_saved_ratios(
    video: &gtk4::Widget,
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    dar: f64,
    q: f64,
    base: (i32, i32),
) {
    fit_landscape_box(video, paneds, node, dar, q, LandscapeBox::Saved(base));
}

#[derive(Clone, Copy)]
enum LandscapeBox {
    Current(layout_fit::GridCell),
    Saved((i32, i32)),
}

fn fit_landscape_box(
    video: &gtk4::Widget,
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    dar: f64,
    q: f64,
    input: LandscapeBox,
) {
    let handles = collect_handles(paneds, node);
    // Positions may already reflect a recovered ratio or drag release
    // while the video widget still has its previous allocation.
    let extent = |axis| {
        let h = handles
            .iter()
            .filter(|h| h.orientation == axis)
            .max_by_key(|h| h.path.len())?;
        let LandscapeBox::Saved((width, height)) = input else {
            return Some(layout_fit::video_extent(h));
        };
        let Node::Split { ratio, .. } = layout_fit::node_at(node, &h.path)? else {
            return None;
        };
        let base = if axis == Orientation::Horizontal {
            width
        } else {
            height
        };
        let pos = layout_fit::position_for_ratio(*ratio, base);
        Some(f64::from(if h.video_in_start { pos } else { base - pos }))
    };
    let (Some(vw), Some(vh)) = (
        extent(Orientation::Horizontal),
        extent(Orientation::Vertical),
    ) else {
        return;
    };
    let current = gtk_limit(paneds);
    let planned = planned_limit(paneds);
    let limit = |h: &layout_fit::Handle| {
        // After a resize GTK still advertises the previous lock's range.
        if matches!(input, LandscapeBox::Saved(_)) {
            return planned(h);
        }
        let (lo, hi) = current(h)?;
        let (a, b) = planned(h).unwrap_or((lo, hi));
        let (lo, hi) = (a.max(lo), b.min(hi));
        Some(if lo <= hi { (lo, hi) } else { (a, b) })
    };
    let Some(band) = landscape_band_in_limits(&handles, dar, limit) else {
        return;
    };
    let Some((tw, th)) = layout_fit::first_fit_size((vw, vh), band, dar, q) else {
        return;
    };
    // A nearest-grid snap must not round the controlling edge beyond
    // the saved box. Allow growth only to reach a coupled lower bound.
    let root = root_surface_origin(paneds);
    let capped = |h: &layout_fit::Handle| {
        let (lo, hi) = limit(h)?;
        let cap = match h.orientation {
            Orientation::Horizontal => vw.max(band.min_w.max(band.min_h * dar).ceil()),
            Orientation::Vertical => vh.max(band.min_h.max(band.min_w / dar).ceil()),
        };
        let (a, b) = if h.video_in_start {
            (lo, hi.min(cap.max(lo)))
        } else {
            ((h.max - cap).min(hi).max(lo), hi)
        };
        // When the saved box is smaller than the lock minimum, its
        // first legal pixel may itself lie between grid points.
        let origin = match h.orientation {
            Orientation::Horizontal => root.0,
            Orientation::Vertical => root.1,
        };
        let offset = layout_fit::edge_offset(h, origin);
        Some(if ((offset + a) / q).ceil() <= ((offset + b) / q).floor() {
            (a, b)
        } else {
            (lo, hi)
        })
    };
    let r = write_grid_cell(video, paneds, &handles, tw, th, q, capped);
    let LandscapeBox::Current(grid) = input else {
        tracing::debug!(
            vw,
            vh,
            tw,
            th,
            dar,
            q,
            ne = r.ne,
            nb = r.nb,
            "fit video cell resize saved"
        );
        return;
    };
    tracing::info!(
        vw,
        vh,
        tw,
        th,
        dar,
        q,
        sx = grid.origin.0,
        sy = grid.origin.1,
        nx = r.nx,
        ny = r.ny,
        ne = r.ne,
        nb = r.nb,
        "fit video cell"
    );
}

/// Keep DAR while the user moves one video-path handle (mid-drag): the
/// other axis follows the dragged extent to 1 px, no grid snapping
/// ([`layout_fit::live_follow_size`]). At the panel / video min-size wall
/// both axes are written so the dragged handle stops. Release goes
/// through [`release_dar_drag`].
pub fn follow_dar_drag(
    moved_path: &NodePath,
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    dar: f64,
) {
    let handles = collect_handles(paneds, node);
    let Some(moved) = handles.iter().find(|h| h.path == *moved_path) else {
        return;
    };
    let limit = gtk_limit(paneds);
    let Some(band) = landscape_band_in_limits(&handles, dar, &limit) else {
        return;
    };
    let proposed = layout_fit::video_extent(moved);
    let Some((tw, th)) = layout_fit::live_follow_size(moved.orientation, proposed, band, dar)
    else {
        return;
    };
    let root = root_surface_origin(paneds);
    let positions = layout_fit::grid_positions_for_size(&handles, tw, th, root, 1.0, &limit);
    // Only write the dragged handle when it has gone past a bound.
    // Writing it every notify fights GTK's grab and jitters while held
    // still; the 1 px a wall clamp's rounding may push it back is left
    // to the follow axis. Release snaps it onto the grid.
    let past_bound = positions
        .iter()
        .find(|(p, _)| p == moved_path)
        .is_some_and(|(_, pos)| (f64::from(*pos) - moved.position).abs() > 1.0);
    let skip = if past_bound { None } else { Some(moved_path) };
    apply_positions(paneds, positions, skip);
    tracing::debug!(
        w = tw,
        h = th,
        dar,
        err_h = th - tw / dar,
        past_bound,
        "fit follow drag"
    );
}

/// Drag release in a landscape lock: the dragged handle goes to the
/// nearest grid position (≤ q − 1 px), the other axis follows that
/// extent at `dar`, and both handle edges land on the grid
/// ([`layout_fit::release_grid_size`]). Writes both handles in one go,
/// so the release is a single adjustment. Re-running it on the result is
/// a no-op.
pub(crate) fn release_dar_drag(
    moved_path: &NodePath,
    video: &gtk4::Widget,
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    dar: f64,
    q: f64,
) {
    let handles = collect_handles(paneds, node);
    let Some(moved) = handles.iter().find(|h| h.path == *moved_path) else {
        return;
    };
    let limit = gtk_limit(paneds);
    let Some(band) = landscape_band_in_limits(&handles, dar, &limit) else {
        return;
    };
    let root = root_surface_origin(paneds);
    let Some((tw, th)) = layout_fit::release_grid_size(moved, band, dar, root, q, &limit) else {
        return;
    };
    let r = write_grid_cell(video, paneds, &handles, tw, th, q, &limit);
    tracing::info!(
        tw,
        th,
        dar,
        q,
        nx = r.nx,
        ny = r.ny,
        ne = r.ne,
        nb = r.nb,
        "fit video cell release"
    );
}

fn landscape_band_in_limits(
    handles: &[layout_fit::Handle],
    dar: f64,
    limit: impl Fn(&layout_fit::Handle) -> Option<(f64, f64)>,
) -> Option<layout_fit::SizeBand> {
    let innermost = |o: Orientation| {
        handles
            .iter()
            .filter(|h| h.orientation == o)
            .max_by_key(|h| h.path.len())
    };
    let h = innermost(Orientation::Horizontal)?;
    let v = innermost(Orientation::Vertical)?;
    Some(layout_fit::band_within_limits(
        layout_fit::locked_band(h, v, dar),
        h,
        v,
        limit,
    ))
}

/// Keep the current video width and recompute height from `dar`. Used
/// when mpv's picture ratio disagrees with the API preview by more than
/// a grid step: unlike [`apply_fit_to_video_q`] this may grow or shrink.
/// The width starts from the grid-aligned cell, so a dragged odd width
/// (833) refits to an on-grid edge (832) instead of keeping it.
pub(crate) fn refit_keep_width_q(
    video: &gtk4::Widget,
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    dar: f64,
    q: f64,
    grid: layout_fit::GridCell,
) {
    let handles = collect_handles(paneds, node);
    let limit = gtk_limit(paneds);
    let Some(band) = landscape_band_in_limits(&handles, dar, &limit) else {
        return;
    };
    let proposed = grid.size.0;
    let Some((tw, th)) =
        layout_fit::follow_other_axis(Orientation::Horizontal, proposed, band, dar)
    else {
        return;
    };
    let r = write_grid_cell(video, paneds, &handles, tw, th, q, &limit);
    tracing::info!(
        tw,
        th,
        dar,
        q,
        nx = r.nx,
        ny = r.ny,
        ne = r.ne,
        nb = r.nb,
        "fit video cell keep-width"
    );
}

/// GtkPaned's position range as its next allocation computes it, from
/// the children's current minimum sizes along the split. Right after
/// [`apply_fit_limits`] changed the size requests for new extents,
/// `min/max-position` still hold the previous allocation's values (the
/// narrow window's lock); a refit planned against those is clamped off
/// the DAR.
fn planned_limit(
    paneds: &[(gtk4::Paned, NodePath)],
) -> impl Fn(&layout_fit::Handle) -> Option<(f64, f64)> {
    planned_limit_with_h_max(paneds, None, None)
}

fn planned_limit_with_h_max<'a>(
    paneds: &'a [(gtk4::Paned, NodePath)],
    h_path: Option<&'a NodePath>,
    override_h_max: Option<f64>,
) -> impl Fn(&layout_fit::Handle) -> Option<(f64, f64)> + 'a {
    move |h| {
        let (paned, _) = paneds.iter().find(|(_, p)| *p == h.path)?;
        usable_max_position(paned)?;
        let extent = if h_path.is_some_and(|p| *p == h.path)
            && let Some(m) = override_h_max.filter(|m| m.is_finite() && *m > 0.0)
        {
            m.round() as i32
        } else {
            children_extent(paned)?
        };
        let (start, end) = (paned.start_child()?, paned.end_child()?);
        let orientation = paned.orientation();
        let for_size = if orientation == gtk4::Orientation::Horizontal {
            paned.height()
        } else {
            paned.width()
        };
        let (start_min, ..) = start.measure(orientation, for_size);
        let (end_min, ..) = end.measure(orientation, for_size);
        let (min, max) = layout_fit::paned_position_limits(
            extent,
            start_min,
            end_min,
            paned.shrinks_start_child(),
            paned.shrinks_end_child(),
        );
        Some((f64::from(min), f64::from(max)))
    }
}

/// Landscape lock after the video cell or a video handle changed outside
/// a drag (window resize / maximize, fullscreen exit, a follow idle left
/// over after release). Call after [`apply_fit_limits`] for the current
/// extents. `moved` is the video handle that notified, if any
/// ([`layout_fit::resize_refit`]): a cell still at DAR only gets its
/// handle edges back on the grid; otherwise it refits at `dar` from the
/// moved axis (the width when none moved), the other axis follows and at
/// a band or GtkPaned wall the base axis is given back, so the cell
/// holds `dar` with both handle edges on the grid.
pub(crate) fn refit_landscape_after_resize(
    moved: Option<&NodePath>,
    video: &gtk4::Widget,
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    dar: f64,
    q: f64,
) {
    let handles = collect_handles(paneds, node);
    let innermost = |o: Orientation| {
        handles
            .iter()
            .filter(|h| h.orientation == o)
            .max_by_key(|h| h.path.len())
    };
    let (Some(h), Some(v)) = (
        innermost(Orientation::Horizontal),
        innermost(Orientation::Vertical),
    ) else {
        return;
    };
    let moved_axis = moved
        .and_then(|p| handles.iter().find(|x| x.path == *p))
        .map(|x| x.orientation);
    let (w, hh) = (layout_fit::video_extent(h), layout_fit::video_extent(v));
    let limit = planned_limit(paneds);
    match layout_fit::resize_refit(moved_axis, (w, hh), dar, q) {
        layout_fit::ResizeRefit::Realign => {
            let r = write_grid_cell(video, paneds, &handles, w, hh, q, &limit);
            tracing::debug!(w, h = hh, ne = r.ne, nb = r.nb, "fit realign edges");
        }
        layout_fit::ResizeRefit::FromAxis(axis) => {
            let base = if axis == Orientation::Horizontal {
                h
            } else {
                v
            };
            let band =
                layout_fit::band_within_limits(layout_fit::locked_band(h, v, dar), h, v, &limit);
            let root = root_surface_origin(paneds);
            let Some((tw, th)) = layout_fit::release_grid_size(base, band, dar, root, q, &limit)
            else {
                return;
            };
            let r = write_grid_cell(video, paneds, &handles, tw, th, q, &limit);
            // Debug: a window edge drag refits about once per frame.
            tracing::debug!(
                vw = w,
                vh = hh,
                tw,
                th,
                dar,
                q,
                ?axis,
                nx = r.nx,
                ny = r.ny,
                ne = r.ne,
                nb = r.nb,
                "fit video cell resize"
            );
        }
    }
}

/// Innermost horizontal video-path split's current `(video_extent, max)`.
pub(crate) fn innermost_horizontal_extent(
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
) -> Option<(f64, f64)> {
    let handles = collect_handles(paneds, node);
    let h = handles
        .iter()
        .filter(|h| h.orientation == Orientation::Horizontal)
        .max_by_key(|h| h.path.len())?;
    if !h.max.is_finite() || h.max <= 0.0 {
        return None;
    }
    let extent = layout_fit::video_extent(h);
    (extent.is_finite() && extent > 0.0).then_some((extent, h.max))
}

/// Innermost horizontal video-path `GtkPaned` (structural lookup; works even
/// before first allocation).
pub(crate) fn innermost_horizontal_paned(
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
) -> Option<gtk4::Paned> {
    paneds
        .iter()
        .filter(|(_, path)| {
            matches!(
                layout_fit::split_video_side(node, path),
                Some((Orientation::Horizontal, _))
            )
        })
        .max_by_key(|(_, path)| path.len())
        .map(|(paned, _)| paned.clone())
}

/// Landscape sidebar-transition frame anchored to a fixed horizontal sibling
/// width (`h.max - video_extent(h)`).
///
/// Intermediate frames (`snap_to_grid == false`) write plain rounded positions;
/// the final settled frame (`snap_to_grid == true`) snaps once onto the `q` grid.
/// When `override_h_max` is `Some`, plans against that pre-layout extent (used
/// during frame clock `UPDATE`). Returns `(settled_extent, effective_h_max)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn refit_landscape_anchored(
    video: &gtk4::Widget,
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    sibling_width: f64,
    override_h_max: Option<f64>,
    dar: f64,
    q: f64,
    snap_to_grid: bool,
) -> Option<(f64, f64)> {
    let mut handles = collect_handles(paneds, node);
    let h = handles
        .iter_mut()
        .filter(|h| h.orientation == Orientation::Horizontal)
        .max_by_key(|h| h.path.len())?;
    if let Some(m) = override_h_max.filter(|m| m.is_finite() && *m > 0.0) {
        h.max = m;
    }
    let h_path = h.path.clone();
    let h_in_start = h.video_in_start;
    let h_max = h.max;
    let limit = planned_limit_with_h_max(paneds, Some(&h_path), override_h_max);
    let root = root_surface_origin(paneds);
    let layout_fit::AnchoredLandscape {
        size: (tw, th),
        positions,
    } = layout_fit::anchored_landscape_positions_for_sibling(
        &handles,
        sibling_width,
        override_h_max,
        dar,
        root,
        q,
        snap_to_grid,
        &limit,
    )?;
    let pos_h = positions
        .iter()
        .find(|(p, _)| *p == h_path)
        .map(|(_, pos)| *pos)?;
    let settled_extent = if h_in_start {
        f64::from(pos_h)
    } else {
        h_max - f64::from(pos_h)
    };
    if snap_to_grid {
        let r = write_grid_cell(video, paneds, &handles, tw, th, q, &limit);
        tracing::debug!(
            tw,
            th,
            sibling_width,
            dar,
            q,
            settled_extent,
            h_max,
            nx = r.nx,
            ny = r.ny,
            ne = r.ne,
            nb = r.nb,
            "fit video cell sidebar settle"
        );
    } else {
        apply_positions(paneds, positions, None);
    }
    Some((settled_extent, h_max))
}

/// Horizontal split update for `FitMode::Off` anchored to a fixed horizontal
/// sibling width. Returns `(settled_extent, effective_h_max)`.
pub(crate) fn apply_horizontal_anchored(
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    sibling_width: f64,
    override_h_max: Option<f64>,
) -> Option<(f64, f64)> {
    let mut handles = collect_handles(paneds, node);
    let h = handles
        .iter_mut()
        .filter(|h| h.orientation == Orientation::Horizontal)
        .max_by_key(|h| h.path.len())?;
    if let Some(m) = override_h_max.filter(|m| m.is_finite() && *m > 0.0) {
        h.max = m;
    }
    let h_path = h.path.clone();
    let (path, pos, settled_extent, max) = if override_h_max.is_some() {
        let limit = planned_limit_with_h_max(paneds, Some(&h_path), override_h_max);
        layout_fit::anchored_horizontal_position_for_sibling(
            &handles,
            sibling_width,
            override_h_max,
            &limit,
        )?
    } else {
        let limit = gtk_limit(paneds);
        layout_fit::anchored_horizontal_position_for_sibling(&handles, sibling_width, None, &limit)?
    };
    apply_positions(paneds, vec![(path, pos)], None);
    Some((settled_extent, max))
}

/// After a user drag (any fit mode): move the dragged handle by at most
/// `q − 1` px so the video edge it bounds lands on the grid, inside
/// GtkPaned's own min/max position. Handles off the video path or
/// shadowed by a deeper handle on the same side are left alone. Runs
/// after GtkPaned's own `drag-end` (it is no longer panning). Returns
/// whether it wrote.
pub fn snap_dragged_handle(
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    video: &gtk4::Widget,
    path: &NodePath,
    q: f64,
) -> bool {
    let on_path: Vec<layout_fit::Handle> = collect_handles(paneds, node)
        .into_iter()
        .filter(|h| {
            paneds
                .iter()
                .find(|(_, p)| *p == h.path)
                .is_some_and(|(paned, _)| video.is_ancestor(paned))
        })
        .collect();
    let Some(h) = layout_fit::edge_handles(&on_path)
        .into_iter()
        .find(|h| h.path == *path)
    else {
        return false;
    };
    let Some((paned, _)) = paneds.iter().find(|(_, p)| p == path) else {
        return false;
    };
    let Some((lo, hi)) = gtk_limit(paneds)(h) else {
        return false;
    };
    let origin = widget_surface_origin(paned.upcast_ref());
    let paned_surface = if h.orientation == Orientation::Horizontal {
        origin.0
    } else {
        origin.1
    };
    // `edge_offset` measured from this paned's own surface origin.
    let offset = layout_fit::edge_offset(h, paned_surface - h.origin);
    let Some(pos) = layout_fit::grid_position(offset, h.position, lo, hi, q) else {
        return false;
    };
    if pos == paned.position() {
        return false;
    }
    tracing::debug!(
        ?path,
        from = paned.position(),
        to = pos,
        "drag release grid snap"
    );
    paned.set_position(pos);
    true
}

/// Snap the portrait video cell to `dar` (cap if the picture is too
/// wide). Writes GTK `position` only; outer handle first.
#[cfg(test)]
pub fn apply_portrait_fit(
    video: &gtk4::Widget,
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    dar: f64,
    saved: Option<&FitLimits>,
) -> Option<layout_fit::PortraitFit> {
    let q = snap_quantum_of(video);
    let vh = video_grid_cell(video, q).size.1.max(1.0);
    apply_portrait_fit_q(video, paneds, node, dar, vh, q, saved)
}

pub(crate) fn apply_portrait_fit_q(
    video: &gtk4::Widget,
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    dar: f64,
    cell_h: f64,
    q: f64,
    saved: Option<&FitLimits>,
) -> Option<layout_fit::PortraitFit> {
    let handles = collect_handles(paneds, node);
    let (left, right) = layout_fit::portrait_edges(&handles);
    let span = layout_fit::portrait_span(left, right)?;
    let (left_sib, right_sib) = portrait_sibling_mins(paneds, left, right, saved);
    let (left_min, right_min) =
        layout_fit::portrait_band_mins_with_siblings(left, right, left_sib, right_sib);
    let share = layout_fit::leftover_share(left, right);
    let (sx, _) = paneds
        .iter()
        .find(|(_, p)| p.is_empty())
        .map(|(p, _)| widget_surface_origin(p.upcast_ref()))
        .unwrap_or_else(|| widget_surface_origin(video));
    let fit = layout_fit::portrait_fit(span, cell_h, dar, q, left_min, right_min, share)?;
    let fit = layout_fit::snap_portrait_cell(fit, span, sx, q, left_min, right_min);
    tracing::info!(
        cell_h,
        left_x = fit.left_x,
        width = fit.width,
        capped = fit.capped,
        dar,
        q,
        sx,
        "portrait fit video cell"
    );
    apply_positions(
        paneds,
        layout_fit::portrait_positions(left, right, fit),
        None,
    );
    Some(fit)
}

/// Slide the portrait cell while a user drags one edge. `locked_width`
/// is the cell from the last fit, not the live allocation (the dragged
/// handle has already moved, which would shrink the live width).
/// Returns whether this path is a portrait edge that was followed.
pub fn follow_portrait_drag(
    moved_path: &NodePath,
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    locked_width: f64,
    saved: Option<&FitLimits>,
) -> bool {
    follow_portrait_drag_q(
        moved_path,
        paneds,
        node,
        locked_width,
        snap_quantum_of_paneds(paneds),
        saved,
    )
}

pub(crate) fn follow_portrait_drag_q(
    moved_path: &NodePath,
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    locked_width: f64,
    q: f64,
    saved: Option<&FitLimits>,
) -> bool {
    let handles = collect_handles(paneds, node);
    let (left, right) = layout_fit::portrait_edges(&handles);
    let (Some(left_h), Some(right_h)) = (left, right) else {
        return false;
    };
    let Some(span) = layout_fit::portrait_span(left, right) else {
        return false;
    };
    if !locked_width.is_finite() || locked_width <= 0.0 {
        return false;
    }
    let moved_is_left = left_h.path == *moved_path;
    let proposed_left_x = if moved_is_left {
        layout_fit::video_near(left_h)
    } else if right_h.path == *moved_path {
        right_h.origin + right_h.position - locked_width
    } else {
        return false;
    };
    let current = layout_fit::PortraitFit {
        left_x: if moved_is_left {
            right_h.origin + right_h.position - locked_width
        } else {
            layout_fit::video_near(left_h)
        },
        width: locked_width,
        capped: false,
    };
    let (sx, _) = root_surface_origin(paneds);
    let (left_sib, right_sib) = portrait_sibling_mins(paneds, left, right, saved);
    let (left_min, right_min) =
        layout_fit::portrait_band_mins_with_siblings(left, right, left_sib, right_sib);
    let next = layout_fit::grid_portrait_translate(
        span,
        current,
        proposed_left_x,
        left_min,
        right_min,
        sx,
        q,
    );
    // Fallback (Xvfb 2026-10-29): write both edges, including the one
    // GTK just moved, so the translated cell lands in this layout.
    apply_positions(
        paneds,
        layout_fit::portrait_positions(left, right, next),
        None,
    );
    true
}

fn collect_handles(paneds: &[(gtk4::Paned, NodePath)], node: &Node) -> Vec<layout_fit::Handle> {
    let root = paneds
        .iter()
        .find(|(_, p)| p.is_empty())
        .map(|(p, _)| p.clone().upcast::<gtk4::Widget>());
    let mut handles = Vec::new();
    for (paned, path) in paneds {
        let Some(max) = usable_max_position(paned) else {
            continue;
        };
        let Some((orientation, start)) = layout_fit::split_video_side(node, path) else {
            continue;
        };
        let origin = root
            .as_ref()
            .and_then(|r| paned.compute_point(r, &graphene::Point::new(0.0, 0.0)))
            .map(|p| {
                if orientation == Orientation::Horizontal {
                    f64::from(p.x())
                } else {
                    f64::from(p.y())
                }
            })
            .unwrap_or(0.0);
        handles.push(layout_fit::Handle {
            path: path.clone(),
            orientation,
            video_in_start: layout_fit::contains_video(start),
            position: f64::from(paned.position()),
            max: f64::from(children_extent(paned).unwrap_or(max)),
            origin,
            handle: f64::from(paned_handle_extent(paned)),
        });
    }
    handles
}

fn root_surface_origin(paneds: &[(gtk4::Paned, NodePath)]) -> (f64, f64) {
    paneds
        .iter()
        .find(|(_, p)| p.is_empty())
        .map(|(p, _)| widget_surface_origin(p.upcast_ref()))
        .unwrap_or((0.0, 0.0))
}

/// Space both children share along the split axis. Equals `max-position`
/// until [`apply_fit_limits`] gives the sibling a min size, which lowers
/// `max-position`; ratios must keep using the full extent.
fn children_extent(paned: &gtk4::Paned) -> Option<i32> {
    let start = paned.start_child()?;
    let end = paned.end_child()?;
    if !start.is_child_visible() || !end.is_child_visible() {
        return None;
    }
    let sum = match paned.orientation() {
        gtk4::Orientation::Horizontal => start.width() + end.width(),
        _ => start.height() + end.height(),
    };
    (sum > 0).then_some(sum)
}

/// GtkPaned's own handle-drag gestures (pointer drag and touch pan,
/// which subclasses GestureDrag).
pub fn paned_drag_gestures(paned: &gtk4::Paned) -> Vec<gtk4::GestureDrag> {
    let controllers = paned.observe_controllers();
    (0..controllers.n_items())
        .filter_map(|i| controllers.item(i))
        .filter_map(|o| o.downcast::<gtk4::GestureDrag>().ok())
        .collect()
}

/// Size requests and shrink/resize flags changed by [`apply_fit_limits`]
/// / [`apply_portrait_limits`].
#[derive(Default)]
pub struct FitLimits {
    requests: Vec<(gtk4::Widget, i32, i32)>,
    shrink: Vec<(gtk4::Paned, bool, bool)>,
    resize: Vec<(gtk4::Paned, bool, bool)>,
}

/// Measure the sibling child's own minimum extent along `paned`'s split
/// axis without counting any size request we previously wrote into
/// `saved`. Restores the current size request right after measuring so
/// callers observe no side effect and repeated calls never tighten
/// monotonically.
fn natural_sibling_min(
    paneds: &[(gtk4::Paned, NodePath)],
    handle: &layout_fit::Handle,
    saved: Option<&FitLimits>,
) -> f64 {
    let Some((paned, _)) = paneds.iter().find(|(_, p)| *p == handle.path) else {
        return 0.0;
    };
    let sibling = if handle.video_in_start {
        paned.end_child()
    } else {
        paned.start_child()
    };
    let Some(sibling) = sibling else {
        return 0.0;
    };
    let orientation = paned.orientation();
    let for_size = match orientation {
        gtk4::Orientation::Horizontal => {
            let h = paned.height();
            if h > 0 { h } else { -1 }
        }
        _ => {
            let w = paned.width();
            if w > 0 { w } else { -1 }
        }
    };
    let saved_orig = saved.and_then(|s| {
        s.requests
            .iter()
            .find(|(w, _, _)| w == &sibling)
            .map(|(_, w, h)| (*w, *h))
    });
    let current = sibling.size_request();
    let cur_axis = if orientation == gtk4::Orientation::Horizontal {
        current.0
    } else {
        current.1
    };
    let floor = layout_fit::SIBLING_MIN.ceil() as i32;
    // Only swap back to the original size request when our own request
    // inflated this axis above `SIBLING_MIN` (every caller takes
    // `SIBLING_MIN.max(result)`), avoiding redundant `queue_resize` calls
    // on normal 180px siblings during portrait drags or lock refreshes.
    let swapped = cur_axis > floor
        && saved_orig.is_some_and(|(ow, oh)| {
            let orig_axis = if orientation == gtk4::Orientation::Horizontal {
                ow
            } else {
                oh
            };
            orig_axis < cur_axis
        });
    if let Some((ow, oh)) = saved_orig
        && swapped
    {
        sibling.set_size_request(ow, oh);
    }
    let (min, ..) = sibling.measure(orientation, for_size);
    if swapped {
        sibling.set_size_request(current.0, current.1);
    }
    f64::from(min.max(0))
}

fn portrait_sibling_mins(
    paneds: &[(gtk4::Paned, NodePath)],
    left: Option<&layout_fit::Handle>,
    right: Option<&layout_fit::Handle>,
    saved: Option<&FitLimits>,
) -> (f64, f64) {
    let side = |h: Option<&layout_fit::Handle>| {
        h.map_or(0.0, |h| {
            layout_fit::SIBLING_MIN.max(natural_sibling_min(paneds, h, saved))
        })
    };
    (side(left), side(right))
}

/// While "fit to video" is locked, turn the DAR band into min sizes on
/// both children of the innermost split per axis, with the sibling's
/// `shrink` off. GtkPaned clamps a drag to `min/max-position`, which come
/// from those min sizes, so the handle stops at the edge instead of being
/// pushed back after it went past (the cell stretched until release).
/// Idempotent; only writes when a value changes. Undo with
/// [`restore_fit_limits`].
pub fn apply_fit_limits(
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    dar: f64,
    saved: &mut FitLimits,
) {
    apply_fit_limits_inner(paneds, node, dar, saved, None);
}

/// Same as [`apply_fit_limits`], but uses `target_h_max` as the innermost
/// horizontal split extent so pre-layout `UPDATE` updates do not leave stale
/// sibling `width_request` constraints for the upcoming `LAYOUT`.
pub fn apply_fit_limits_for_h_max(
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    dar: f64,
    saved: &mut FitLimits,
    target_h_max: f64,
) {
    apply_fit_limits_inner(paneds, node, dar, saved, Some(target_h_max));
}

fn apply_fit_limits_inner(
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    dar: f64,
    saved: &mut FitLimits,
    override_h_max: Option<f64>,
) {
    let mut handles = collect_handles(paneds, node);
    if let Some(m) = override_h_max.filter(|m| m.is_finite() && *m > 0.0)
        && let Some(h) = handles
            .iter_mut()
            .filter(|h| h.orientation == Orientation::Horizontal)
            .max_by_key(|h| h.path.len())
    {
        h.max = m;
    }
    let innermost = |o: Orientation| {
        handles
            .iter()
            .filter(|h| h.orientation == o)
            .max_by_key(|h| h.path.len())
    };
    let (Some(h), Some(v)) = (
        innermost(Orientation::Horizontal),
        innermost(Orientation::Vertical),
    ) else {
        return;
    };
    let h_sib_min = layout_fit::SIBLING_MIN.max(natural_sibling_min(paneds, h, Some(saved)));
    let v_sib_min = layout_fit::SIBLING_MIN.max(natural_sibling_min(paneds, v, Some(saved)));
    let Some(limits) = layout_fit::locked_limits_with_mins(h, v, dar, h_sib_min, v_sib_min) else {
        return;
    };
    for (handle, limit) in [h, v].into_iter().zip(limits) {
        let Some((paned, _)) = paneds.iter().find(|(_, p)| *p == handle.path) else {
            continue;
        };
        let (Some(start), Some(end)) = (paned.start_child(), paned.end_child()) else {
            continue;
        };
        let (video, sibling) = if handle.video_in_start {
            (start, end)
        } else {
            (end, start)
        };
        if !saved.shrink.iter().any(|(p, _, _)| p == paned) {
            saved.shrink.push((
                paned.clone(),
                paned.shrinks_start_child(),
                paned.shrinks_end_child(),
            ));
        }
        if handle.video_in_start {
            paned.set_shrink_end_child(false);
        } else {
            paned.set_shrink_start_child(false);
        }
        let horizontal = handle.orientation == Orientation::Horizontal;
        set_min_extent(&video, horizontal, limit.video_min, saved);
        set_min_extent(&sibling, horizontal, limit.sibling_min, saved);
    }
}

/// Portrait lock: sibling mins are at least [`layout_fit::SIBLING_MIN`] (or
/// the sibling's natural minimum if larger), both children `shrink=false`,
/// two-edge video min is 1 (cell held by write-back + resize flags; see
/// `portrait_limits`). Undo with [`restore_fit_limits`].
pub fn apply_portrait_limits(
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    saved: &mut FitLimits,
) {
    let handles = collect_handles(paneds, node);
    let (left, right) = layout_fit::portrait_edges(&handles);
    let Some(span) = layout_fit::portrait_span(left, right) else {
        return;
    };
    let Some(fit) = layout_fit::current_portrait_fit(left, right, span) else {
        return;
    };
    let (left_min, right_min) = portrait_sibling_mins(paneds, left, right, Some(saved));
    let limits = layout_fit::portrait_limits(left, right, span, fit, left_min, right_min);
    for (path, limit) in limits {
        let Some(handle) = handles.iter().find(|h| h.path == path) else {
            continue;
        };
        let Some((paned, _)) = paneds.iter().find(|(_, p)| *p == path) else {
            continue;
        };
        let (Some(start), Some(end)) = (paned.start_child(), paned.end_child()) else {
            continue;
        };
        let (video, sibling) = if handle.video_in_start {
            (start, end)
        } else {
            (end, start)
        };
        if !saved.shrink.iter().any(|(p, _, _)| p == paned) {
            saved.shrink.push((
                paned.clone(),
                paned.shrinks_start_child(),
                paned.shrinks_end_child(),
            ));
        }
        paned.set_shrink_start_child(false);
        paned.set_shrink_end_child(false);
        // Both-resize keeps the handle *ratio* in GtkPaned even with
        // position-set (gtk_paned_compute_position). Extra from the
        // outer handle would then eat the video cell. Sibling stays
        // put; extra goes to the video child.
        if !saved.resize.iter().any(|(p, _, _)| p == paned) {
            saved.resize.push((
                paned.clone(),
                paned.resizes_start_child(),
                paned.resizes_end_child(),
            ));
        }
        if handle.video_in_start {
            paned.set_resize_start_child(true);
            paned.set_resize_end_child(false);
        } else {
            paned.set_resize_start_child(false);
            paned.set_resize_end_child(true);
        }
        set_min_extent(&video, true, limit.video_min, saved);
        set_min_extent(&sibling, true, limit.sibling_min, saved);
    }
}

fn set_min_extent(widget: &gtk4::Widget, horizontal: bool, min: i32, saved: &mut FitLimits) {
    let (w, h) = widget.size_request();
    if !saved.requests.iter().any(|(x, _, _)| x == widget) {
        saved.requests.push((widget.clone(), w, h));
    }
    let next = if horizontal { (min, h) } else { (w, min) };
    if next != (w, h) {
        widget.set_size_request(next.0, next.1);
    }
}

fn set_min_size(widget: &gtk4::Widget, min_w: i32, min_h: i32, saved: &mut FitLimits) {
    let (w, h) = widget.size_request();
    if !saved.requests.iter().any(|(x, _, _)| x == widget) {
        saved.requests.push((widget.clone(), w, h));
    }
    if (min_w, min_h) != (w, h) {
        widget.set_size_request(min_w, min_h);
    }
}

/// Unlocked floors (R10): video cell ≥ [`layout_fit::VIDEO_UNLOCKED_MIN`]
/// on both axes, adjacent siblings ≥ [`layout_fit::SIBLING_MIN`] along
/// the split, both children `shrink=false`. Detail page only; the layout
/// editor never calls this. Undo with [`restore_fit_limits`].
pub fn apply_unlocked_limits(
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    video: &gtk4::Widget,
    saved: &mut FitLimits,
) {
    let floor = layout_fit::VIDEO_UNLOCKED_MIN.ceil().max(1.0) as i32;
    set_min_size(video, floor, floor, saved);
    for (paned, path) in paneds {
        let paned_w = paned.clone().upcast::<gtk4::Widget>();
        if !video.is_ancestor(&paned_w) {
            continue;
        }
        let Some((orientation, start)) = layout_fit::split_video_side(node, path) else {
            continue;
        };
        let (Some(sc), Some(ec)) = (paned.start_child(), paned.end_child()) else {
            continue;
        };
        let sibling = if layout_fit::contains_video(start) {
            ec
        } else {
            sc
        };
        if !saved.shrink.iter().any(|(p, _, _)| p == paned) {
            saved.shrink.push((
                paned.clone(),
                paned.shrinks_start_child(),
                paned.shrinks_end_child(),
            ));
        }
        paned.set_shrink_start_child(false);
        paned.set_shrink_end_child(false);
        let horizontal = orientation == Orientation::Horizontal;
        let floor = layout_fit::SIBLING_MIN.ceil().max(0.0) as i32;
        let (orig_w, orig_h) = sibling.size_request();
        let effective = if horizontal {
            floor.max(orig_w)
        } else {
            floor.max(orig_h)
        };
        set_min_extent(&sibling, horizontal, effective, saved);
    }
}

/// Redistribute leftover while keeping the locked portrait width.
pub fn apply_portrait_keep_width(
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    locked_width: f64,
    saved: Option<&FitLimits>,
) {
    apply_portrait_keep_width_q(
        paneds,
        node,
        locked_width,
        snap_quantum_of_paneds(paneds),
        saved,
    );
}

pub(crate) fn apply_portrait_keep_width_q(
    paneds: &[(gtk4::Paned, NodePath)],
    node: &Node,
    locked_width: f64,
    q: f64,
    saved: Option<&FitLimits>,
) {
    let handles = collect_handles(paneds, node);
    let (left, right) = layout_fit::portrait_edges(&handles);
    let Some(span) = layout_fit::portrait_span(left, right) else {
        return;
    };
    let (left_sib, right_sib) = portrait_sibling_mins(paneds, left, right, saved);
    let (left_min, right_min) =
        layout_fit::portrait_band_mins_with_siblings(left, right, left_sib, right_sib);
    let share = layout_fit::leftover_share(left, right);
    let (sx, _) = root_surface_origin(paneds);
    let Some(fit) =
        layout_fit::grid_portrait_place(span, locked_width, left_min, right_min, share, sx, q)
    else {
        return;
    };
    apply_positions(
        paneds,
        layout_fit::portrait_positions(left, right, fit),
        None,
    );
}

/// Undo [`apply_fit_limits`].
pub fn restore_fit_limits(saved: &mut FitLimits) {
    for (widget, w, h) in saved.requests.drain(..) {
        widget.set_size_request(w, h);
    }
    for (paned, start, end) in saved.shrink.drain(..) {
        paned.set_shrink_start_child(start);
        paned.set_shrink_end_child(end);
    }
    for (paned, start, end) in saved.resize.drain(..) {
        paned.set_resize_start_child(start);
        paned.set_resize_end_child(end);
    }
}

fn apply_positions(
    paneds: &[(gtk4::Paned, NodePath)],
    positions: Vec<(NodePath, i32)>,
    skip: Option<&NodePath>,
) {
    for (path, pos) in positions {
        if skip.is_some_and(|s| *s == path) {
            continue;
        }
        let Some((paned, _)) = paneds.iter().find(|(_, p)| *p == path) else {
            continue;
        };
        if usable_max_position(paned).is_none() {
            continue;
        }
        if paned.position() == pos {
            continue;
        }
        paned.set_position(pos);
    }
}

/// Requested position and the position possible in this allocation.
pub(crate) fn ratio_position(paned: &gtk4::Paned, ratio: f64) -> Option<(i32, i32)> {
    let max = usable_max_position(paned)?;
    let base = ratio_base(paned).unwrap_or(max);
    let requested = layout_fit::position_for_ratio(ratio, base);
    Some((
        requested,
        requested.clamp(paned.min_position().clamp(0, max), max),
    ))
}

/// GtkPaned can deny a capture-phase press and emit a nested end
/// before our begin handler. Only an accepted touch may wait for claim.
pub(crate) fn drag_recognized(g: &gtk4::GestureDrag) -> bool {
    g.is_recognized()
        && g.current_sequence()
            .is_none_or(|seq| g.sequence_state(&seq) == gtk4::EventSequenceState::Claimed)
}

/// Convert `ratio` to a pixel position the first time the paned has a
/// size. Later resizes and program writes are left alone; only a user
/// drag on the detail page writes ratios back, through [`ratio_base`] /
/// [`current_ratios`], which use the same base as this function.
///
/// The base is the split extent (both children, no handle), not
/// `max-position`: on the detail page the unlocked floors and fit limits
/// make `max-position` smaller by the end child's min size, and a later
/// fit lock changes it again. The extent is also what the fit band
/// ([`layout_fit::RATIO_MIN`]–`MAX` of `children_extent`) uses, so a
/// handle dragged anywhere inside that band reopens at the same pixel.
/// GtkPaned would clamp to `min/max-position`; we clamp first because the
/// write below happens inside its allocation (see next paragraph).
///
/// A placeholder position is set before the first allocation. Without it
/// GtkPaned's first `calc_position` (no `position_set`) splits by min
/// requests; the video's is 0, so the video side gets position 0 and
/// `child_visible=false`. The ratio is then written from the
/// `max-position` notify, which GtkPaned emits from inside that same
/// `size_allocate`: the new position sizes the children, but the
/// `queue_allocate` it issues is dropped when the allocation ends, so
/// `calc_position` never runs again and the video subtree stays unmapped
/// (detail re-entry black video). Deferring the write to an idle instead
/// shows one frame with the other panel in the video cell.
fn apply_ratio_once(paned: &gtk4::Paned, ratio: f64) {
    // Any non-zero value: with `position_set` and no previous allocation
    // GtkPaned only clamps it, so both children stay child-visible.
    if !paned.is_position_set() {
        paned.set_position(1);
    }
    let applied = Rc::new(Cell::new(false));
    let handlers: Rc<RefCell<Vec<glib::SignalHandlerId>>> = Rc::new(RefCell::new(Vec::new()));
    let apply = {
        let applied = Rc::clone(&applied);
        let handlers = Rc::clone(&handlers);
        move |p: &gtk4::Paned| {
            if applied.get() {
                return;
            }
            let Some((_, pos)) = ratio_position(p, ratio) else {
                return;
            };
            applied.set(true);
            p.set_position(pos);
            for id in handlers.borrow_mut().drain(..) {
                p.disconnect(id);
            }
        }
    };
    let id_max = paned.connect_notify_local(Some("max-position"), {
        let apply = apply.clone();
        move |p, _| apply(p)
    });
    let id_map = paned.connect_map({
        let apply = apply.clone();
        move |p| apply(p)
    });
    *handlers.borrow_mut() = vec![id_max, id_map];
    apply(paned);
}

/// Ratio base of a split: its length along the axis minus the handle,
/// i.e. the space GtkPaned shares between both children. Independent of
/// child min sizes, so unlocked floors and fit limits do not move it.
/// Valid inside GtkPaned's own `size_allocate` (the widget size is
/// stored before the vfunc runs). `None` until allocated or while a
/// child is hidden (no handle then).
pub fn ratio_base(paned: &gtk4::Paned) -> Option<i32> {
    let start = paned.start_child()?;
    let end = paned.end_child()?;
    if !start.is_visible() || !end.is_visible() {
        return None;
    }
    let orientation = paned.orientation();
    let size = match orientation {
        gtk4::Orientation::Horizontal => paned.width(),
        _ => paned.height(),
    };
    let mut handle = 0;
    let mut child = paned.first_child();
    while let Some(c) = child {
        if c != start && c != end {
            // GtkPaned sizes its handle by the natural size.
            handle = c.measure(orientation, -1).1;
        }
        child = c.next_sibling();
    }
    let extent = size - handle;
    (extent > 0).then_some(extent)
}

/// Ratios of every split whose both children are visible, for the drag
/// write-back. Splits with a truly hidden child (fullscreen siblings or a
/// hidden single-part `parts` panel) are skipped; non-video side splits
/// dragged all the way to the edge (`child_visible == false` while
/// `is_visible() == true`) still persist, clamped to `RATIO_MIN..=RATIO_MAX`.
pub fn current_ratios(paneds: &[(gtk4::Paned, NodePath)]) -> Vec<(NodePath, f64)> {
    paneds
        .iter()
        .filter_map(|(paned, path)| {
            let (start, end) = (paned.start_child()?, paned.end_child()?);
            if !start.is_visible() || !end.is_visible() {
                return None;
            }
            let ratio = layout_fit::ratio_for_position(paned.position(), ratio_base(paned)?)?;
            Some((path.clone(), ratio))
        })
        .collect()
}

/// Hide every sibling of the video along `video_path`. Returns the widgets
/// whose visibility was changed together with the previous value, so
/// [`restore_siblings`] can put them back. Does not reparent.
pub fn hide_non_video_siblings(video_path: &[gtk4::Widget]) -> Vec<(gtk4::Widget, bool)> {
    let mut hidden = Vec::new();
    for pair in video_path.windows(2) {
        let parent = &pair[0];
        let child = &pair[1];
        let mut sibling = parent.first_child();
        while let Some(node) = sibling {
            sibling = node.next_sibling();
            if node == *child {
                continue;
            }
            hidden.push((node.clone(), node.is_visible()));
            node.set_visible(false);
        }
    }
    hidden
}

/// Restore visibility saved by [`hide_non_video_siblings`].
pub fn restore_siblings(saved: Vec<(gtk4::Widget, bool)>) {
    for (widget, visible) in saved {
        widget.set_visible(visible);
    }
}

/// Show or hide a panel that may sit in a `ViewStack`. Empty parts hide
/// their tab page; a split sibling then fills the paned.
pub fn set_panel_visible(widget: &gtk4::Widget, visible: bool) {
    widget.set_visible(visible);
    let Some(parent) = widget.parent() else {
        return;
    };
    let Ok(stack) = parent.downcast::<adw::ViewStack>() else {
        return;
    };
    stack.page(widget).set_visible(visible);
    if visible {
        return;
    }
    if stack.visible_child().as_ref() != Some(widget) {
        return;
    }
    let pages = stack.pages();
    for i in 0..pages.n_items() {
        let Some(page) = pages.item(i).and_downcast::<adw::ViewStackPage>() else {
            continue;
        };
        if !page.is_visible() {
            continue;
        }
        let child = page.child();
        if child == *widget {
            continue;
        }
        stack.set_visible_child(&child);
        break;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    use gtk4::gdk;

    use crate::layout_config::{DetailLayout, Node, PanelId, default_landscape, default_portrait};
    use crate::widgets::video_offload;

    struct LabelFactory;

    impl PanelFactory for LabelFactory {
        fn create(&self, id: PanelId) -> gtk4::Widget {
            gtk4::Label::new(Some(id.id())).upcast()
        }
    }

    fn init() -> bool {
        adw::init().is_ok()
    }

    // GTK tests need a display (and must not run on a worker thread).
    // Xvfb: GDK_BACKEND=x11 cargo test -p bilinux layout_build -- --ignored --test-threads=1

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn apply_ratio_once_skips_unallocated_max() {
        assert!(init());
        let paned = gtk4::Paned::new(gtk4::Orientation::Horizontal);
        paned.set_start_child(Some(&gtk4::Label::new(Some("a"))));
        paned.set_end_child(Some(&gtk4::Label::new(Some("b"))));
        assert_eq!(paned.max_position(), i32::MAX);
        assert!(usable_max_position(&paned).is_none());
        apply_ratio_once(&paned, 0.7);
        // Only the non-zero placeholder: the ratio needs a real max.
        assert!(paned.is_position_set());
        assert_eq!(paned.position(), 1);
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn paned_exposes_its_drag_gestures() {
        assert!(init());
        let paned = gtk4::Paned::new(gtk4::Orientation::Horizontal);
        assert_eq!(paned_drag_gestures(&paned).len(), 2);
    }

    #[test]
    fn panel_icons_are_bundled_and_non_empty() {
        for id in PanelId::ALL {
            let icon = panel_icon(id);
            assert!(!icon.is_empty(), "{id:?} has empty icon");
            assert!(
                crate::icons::ALL.contains(&icon),
                "{id:?} icon {icon:?} missing from icons::ALL"
            );
        }
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn default_tree_is_paned_with_tabs() {
        assert!(init());
        let built = build(&DetailLayout::default().root, &LabelFactory, None);
        let paned = built
            .root
            .downcast::<gtk4::Paned>()
            .expect("default root is a Paned");
        assert_eq!(paned.orientation(), gtk4::Orientation::Horizontal);
        assert!(!paned.is_wide_handle());
        assert!(paned.has_css_class(crate::theme::PANEL_PANED));
        assert!(paned.resizes_start_child());
        assert!(paned.resizes_end_child());
        assert!(!paned.shrinks_start_child());
        assert!(paned.shrinks_end_child());
        let start = paned.start_child().expect("start");
        let label = start.downcast::<gtk4::Label>().expect("video label");
        assert_eq!(label.label().as_str(), "video");
        let end = paned.end_child().expect("end");
        let column = end.downcast::<gtk4::Box>().expect("tabs column");
        assert!(column.has_css_class(crate::theme::PANEL_SURFACE));
        let tab_bar = column
            .first_child()
            .expect("tab bar")
            .downcast::<gtk4::Box>()
            .expect("tab bar box");
        assert!(tab_bar.has_css_class(crate::theme::PANEL_TABS));
        let switcher = tab_bar
            .first_child()
            .expect("switcher")
            .downcast::<adw::ViewSwitcher>()
            .expect("view switcher");
        assert_eq!(switcher.halign(), gtk4::Align::Fill);
        assert!(switcher.hexpands());
        let stack = tab_bar
            .next_sibling()
            .expect("stack")
            .downcast::<adw::ViewStack>()
            .expect("view stack");
        assert_eq!(stack.pages().n_items(), 4);

        // Verify ViewSwitcher fills tab_bar inner width and tab buttons share equal widths.
        let win = gtk4::Window::builder()
            .default_width(1280)
            .default_height(720)
            .child(&paned)
            .build();
        win.present();
        let ctx = gtk4::glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(120);
        while std::time::Instant::now() < deadline {
            while ctx.pending() {
                ctx.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let bar_inner_w = tab_bar.width();
        let sw_w = switcher.width();
        assert!(
            (sw_w - bar_inner_w).abs() <= 2,
            "ViewSwitcher must fill tab_bar ({sw_w} vs {bar_inner_w})"
        );
        let mut btn_widths = Vec::new();
        let mut c = switcher.first_child();
        while let Some(child) = c {
            if child.is::<gtk4::ToggleButton>() && child.is_visible() {
                btn_widths.push(child.width());
            }
            c = child.next_sibling();
        }
        assert_eq!(btn_widths.len(), 4, "expected 4 visible tab buttons");
        let min_bw = *btn_widths.iter().min().expect("min");
        let max_bw = *btn_widths.iter().max().expect("max");
        assert!(
            max_bw - min_bw <= 1,
            "tab buttons must share equal width: {btn_widths:?}"
        );
        win.destroy();
        for id in [
            PanelId::Intro,
            PanelId::Parts,
            PanelId::Comments,
            PanelId::Related,
        ] {
            let page = built.tab_pages.get(&id).expect("tab page");
            assert!(page.child().has_css_class(crate::theme::IN_TABS));
            let icon = page.icon_name();
            assert_eq!(
                icon.as_deref(),
                Some(panel_icon(id)),
                "{id:?} tab page icon mismatch"
            );
            assert!(
                !icon.as_deref().unwrap_or_default().is_empty(),
                "{id:?} tab page icon must be non-empty"
            );
        }
        assert_eq!(built.video_path.len(), 2);
        assert_eq!(
            built.video_path[0],
            paned.upcast_ref::<gtk4::Widget>().clone()
        );
        assert_eq!(built.paneds.len(), 1);
        assert!(built.paneds[0].1.is_empty());
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn vertical_split_sets_orientation() {
        assert!(init());
        let node = Node::Split {
            orientation: Orientation::Vertical,
            ratio: 0.6,
            start: Box::new(Node::Panel(PanelId::Video)),
            end: Box::new(Node::Panel(PanelId::Comments)),
        };
        let built = build(&node, &LabelFactory, None);
        let paned = built.root.downcast::<gtk4::Paned>().expect("paned");
        assert_eq!(paned.orientation(), gtk4::Orientation::Vertical);
        assert!(!paned.shrinks_start_child());
        assert!(paned.shrinks_end_child());
        assert!(built.tab_pages.is_empty());
        assert_eq!(built.video_path.len(), 2);
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn video_alone_has_trivial_path() {
        assert!(init());
        let built = build(&Node::Panel(PanelId::Video), &LabelFactory, None);
        assert!(built.root.is::<gtk4::Label>());
        assert_eq!(built.video_path.len(), 1);
        assert!(built.tab_pages.is_empty());
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn tabs_skip_video() {
        assert!(init());
        let node = Node::Tabs(vec![PanelId::Video, PanelId::Intro]);
        let built = build(&node, &LabelFactory, None);
        let column = built.root.downcast::<gtk4::Box>().expect("column");
        let stack = column
            .last_child()
            .expect("stack")
            .downcast::<adw::ViewStack>()
            .expect("stack");
        assert_eq!(stack.pages().n_items(), 1);
        assert!(built.video_path.is_empty());
        let intro_page = built.tab_pages.get(&PanelId::Intro).expect("intro tab");
        assert_eq!(
            intro_page.icon_name().as_deref(),
            Some(panel_icon(PanelId::Intro))
        );
        assert!(!built.tab_pages.contains_key(&PanelId::Video));

        let live_built = build(
            &Node::Tabs(vec![PanelId::LiveInfo, PanelId::LiveChat]),
            &LabelFactory,
            None,
        );
        for id in [PanelId::LiveInfo, PanelId::LiveChat] {
            let page = live_built.tab_pages.get(&id).expect("live tab page");
            assert_eq!(page.icon_name().as_deref(), Some(panel_icon(id)));
        }
    }

    struct ExpandFactory;

    impl PanelFactory for ExpandFactory {
        fn create(&self, id: PanelId) -> gtk4::Widget {
            let w = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            w.set_hexpand(true);
            w.set_vexpand(true);
            w.set_widget_name(id.id());
            w.upcast()
        }
    }

    struct SnapshotCountFactory {
        video: gtk4::DrawingArea,
    }

    impl PanelFactory for SnapshotCountFactory {
        fn create(&self, id: PanelId) -> gtk4::Widget {
            if id == PanelId::Video {
                self.video.clone().upcast()
            } else {
                ExpandFactory.create(id)
            }
        }
    }

    /// Grid step plus a GtkPaned handle (often 8–14 px).
    const ALLOC_SLACK: i32 = 16;

    struct ClockGuard(Option<gdk::FrameClock>);

    impl Drop for ClockGuard {
        fn drop(&mut self) {
            if let Some(clock) = self.0.take() {
                clock.end_updating();
            }
        }
    }

    fn start_clock(widget: &gtk4::Widget) -> ClockGuard {
        let clock = widget.frame_clock();
        if let Some(clock) = &clock {
            clock.begin_updating();
        }
        ClockGuard(clock)
    }

    fn request_layout(widget: &gtk4::Widget) {
        widget.queue_allocate();
        if let Some(clock) = widget.frame_clock() {
            clock.request_phase(
                gdk::FrameClockPhase::UPDATE
                    | gdk::FrameClockPhase::LAYOUT
                    | gdk::FrameClockPhase::PAINT,
            );
        }
    }

    /// Block until `pred` or `timeout`. Test-only: drives the frame clock
    /// and uses a short timeout source so `iteration(true)` cannot hang.
    fn wait_until(widget: &gtk4::Widget, timeout: Duration, pred: impl Fn() -> bool) -> bool {
        let ctx = glib::MainContext::default();
        let start = Instant::now();
        request_layout(widget);
        while start.elapsed() < timeout {
            if pred() {
                return true;
            }
            let woke = Rc::new(Cell::new(false));
            let flag = Rc::clone(&woke);
            glib::timeout_add_local(Duration::from_millis(8), move || {
                flag.set(true);
                glib::ControlFlow::Break
            });
            while !woke.get() && !pred() && start.elapsed() < timeout {
                ctx.iteration(true);
            }
            request_layout(widget);
        }
        pred()
    }

    fn pump(widget: &gtk4::Widget, timeout: Duration) {
        wait_until(widget, timeout, || false);
    }

    fn wait_alloc(widget: &gtk4::Widget) -> bool {
        wait_until(widget, Duration::from_secs(2), || {
            widget.width() > 0 && widget.height() > 0
        })
    }

    fn near(a: i32, b: i32, slack: i32) -> bool {
        (a - b).abs() <= slack
    }

    fn log_widths(label: &str, intro: i32, video: i32, comments: i32, left: i32, right: i32) {
        eprintln!(
            "portrait-limits probe {label} intro={intro} video={video} comments={comments} \
             left_pos={left} right_pos={right}"
        );
    }

    /// Headless probe: after each handle move, wait for a real GTK
    /// allocation and compare widget widths (not just `position`).
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn portrait_drag_toward_video_does_not_stall() {
        assert!(init());
        // Same GTK thread: a second #[test] would gtk_init from another
        // worker even with --test-threads=1.
        run_portrait_drag_lock_probe(1600, 900);
        run_portrait_drag_lock_probe(1600, 500);
    }

    fn run_portrait_drag_lock_probe(win_w: i32, win_h: i32) {
        let node = default_portrait().root;
        let built = build(&node, &ExpandFactory, None);
        let video = built.video_path.last().expect("video").clone();
        let win = gtk4::Window::new();
        win.set_default_size(win_w, win_h);
        win.set_child(Some(&built.root));
        win.present();
        let _clock = start_clock(&video);
        assert!(wait_alloc(&video), "video never allocated");

        let dar = 9.0 / 16.0;
        let fit =
            apply_portrait_fit(&video, &built.paneds, &node, dar, None).expect("portrait fit");
        let locked_width = fit.width.round() as i32;
        let mut saved = FitLimits::default();
        apply_portrait_limits(&built.paneds, &node, &mut saved);

        let handles = collect_handles(&built.paneds, &node);
        let (left, right) = layout_fit::portrait_edges(&handles);
        let left_path = left.expect("left edge").path.clone();
        let (left_paned, _) = built
            .paneds
            .iter()
            .find(|(_, p)| *p == left_path)
            .expect("left paned");
        let right_path = right.expect("right edge").path.clone();
        let (right_paned, _) = built
            .paneds
            .iter()
            .find(|(_, p)| *p == right_path)
            .expect("right paned");
        let left_paned = left_paned.clone();
        let right_paned = right_paned.clone();
        let intro = left_paned.start_child().expect("intro");
        let comments = right_paned.end_child().expect("comments");

        assert!(
            wait_until(&video, Duration::from_secs(2), || {
                near(video.width(), locked_width, ALLOC_SLACK)
            }),
            "after portrait fit, video width {} never reached locked {locked_width} \
             intro={} comments={} left_pos={} right_pos={}",
            video.width(),
            intro.width(),
            comments.width(),
            left_paned.position(),
            right_paned.position()
        );
        let cell_w = video.width();
        eprintln!(
            "portrait-limits probe {win_w}x{win_h} locked_width={locked_width} cell_w={cell_w} \
             video_h={} handle_span={}",
            video.height(),
            right_paned.position() - left_paned.position()
        );
        if win_h <= 500 {
            assert!(
                locked_width < layout_fit::VIDEO_MIN_EDGE as i32,
                "short window locked {locked_width} is not below VIDEO_MIN_EDGE; \
                 cell height {} did not reproduce the stretch bug",
                video.height()
            );
        }
        log_widths(
            "after-fit",
            intro.width(),
            video.width(),
            comments.width(),
            left_paned.position(),
            right_paned.position(),
        );

        let video_log = Rc::new(RefCell::new(Vec::<i32>::new()));
        let intro_log = Rc::new(RefCell::new(Vec::<i32>::new()));
        let comments_log = Rc::new(RefCell::new(Vec::<i32>::new()));
        let hook = |w: &gtk4::Widget, log: &Rc<RefCell<Vec<i32>>>| {
            let log = Rc::clone(log);
            let last = Cell::new(i32::MIN);
            w.add_tick_callback(move |w, _| {
                let width = w.width();
                if last.replace(width) != width {
                    log.borrow_mut().push(width);
                }
                glib::ControlFlow::Continue
            });
        };
        hook(&video, &video_log);
        hook(&intro, &intro_log);
        hook(&comments, &comments_log);

        let stalled = Cell::new(0u32);
        let first_mismatch = Cell::new(0u32);
        let sibling_cross = Cell::new(0u32);

        let mut run_steps = |label: &str, deltas: &[i32]| {
            for (i, &delta) in deltas.iter().enumerate() {
                let before_intro = intro.width();
                let before_comments = comments.width();
                let want = left_paned.position() + delta;
                left_paned.set_position(want);
                follow_portrait_drag(
                    &left_path,
                    &built.paneds,
                    &node,
                    f64::from(locked_width),
                    Some(&saved),
                );
                apply_portrait_keep_width(
                    &built.paneds,
                    &node,
                    f64::from(locked_width),
                    Some(&saved),
                );
                apply_portrait_limits(&built.paneds, &node, &mut saved);
                // Wait for sibling allocations, not position() (that
                // updates before layout) and not video (the lock keeps it).
                let laid_out = wait_until(&video, Duration::from_millis(800), || {
                    intro.width() != before_intro || comments.width() != before_comments
                });
                let first = (intro.width(), video.width(), comments.width());
                pump(&video, Duration::from_millis(120));
                let stable = (intro.width(), video.width(), comments.width());
                eprintln!(
                    "portrait-limits probe {label} step={} want={want} laid_out={laid_out} \
                     first={:?} stable={:?} pos={}/{}",
                    i + 1,
                    first,
                    stable,
                    left_paned.position(),
                    right_paned.position()
                );
                if !near(first.1, stable.1, 1) || !near(first.0, stable.0, 1) {
                    stalled.set(stalled.get() + 1);
                }
                if !near(first.1, locked_width, ALLOC_SLACK) {
                    first_mismatch.set(first_mismatch.get() + 1);
                }
                if laid_out {
                    let intro_grew = intro.width() > before_intro + 1;
                    let comments_shrank = comments.width() + 1 < before_comments;
                    let intro_shrank = intro.width() + 1 < before_intro;
                    let comments_grew = comments.width() > before_comments + 1;
                    if delta > 0 && !(intro_grew && comments_shrank) {
                        sibling_cross.set(sibling_cross.get() + 1);
                    }
                    if delta < 0 && !(intro_shrank && comments_grew) {
                        sibling_cross.set(sibling_cross.get() + 1);
                    }
                }
                if delta > 0 && intro.width() <= before_intro + 1 && i > 0 {
                    break;
                }
                if delta < 0 && intro.width() >= before_intro.saturating_sub(1) && i > 0 {
                    break;
                }
            }
        };

        run_steps("toward-video", &[24, 24, 24, 24, 24, 24, 24, 24]);
        run_steps("away-from-video", &[-24, -24, -24, -24, -24, -24, -24, -24]);
        run_steps(
            "to-right-limit",
            &[48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48, 48],
        );
        run_steps("to-left-limit", &[-48; 24]);

        let intro_w = intro.width();
        let comments_w = comments.width();
        let video_w = video.width();
        log_widths(
            "end-drag",
            intro_w,
            video_w,
            comments_w,
            left_paned.position(),
            right_paned.position(),
        );
        eprintln!(
            "portrait-limits probe {win_w}x{win_h} logs video={:?} intro={:?} comments={:?}",
            video_log.borrow(),
            intro_log.borrow(),
            comments_log.borrow()
        );

        assert_eq!(
            stalled.get(),
            0,
            "first layout after drag disagreed with the stable allocation {} time(s)",
            stalled.get()
        );
        assert_eq!(
            first_mismatch.get(),
            0,
            "first layout after drag left video width off locked {locked_width} (cell {cell_w}, {} steps)",
            first_mismatch.get()
        );
        assert_eq!(
            sibling_cross.get(),
            0,
            "intro/comments did not move as a pair ({} steps)",
            sibling_cross.get()
        );
        assert!(
            near(video_w, locked_width, ALLOC_SLACK),
            "video width {video_w} != locked {locked_width} (cell {cell_w})"
        );
        let sibling = layout_fit::SIBLING_MIN as i32;
        assert!(
            intro_w >= sibling - ALLOC_SLACK,
            "intro {intro_w} below SIBLING_MIN {sibling}"
        );
        assert!(
            comments_w >= sibling - ALLOC_SLACK,
            "comments {comments_w} below SIBLING_MIN {sibling}"
        );
        let overshoot: Vec<i32> = video_log
            .borrow()
            .iter()
            .copied()
            .filter(|&w| w > 0 && !near(w, locked_width, ALLOC_SLACK))
            .collect();
        assert!(
            overshoot.is_empty(),
            "video allocation sequence left locked width: {overshoot:?} locked={locked_width} cell={cell_w}"
        );

        // Drag already at min: position must not move. Then a width-only
        // resize must still refit (skip-idle leftover must not apply).
        assert!(
            intro.width() <= sibling + ALLOC_SLACK,
            "never reached left SIBLING_MIN, intro {}",
            intro.width()
        );
        let pos_at_min = left_paned.position();
        run_steps("past-min", &[-48, -48, -48]);
        assert_eq!(
            left_paned.position(),
            pos_at_min,
            "handle moved past SIBLING_MIN"
        );
        assert!(
            near(video.width(), locked_width, ALLOC_SLACK),
            "video {} drifted after no-op drags, locked {locked_width}",
            video.width()
        );

        let before_win_w = win.width();
        win.set_default_size(win_w + 240, win_h);
        win.set_size_request(win_w + 240, win_h);
        assert!(
            wait_until(
                win.upcast_ref::<gtk4::Widget>(),
                Duration::from_secs(2),
                || win.width() != before_win_w,
            ),
            "window width did not change ({before_win_w} -> {})",
            win.width()
        );
        let refit =
            apply_portrait_fit(&video, &built.paneds, &node, dar, Some(&saved)).expect("refit");
        apply_portrait_limits(&built.paneds, &node, &mut saved);
        let refit_w = refit.width.round() as i32;
        assert!(
            wait_until(&video, Duration::from_secs(2), || {
                near(video.width(), refit_w, ALLOC_SLACK)
            }),
            "after width-only resize, video {} never reached refit {refit_w} (h={})",
            video.width(),
            video.height()
        );
        pump(&video, Duration::from_millis(120));
        assert!(
            near(video.width(), refit_w, ALLOC_SLACK),
            "refit after width-only resize left video {} off {refit_w}",
            video.width()
        );
        log_widths(
            "after-width-resize",
            intro.width(),
            video.width(),
            comments.width(),
            left_paned.position(),
            right_paned.position(),
        );

        restore_fit_limits(&mut saved);
        win.close();
    }

    fn dump_collapse(label: &str, video: &gtk4::Widget, left: &gtk4::Paned, right: &gtk4::Paned) {
        let inner_end = left.end_child();
        let outer_start = right.start_child();
        eprintln!(
            "collapse probe {label} video_w={} video_h={} mapped={} child_vis={} \
             inner_end_mapped={} inner_end_vis={} outer_start_mapped={} outer_start_vis={} \
             left_pos={} right_pos={} left_max={} right_max={} \
             left_resize={}/{} left_shrink={}/{} right_resize={}/{} right_shrink={}/{}",
            video.width(),
            video.height(),
            video.is_mapped(),
            video.is_child_visible(),
            inner_end.as_ref().is_some_and(|w| w.is_mapped()),
            inner_end.as_ref().is_some_and(|w| w.is_child_visible()),
            outer_start.as_ref().is_some_and(|w| w.is_mapped()),
            outer_start.as_ref().is_some_and(|w| w.is_child_visible()),
            left.position(),
            right.position(),
            left.max_position(),
            right.max_position(),
            left.resizes_start_child(),
            left.resizes_end_child(),
            left.shrinks_start_child(),
            left.shrinks_end_child(),
            right.resizes_start_child(),
            right.resizes_end_child(),
            right.shrinks_start_child(),
            right.shrinks_end_child(),
        );
    }

    /// Lock, unlock, collapse the left edge until the video cell is gone,
    /// then drag back. Records child_visible / mapped for the root cause
    /// of the on-screen black video (R10).
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn portrait_collapse_after_unlock_remaps() {
        assert!(init());
        let node = default_portrait().root;
        let built = build(&node, &ExpandFactory, None);
        let video = built.video_path.last().expect("video").clone();
        let win = gtk4::Window::new();
        win.set_default_size(1600, 900);
        win.set_child(Some(&built.root));
        win.present();
        let _clock = start_clock(&video);
        assert!(wait_alloc(&video), "video never allocated");

        let dar = 9.0 / 16.0;
        apply_portrait_fit(&video, &built.paneds, &node, dar, None).expect("portrait fit");
        let mut saved = FitLimits::default();
        apply_portrait_limits(&built.paneds, &node, &mut saved);
        assert!(wait_until(&video, Duration::from_secs(2), || video.width() > 200));

        restore_fit_limits(&mut saved);
        apply_unlocked_limits(&built.paneds, &node, &video, &mut saved);
        pump(&video, Duration::from_millis(120));

        let handles = collect_handles(&built.paneds, &node);
        let (left, right) = layout_fit::portrait_edges(&handles);
        let (left_paned, _) = built
            .paneds
            .iter()
            .find(|(_, p)| *p == left.expect("left").path)
            .expect("left paned");
        let (right_paned, _) = built
            .paneds
            .iter()
            .find(|(_, p)| *p == right.expect("right").path)
            .expect("right paned");
        let left_paned = left_paned.clone();
        let right_paned = right_paned.clone();
        let intro = left_paned.start_child().expect("intro");
        let comments = right_paned.end_child().expect("comments");
        dump_collapse("after-unlock", &video, &left_paned, &right_paned);

        let video_floor = layout_fit::VIDEO_UNLOCKED_MIN as i32;
        let sibling_floor = layout_fit::SIBLING_MIN as i32;
        left_paned.set_position(left_paned.max_position());
        wait_until(&video, Duration::from_millis(800), || {
            video.width() <= video_floor + ALLOC_SLACK
        });
        pump(&video, Duration::from_millis(120));
        dump_collapse("left-to-floor", &video, &left_paned, &right_paned);
        assert!(
            video.is_mapped() && video.is_child_visible(),
            "video unmapped at unlocked floor: mapped={} vis={} w={}",
            video.is_mapped(),
            video.is_child_visible(),
            video.width()
        );
        assert!(
            near(video.width(), video_floor, ALLOC_SLACK)
                || video.width() >= video_floor - ALLOC_SLACK,
            "video {} below unlocked floor {video_floor}",
            video.width()
        );

        left_paned.set_position(600);
        wait_until(&video, Duration::from_secs(2), || {
            video.width() > video_floor
        });
        pump(&video, Duration::from_millis(120));
        dump_collapse("expanded", &video, &left_paned, &right_paned);
        assert!(
            video.is_mapped() && video.is_child_visible() && video.width() > video_floor,
            "video did not expand: mapped={} vis={} w={}",
            video.is_mapped(),
            video.is_child_visible(),
            video.width()
        );

        right_paned.set_position(right_paned.max_position());
        wait_until(&comments, Duration::from_millis(800), || {
            comments.width() <= sibling_floor + ALLOC_SLACK
        });
        pump(&video, Duration::from_millis(120));
        dump_collapse("comments-to-floor", &video, &left_paned, &right_paned);
        assert!(
            near(comments.width(), sibling_floor, ALLOC_SLACK),
            "comments {} not at SIBLING_MIN {sibling_floor}",
            comments.width()
        );
        assert!(
            video.is_mapped() && video.width() >= video_floor - ALLOC_SLACK,
            "video lost after comments drag w={}",
            video.width()
        );

        left_paned.set_position(0);
        wait_until(&intro, Duration::from_millis(800), || {
            intro.width() <= sibling_floor + ALLOC_SLACK
        });
        pump(&video, Duration::from_millis(120));
        dump_collapse("intro-to-floor", &video, &left_paned, &right_paned);
        assert!(
            near(intro.width(), sibling_floor, ALLOC_SLACK),
            "intro {} not at SIBLING_MIN {sibling_floor}",
            intro.width()
        );

        // Window too small to fit 200+180+180: GTK may overflow, but must
        // not panic or unmap the video.
        win.set_default_size(400, 300);
        win.set_size_request(400, 300);
        pump(&video, Duration::from_millis(200));
        dump_collapse("tiny-window", &video, &left_paned, &right_paned);
        assert!(
            video.is_child_visible(),
            "tiny window unmapped video vis={} mapped={} w={} h={}",
            video.is_child_visible(),
            video.is_mapped(),
            video.width(),
            video.height()
        );

        restore_fit_limits(&mut saved);
        win.close();
    }

    fn widget_surface_rect(widget: &gtk4::Widget) -> Option<(f64, f64, f64, f64, f64)> {
        let native = widget.native()?;
        let surface = native.surface()?;
        let scale = surface.scale();
        let point = widget.compute_point(&native, &graphene::Point::new(0.0, 0.0))?;
        let (tx, ty) = native.surface_transform();
        Some((
            f64::from(point.x()) + tx,
            f64::from(point.y()) + ty,
            f64::from(widget.width().max(0)),
            f64::from(widget.height().max(0)),
            scale,
        ))
    }

    fn edge_deltas(
        cell: (f64, f64, f64, f64),
        aligned: crate::widgets::video_offload::Aligned,
    ) -> (f64, f64, f64, f64) {
        let (_sx, _sy, w, h) = cell;
        (
            aligned.x,
            aligned.y,
            w - aligned.x - aligned.width,
            h - aligned.y - aligned.height,
        )
    }

    fn report_seam(label: &str, video: &gtk4::Widget, paneds: &[(gtk4::Paned, NodePath)]) {
        let Some((sx, sy, w, h, scale)) = widget_surface_rect(video) else {
            eprintln!("seam-probe {label} no surface");
            return;
        };
        let sim_scale = 1.5_f64;
        let a_real = video_offload::align((sx, sy), (w, h), scale);
        let a_sim = video_offload::align((sx, sy), (w, h), sim_scale);
        let device = |v: f64, s: f64| v * s;
        eprintln!(
            "seam-probe {label} cell={sx:.1}+{sy:.1} {w:.0}x{h:.0} scale={scale} \
             GDK_SCALE={gdk_scale}",
            gdk_scale = std::env::var("GDK_SCALE").unwrap_or_else(|_| "-".into()),
        );
        if let Some(a) = a_real {
            let d = edge_deltas((sx, sy, w, h), a);
            eprintln!(
                "seam-probe {label} real-align rect={}+{} {}x{} buf={}x{} deltas LTRB={d:?}",
                sx + a.x,
                sy + a.y,
                a.width,
                a.height,
                a.buffer.0,
                a.buffer.1,
            );
        }
        if let Some(a) = a_sim {
            let d = edge_deltas((sx, sy, w, h), a);
            let dev_x = device(sx + a.x, sim_scale);
            let dev_y = device(sy + a.y, sim_scale);
            let dev_w = device(a.width, sim_scale);
            let dev_h = device(a.height, sim_scale);
            let snap0_x = device(sx, sim_scale);
            let snap0_w = device(w, sim_scale);
            eprintln!(
                "seam-probe {label} sim-1.5 align rect={}+{} {}x{} buf={}x{} deltas LTRB={d:?} \
                 device={dev_x},{dev_y} {dev_w}x{dev_h} integral={} \
                 if-x0-device={snap0_x},{:.1} {snap0_w}x{:.1} x0-integral={}",
                sx + a.x,
                sy + a.y,
                a.width,
                a.height,
                a.buffer.0,
                a.buffer.1,
                dev_x.fract() == 0.0
                    && dev_y.fract() == 0.0
                    && dev_w.fract() == 0.0
                    && dev_h.fract() == 0.0,
                device(sy, sim_scale),
                device(h, sim_scale),
                snap0_x.fract() == 0.0 && snap0_w.fract() == 0.0,
            );
        }
        for (paned, path) in paneds {
            eprintln!(
                "seam-probe {label} paned path={path:?} orient={:?} pos={} max={} \
                 handle={} start={}x{} end={}x{} paned={}x{}",
                paned.orientation(),
                paned.position(),
                paned.max_position(),
                super::paned_handle_extent(paned),
                paned.start_child().map(|c| c.width()).unwrap_or(-1),
                paned.start_child().map(|c| c.height()).unwrap_or(-1),
                paned.end_child().map(|c| c.width()).unwrap_or(-1),
                paned.end_child().map(|c| c.height()).unwrap_or(-1),
                paned.width(),
                paned.height(),
            );
        }
    }

    /// `edges` lists the handle-bounded edges ("LTRB" subset) that must be
    /// flush with the offload rectangle; window-bounded edges (the odd
    /// rail, the window top / bottom) are only reported.
    fn assert_locked_flush(label: &str, video: &gtk4::Widget, edges: &str) {
        let (sx, sy, w, h, scale) = widget_surface_rect(video).expect(label);
        let sim = video_offload::align((sx, sy), (w, h), 1.5).expect(label);
        let d = edge_deltas((sx, sy, w, h), sim);
        eprintln!("seam-probe {label} assert {edges} deltas={d:?} scale={scale}");
        for (name, v) in [("L", d.0), ("T", d.1), ("R", d.2), ("B", d.3)] {
            if !edges.contains(name) {
                continue;
            }
            assert!(
                v.abs() < 1e-9,
                "{label} {name} seam {v} cell={sx}+{sy} {w}x{h} align={}x{}",
                sim.width,
                sim.height
            );
        }
        let (dx, dy) = ((sx + sim.x) * 1.5, (sy + sim.y) * 1.5);
        assert_eq!(dx.fract(), 0.0, "{label} device x {dx}");
        assert_eq!(dy.fract(), 0.0, "{label} device y {dy}");
        assert_eq!((sim.width * 1.5).fract(), 0.0, "{label} device w");
        assert_eq!((sim.height * 1.5).fract(), 0.0, "{label} device h");
        if edges.contains('L') {
            let x0 = sx * 1.5;
            assert_eq!(
                x0.fract(),
                0.0,
                "{label} cell origin not on grid: surface x={sx} device={x0} (700.5 class)"
            );
        }
    }

    /// Headless seam / 🗙 probe: default landscape (odd rail) and default
    /// portrait, first fit then locked drag. Records surface cell vs
    /// offload-aligned buffer. `GDK_SCALE=1.5` if the host honours it.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn fit_cell_edges_on_offload_grid() {
        assert!(init());
        if let Some(display) = gdk::Display::default() {
            eprintln!(
                "seam-probe display={} compositor-scale-unknown surfaces={}",
                display.name(),
                display.monitors().n_items(),
            );
        }
        run_seam_landscape_probe();
        run_seam_portrait_probe();
    }

    fn wrap_with_odd_rail(child: &gtk4::Widget) -> gtk4::Widget {
        let shell = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        let rail = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        rail.set_size_request(47, -1);
        rail.set_hexpand(false);
        child.set_hexpand(true);
        shell.append(&rail);
        shell.append(child);
        shell.upcast()
    }

    fn run_seam_landscape_probe() {
        let node = default_landscape().root;
        let built = build(&node, &ExpandFactory, None);
        let video = built.video_path.last().expect("video").clone();
        let win = gtk4::Window::new();
        win.set_default_size(1600, 900);
        win.set_child(Some(&wrap_with_odd_rail(&built.root)));
        win.present();
        let _clock = start_clock(&video);
        assert!(wait_alloc(&video), "landscape video never allocated");
        report_seam("landscape-before-fit", &video, &built.paneds);

        let dar = 16.0 / 9.0;
        let q = 2.0;
        let mut saved = FitLimits::default();
        let grid = video_grid_cell(&video, q);
        apply_fit_to_video_q(&video, &built.paneds, &node, dar, q, grid);
        assert!(wait_until(&video, Duration::from_secs(2), || video.width() > 200));
        pump(&video, Duration::from_millis(120));
        report_seam("landscape-first-fit", &video, &built.paneds);
        // Left = odd rail, top = window: window edges, no margin.
        assert_locked_flush("landscape-first-fit", &video, "RB");

        let handles = collect_handles(&built.paneds, &node);
        let h_path = handles
            .iter()
            .filter(|h| h.orientation == crate::layout_config::Orientation::Horizontal)
            .max_by_key(|h| h.path.len())
            .expect("h")
            .path
            .clone();
        let (h_paned, _) = built
            .paneds
            .iter()
            .find(|(_, p)| *p == h_path)
            .expect("h paned");
        let h_paned = h_paned.clone();
        let start = h_paned.position();
        for (i, &delta) in [24, 24, -36, -36].iter().enumerate() {
            // Odd user position, then release snap + the follow idle.
            h_paned.set_position(start + delta * (i as i32 + 1) + 1);
            follow_dar_drag(&h_path, &built.paneds, &node, dar);
            pump(&video, Duration::from_millis(40));
            // Release like `DetailPage`: both edges onto the grid at DAR.
            release_dar_drag(&h_path, &video, &built.paneds, &node, dar, q);
            pump(&video, Duration::from_millis(80));
            report_seam(&format!("landscape-drag-{}", i + 1), &video, &built.paneds);
            assert_locked_flush(&format!("landscape-drag-{}", i + 1), &video, "RB");
        }
        restore_fit_limits(&mut saved);
        win.close();
    }

    fn run_seam_portrait_probe() {
        let node = default_portrait().root;
        let built = build(&node, &ExpandFactory, None);
        let video = built.video_path.last().expect("video").clone();
        let win = gtk4::Window::new();
        win.set_default_size(1600, 900);
        win.set_child(Some(&wrap_with_odd_rail(&built.root)));
        win.present();
        let _clock = start_clock(&video);
        assert!(wait_alloc(&video), "portrait video never allocated");
        report_seam("portrait-before-fit", &video, &built.paneds);

        let dar = 9.0 / 16.0;
        let q = 2.0;
        let mut saved = FitLimits::default();
        let grid = video_grid_cell(&video, q);
        let fit = apply_portrait_fit_q(&video, &built.paneds, &node, dar, grid.size.1, q, None)
            .expect("fit");
        apply_portrait_limits(&built.paneds, &node, &mut saved);
        assert!(wait_until(&video, Duration::from_secs(2), || {
            near(video.width(), fit.width.round() as i32, ALLOC_SLACK)
        }));
        pump(&video, Duration::from_millis(120));
        report_seam("portrait-first-fit", &video, &built.paneds);
        eprintln!(
            "seam-probe portrait-first-fit computed_width={} cell_w={} cell_h={} aligned_h={}",
            fit.width,
            video.width(),
            video.height(),
            grid.size.1
        );
        // Top / bottom are window edges in the default portrait tree.
        assert_locked_flush("portrait-first-fit", &video, "LR");

        let handles = collect_handles(&built.paneds, &node);
        let (left, _) = layout_fit::portrait_edges(&handles);
        let left_path = left.expect("left").path.clone();
        let (left_paned, _) = built
            .paneds
            .iter()
            .find(|(_, p)| *p == left_path)
            .expect("left paned");
        let left_paned = left_paned.clone();
        let locked = fit.width;
        for (i, &delta) in [24, 24, 48, -36].iter().enumerate() {
            left_paned.set_position(left_paned.position() + delta);
            follow_portrait_drag_q(&left_path, &built.paneds, &node, locked, q, Some(&saved));
            apply_portrait_keep_width_q(&built.paneds, &node, locked, q, Some(&saved));
            pump(&video, Duration::from_millis(80));
            report_seam(&format!("portrait-drag-{}", i + 1), &video, &built.paneds);
            assert_locked_flush(&format!("portrait-drag-{}", i + 1), &video, "LR");
        }
        restore_fit_limits(&mut saved);
        win.close();
    }

    /// Drag write-back round trip: open like the detail page (unlocked
    /// floors before the first allocation), lock fit, drag one handle,
    /// read [`current_ratios`], rebuild from those ratios at the same
    /// window size and refit. Positions and the fitted cell must match
    /// within one offload quantum.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn drag_ratios_round_trip_on_reopen() {
        assert!(init());
        run_round_trip_probe(false, 60);
        run_round_trip_probe(false, -80);
        run_round_trip_probe(true, -40);
        run_round_trip_probe(true, 56);
    }

    struct Opened {
        win: gtk4::Window,
        built: Built,
        video: gtk4::Widget,
        saved: FitLimits,
        _clock: ClockGuard,
    }

    fn open_like_detail(node: &Node) -> Opened {
        let built = build(node, &ExpandFactory, None);
        let video = built.video_path.last().expect("video").clone();
        let mut saved = FitLimits::default();
        apply_unlocked_limits(&built.paneds, node, &video, &mut saved);
        let win = gtk4::Window::new();
        win.set_default_size(1600, 900);
        win.set_child(Some(&wrap_with_odd_rail(&built.root)));
        win.present();
        let clock = start_clock(&video);
        assert!(wait_alloc(&video), "video never allocated");
        pump(&video, Duration::from_millis(80));
        for (paned, path) in &built.paneds {
            let start = paned.start_child().expect("start");
            let end = paned.end_child().expect("end");
            let children = match paned.orientation() {
                gtk4::Orientation::Horizontal => start.width() + end.width(),
                _ => start.height() + end.height(),
            };
            eprintln!(
                "round-trip open {path:?} size={}x{} pos={} max={} base={:?}",
                paned.width(),
                paned.height(),
                paned.position(),
                paned.max_position(),
                ratio_base(paned)
            );
            // Same extent as the fit band's `children_extent`.
            assert_eq!(
                ratio_base(paned),
                Some(children),
                "ratio base at {path:?} differs from the children extent"
            );
        }
        Opened {
            win,
            built,
            video,
            saved,
            _clock: clock,
        }
    }

    /// First fit like `DetailPage::apply_fit_and_lock(.., shrink=true)`.
    fn lock_fit(o: &mut Opened, node: &Node, portrait: bool, q: f64) -> Option<f64> {
        let grid = video_grid_cell(&o.video, q);
        let width = if portrait {
            let fit = apply_portrait_fit_q(
                &o.video,
                &o.built.paneds,
                node,
                9.0 / 16.0,
                grid.size.1,
                q,
                Some(&o.saved),
            )
            .expect("portrait fit");
            apply_portrait_limits(&o.built.paneds, node, &mut o.saved);
            Some(fit.width)
        } else {
            apply_fit_to_video_q(&o.video, &o.built.paneds, node, 16.0 / 9.0, q, grid);
            apply_fit_limits(&o.built.paneds, node, 16.0 / 9.0, &mut o.saved);
            None
        };
        pump(&o.video, Duration::from_millis(150));
        width
    }

    fn cell(o: &Opened) -> (i32, i32, f64) {
        let (x, _) = widget_surface_origin(&o.video);
        (o.video.width(), o.video.height(), x)
    }

    fn positions(o: &Opened) -> Vec<i32> {
        o.built.paneds.iter().map(|(p, _)| p.position()).collect()
    }

    fn run_round_trip_probe(portrait: bool, delta: i32) {
        let q = 2.0;
        let label = if portrait { "portrait" } else { "landscape" };
        let node = if portrait {
            default_portrait().root
        } else {
            default_landscape().root
        };
        let mut a = open_like_detail(&node);
        let locked = lock_fit(&mut a, &node, portrait, q);
        let handles = collect_handles(&a.built.paneds, &node);
        let moved = if portrait {
            layout_fit::portrait_edges(&handles)
                .0
                .expect("left")
                .path
                .clone()
        } else {
            handles
                .iter()
                .filter(|h| h.orientation == Orientation::Horizontal)
                .max_by_key(|h| h.path.len())
                .expect("h")
                .path
                .clone()
        };
        let (paned, _) = a
            .built
            .paneds
            .iter()
            .find(|(_, p)| *p == moved)
            .expect("moved paned");
        paned.set_position(paned.position() + delta);
        if let Some(width) = locked {
            follow_portrait_drag_q(&moved, &a.built.paneds, &node, width, q, Some(&a.saved));
            apply_portrait_keep_width_q(&a.built.paneds, &node, width, q, Some(&a.saved));
        } else {
            follow_dar_drag(&moved, &a.built.paneds, &node, 16.0 / 9.0);
        }
        pump(&a.video, Duration::from_millis(120));
        // Release like `DetailPage`: a landscape lock puts both edges on
        // the grid at DAR; otherwise only the dragged handle snaps.
        if locked.is_none() {
            release_dar_drag(&moved, &a.video, &a.built.paneds, &node, 16.0 / 9.0, q);
        } else {
            snap_dragged_handle(&a.built.paneds, &node, &a.video, &moved, q);
        }
        pump(&a.video, Duration::from_millis(80));
        let before_pos = positions(&a);
        let before_cell = cell(&a);
        let ratios = current_ratios(&a.built.paneds);
        assert_eq!(
            ratios.len(),
            a.built.paneds.len(),
            "{label}: a split was skipped"
        );
        restore_fit_limits(&mut a.saved);
        a.win.close();
        pump(&a.video, Duration::from_millis(40));

        let next = DetailLayout { root: node.clone() }
            .with_ratios(&ratios)
            .expect("ratios apply")
            .root;
        let mut b = open_like_detail(&next);
        let reopen_pos = positions(&b);
        lock_fit(&mut b, &next, portrait, q);
        let after_pos = positions(&b);
        let after_cell = cell(&b);
        eprintln!(
            "round-trip {label} delta={delta} ratios={ratios:?} before_pos={before_pos:?} \
             reopen_pos={reopen_pos:?} refit_pos={after_pos:?} before_cell={before_cell:?} \
             after_cell={after_cell:?}"
        );
        let slack = q as i32;
        for (i, (x, y)) in before_pos.iter().zip(&reopen_pos).enumerate() {
            assert!(
                near(*x, *y, slack),
                "{label}: split {i} reopened at {y}, left at {x}"
            );
        }
        assert!(
            near(before_cell.0, after_cell.0, slack) && near(before_cell.1, after_cell.1, slack),
            "{label}: cell {before_cell:?} -> {after_cell:?}"
        );
        assert!(
            (before_cell.2 - after_cell.2).abs() <= q,
            "{label}: cell x {} -> {}",
            before_cell.2,
            after_cell.2
        );
        restore_fit_limits(&mut b.saved);
        b.win.close();
    }

    /// K3: does GTK snapshot a child that only translates (size unchanged)?
    /// `DrawingArea` draw_func runs from snapshot. Align at q=2 / scale 1.5
    /// is simulated the same way as the seam probe (X11 ignores GDK_SCALE).
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn snapshot_on_translate_without_size_change() {
        assert!(init());
        let snaps = Rc::new(Cell::new(0u32));
        let area = gtk4::DrawingArea::new();
        area.set_hexpand(true);
        area.set_vexpand(true);
        let snaps_d = Rc::clone(&snaps);
        area.set_draw_func(move |_, _, _, _| {
            snaps_d.set(snaps_d.get() + 1);
        });

        let node = default_portrait().root;
        let built = build(
            &node,
            &SnapshotCountFactory {
                video: area.clone(),
            },
            None,
        );
        let video = built.video_path.last().expect("video").clone();
        let win = gtk4::Window::new();
        win.set_default_size(1600, 900);
        win.set_child(Some(&wrap_with_odd_rail(&built.root)));
        win.present();
        let clock = start_clock(&video);
        assert!(wait_alloc(&video), "k3-probe video never allocated");

        let dar = 9.0 / 16.0;
        let q = 2.0;
        let mut saved = FitLimits::default();
        let grid = video_grid_cell(&video, q);
        let fit = apply_portrait_fit_q(&video, &built.paneds, &node, dar, grid.size.1, q, None)
            .expect("fit");
        apply_portrait_limits(&built.paneds, &node, &mut saved);
        let locked = fit.width.round() as i32;
        assert!(wait_until(&video, Duration::from_secs(2), || {
            near(video.width(), locked, ALLOC_SLACK)
        }));
        pump(&video, Duration::from_millis(150));
        // Stop the test clock so the translate window is not 240Hz-driven.
        drop(clock);

        let snaps_before = snaps.get();
        let origin_before = widget_surface_origin(&video);
        let w_before = video.width();
        let h_before = video.height();

        let handles = collect_handles(&built.paneds, &node);
        let (left, _) = layout_fit::portrait_edges(&handles);
        let left_path = left.expect("left").path.clone();
        let (left_paned, _) = built
            .paneds
            .iter()
            .find(|(_, p)| *p == left_path)
            .expect("left paned");
        let left_paned = left_paned.clone();
        left_paned.set_position(left_paned.position() + 24);
        follow_portrait_drag_q(&left_path, &built.paneds, &node, fit.width, q, Some(&saved));
        apply_portrait_keep_width_q(&built.paneds, &node, fit.width, q, Some(&saved));

        // Drain without request_layout / PAINT: GTK's own snapshot decision.
        let ctx = glib::MainContext::default();
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(200) {
            ctx.iteration(false);
        }

        let origin_after = widget_surface_origin(&video);
        let size_after = (video.width(), video.height());
        eprintln!(
            "k3-probe translate snaps {snaps_before}->{} \
             size {w_before}x{h_before}->{size_after:?} origin {origin_before:?}->{origin_after:?} \
             q=2 sim-scale=1.5 snapshot_called_on_translate={}",
            snaps.get(),
            snaps.get() > snaps_before,
        );
        assert_eq!(
            size_after.1, h_before,
            "k3-probe height changed; not a translate-only move"
        );
        assert!(
            (origin_after.0 - origin_before.0).abs() > 1.0,
            "k3-probe origin did not move: {origin_before:?} -> {origin_after:?}"
        );
        restore_fit_limits(&mut saved);
        win.close();

        // Cleaner GTK check: GtkFixed moves a fixed-size child. Size cannot
        // change, so if snapshot still does not run, node reuse is real.
        let snaps_fixed = Rc::new(Cell::new(0u32));
        let area2 = gtk4::DrawingArea::new();
        area2.set_size_request(400, 300);
        area2.set_hexpand(false);
        area2.set_vexpand(false);
        let snaps_f = Rc::clone(&snaps_fixed);
        area2.set_draw_func(move |_, _, _, _| {
            snaps_f.set(snaps_f.get() + 1);
        });
        let fixed = gtk4::Fixed::new();
        fixed.put(&area2, 100.0, 20.0);
        let win2 = gtk4::Window::new();
        win2.set_default_size(800, 600);
        win2.set_child(Some(&fixed));
        win2.present();
        let area2_w = area2.clone().upcast::<gtk4::Widget>();
        let clock2 = start_clock(&area2_w);
        assert!(wait_alloc(&area2_w), "k3-probe fixed never allocated");
        pump(&area2_w, Duration::from_millis(120));
        drop(clock2);
        let snaps_b = snaps_fixed.get();
        let size_b = (area2.width(), area2.height());
        let origin_b = widget_surface_origin(&area2_w);
        fixed.move_(&area2, 125.0, 20.0);
        let ctx2 = glib::MainContext::default();
        let start2 = Instant::now();
        while start2.elapsed() < Duration::from_millis(200) {
            ctx2.iteration(false);
        }
        let origin_a = widget_surface_origin(&area2_w);
        let size_a = (area2.width(), area2.height());
        eprintln!(
            "k3-probe fixed snaps {snaps_b}->{} size {size_b:?}->{size_a:?} \
             origin {origin_b:?}->{origin_a:?} snapshot_called_on_translate={}",
            snaps_fixed.get(),
            snaps_fixed.get() > snaps_b,
        );
        assert_eq!(size_a, size_b, "k3-probe fixed size changed");
        assert!(
            (origin_a.0 - origin_b.0).abs() > 1.0,
            "k3-probe fixed origin did not move"
        );
        win2.close();
    }

    /// BW maximize: a landscape lock fitted in a narrow window, then the
    /// window only widens (niri maximize keeps the height). Like the
    /// host's follow idle, the latest *video handle* notify picks the
    /// refit axis, after the lock limits are redone for the new extents.
    /// The cell must hold DAR with both handle edges on the grid; when
    /// the height cannot grow enough the width is given back.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn landscape_lock_refits_after_width_only_resize() {
        assert!(init());
        let live = crate::layout_config::default_live().root;
        // Height can grow to the DAR.
        run_widen_probe("live-tall", &live, (1416, 1321), 2536);
        // The continuous first fit can already reach the height ceiling.
        // Also start below it to exercise growth followed by saturation.
        run_widen_probe("live-capped-short", &live, (1416, 760), 2536);
        run_widen_probe("live-short", &live, (1256, 760), 2536);
        run_widen_probe("vod-tall", &default_landscape().root, (1416, 1321), 2536);
        run_widen_probe("vod-short", &default_landscape().root, (1416, 760), 2536);
    }

    fn run_widen_probe(label: &str, node: &Node, narrow: (i32, i32), wide: i32) {
        let q = 2.0;
        let dar = 16.0 / 9.0;
        let built = build(node, &ExpandFactory, None);
        let video = built.video_path.last().expect("video").clone();
        let mut saved = FitLimits::default();
        apply_unlocked_limits(&built.paneds, node, &video, &mut saved);
        built.root.set_halign(gtk4::Align::Start);
        built.root.set_valign(gtk4::Align::Start);
        built.root.set_hexpand(false);
        built.root.set_vexpand(false);
        built.root.set_size_request(narrow.0, narrow.1);
        let win = gtk4::Window::new();
        win.set_default_size(wide + 120, narrow.1 + 80);
        win.set_child(Some(&wrap_with_odd_rail(&built.root)));
        win.present();
        let _clock = start_clock(&video);
        assert!(wait_alloc(&video), "{label}: video never allocated");
        pump(&video, Duration::from_millis(80));

        let grid = video_grid_cell(&video, q);
        apply_fit_to_video_q(&video, &built.paneds, node, dar, q, grid);
        apply_fit_limits(&built.paneds, node, dar, &mut saved);
        pump(&video, Duration::from_millis(150));
        let fitted = (video.width(), video.height());
        assert_locked_flush(&format!("{label}-fit"), &video, "RB");
        // Settled: the planned range is GtkPaned's own.
        let handles = collect_handles(&built.paneds, node);
        for h in &handles {
            assert_eq!(
                planned_limit(&built.paneds)(h),
                gtk_limit(&built.paneds)(h),
                "{label}: planned limit differs at {:?}",
                h.path
            );
        }

        // Latest video-handle notify, as the host records it (splits
        // beside the video are not connected).
        let moved: Rc<std::cell::RefCell<Option<NodePath>>> = Rc::default();
        let mut ids = Vec::new();
        for (paned, path) in &built.paneds {
            if layout_fit::split_video_side(node, path).is_none() {
                continue;
            }
            let moved = Rc::clone(&moved);
            let path = path.clone();
            ids.push((
                paned.clone(),
                paned.connect_notify_local(Some("position"), move |_, _| {
                    moved.replace(Some(path.clone()));
                }),
            ));
        }
        built.root.set_size_request(wide, narrow.1);
        assert!(
            wait_until(&video, Duration::from_secs(2), || video.width()
                > fitted.0 + 200),
            "{label}: cell did not widen"
        );
        pump(&video, Duration::from_millis(80));
        let widened = (video.width(), video.height());
        let moved_path = moved.borrow_mut().take();
        eprintln!("widen-probe {label} fitted={fitted:?} widened={widened:?} moved={moved_path:?}");
        assert_eq!(widened.1, fitted.1, "{label}: not a width-only change");
        assert!(moved_path.is_some(), "{label}: no video handle notified");

        apply_fit_limits(&built.paneds, node, dar, &mut saved);
        refit_landscape_after_resize(moved_path.as_ref(), &video, &built.paneds, node, dar, q);
        pump(&video, Duration::from_millis(150));
        let (w, h) = (f64::from(video.width()), f64::from(video.height()));
        report_seam(&format!("widen-{label}"), &video, &built.paneds);
        eprintln!("widen-probe {label} refit={w}x{h}");
        assert!(
            (h - w / dar).abs() <= q,
            "{label}: {w}x{h} off DAR after the refit"
        );
        assert_locked_flush(&format!("widen-{label}"), &video, "RB");
        if label == "live-capped-short" {
            let v = &built.paneds[1].0;
            assert_eq!(h, f64::from(fitted.1));
            assert!(
                f64::from(v.max_position()) - h < q,
                "not at the grid ceiling"
            );
        } else {
            assert!(h > f64::from(fitted.1), "{label}: height did not grow");
        }
        let short = label.ends_with("short");
        if short {
            assert!(
                w < f64::from(widened.0) - q,
                "{label}: width not given back ({w} vs {})",
                widened.0
            );
        } else {
            // Room to grow: the widened width stays (grid step only).
            assert!(
                (w - f64::from(widened.0)).abs() <= q,
                "{label}: width changed ({w} vs {})",
                widened.0
            );
        }

        // A later size-only idle (no handle notify) keeps the DAR cell.
        let before = positions_of(&built.paneds);
        apply_fit_limits(&built.paneds, node, dar, &mut saved);
        refit_landscape_after_resize(None, &video, &built.paneds, node, dar, q);
        pump(&video, Duration::from_millis(80));
        assert_eq!(
            before,
            positions_of(&built.paneds),
            "{label}: realign moved a DAR cell"
        );

        for (paned, id) in ids {
            paned.disconnect(id);
        }
        restore_fit_limits(&mut saved);
        win.close();
    }

    fn positions_of(paneds: &[(gtk4::Paned, NodePath)]) -> Vec<i32> {
        paneds.iter().map(|(p, _)| p.position()).collect()
    }

    /// R1 (L13): wide-screen unlocked split dragged to SIBLING_MIN (~92.5%)
    /// and a non-video side split collapsed to 0/max (`child_visible == false`)
    /// both persist via `current_ratios` and reopen where dropped; a truly
    /// hidden panel (`set_visible(false)`) is still skipped.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn edge_split_ratios_round_trip_on_reopen() {
        use crate::layout_config::{RATIO_MAX, RATIO_MIN};
        assert!(init());

        // Part A: wide window (2400px), unlocked landscape tree dragged to edge
        // (comments = SIBLING_MIN 180px ≈ 92.5%, past the old 85% ceiling).
        let node = default_landscape().root;
        let built = build(&node, &ExpandFactory, None);
        let video = built.video_path.last().expect("video").clone();
        let mut saved = FitLimits::default();
        apply_unlocked_limits(&built.paneds, &node, &video, &mut saved);
        let win = gtk4::Window::new();
        // Xvfb may cap a toplevel's default size at the monitor width.
        built.root.set_size_request(2400, 900);
        win.set_child(Some(&built.root));
        win.present();
        let _clock = start_clock(&video);
        assert!(wait_alloc(&video), "wide video never allocated");
        pump(&video, Duration::from_millis(80));

        let (root_paned, _) = built
            .paneds
            .iter()
            .find(|(_, p)| p.is_empty())
            .expect("root paned");
        assert_eq!(built.root.width(), 2400);
        let max_pos = root_paned.max_position();
        root_paned.set_position(max_pos);
        pump(&video, Duration::from_millis(80));
        let left_at = root_paned.position();
        let ratios = current_ratios(&built.paneds);
        let root_ratio = ratios
            .iter()
            .find(|(p, _)| p.is_empty())
            .expect("root ratio")
            .1;
        assert!(
            root_ratio > 0.90,
            "wide edge ratio {root_ratio} was clamped prematurely (pos={left_at})"
        );
        restore_fit_limits(&mut saved);
        win.close();
        pump(&video, Duration::from_millis(40));

        let reopened = DetailLayout { root: node }
            .with_ratios(&ratios)
            .expect("apply wide ratios")
            .root;
        let built2 = build(&reopened, &ExpandFactory, None);
        let video2 = built2.video_path.last().expect("video2").clone();
        let mut saved2 = FitLimits::default();
        apply_unlocked_limits(&built2.paneds, &reopened, &video2, &mut saved2);
        let win2 = gtk4::Window::new();
        built2.root.set_size_request(2400, 900);
        win2.set_child(Some(&built2.root));
        win2.present();
        let _clock2 = start_clock(&video2);
        assert!(wait_alloc(&video2), "reopened wide video never allocated");
        pump(&video2, Duration::from_millis(80));
        assert_eq!(built2.root.width(), 2400);
        let (root_paned2, _) = built2
            .paneds
            .iter()
            .find(|(_, p)| p.is_empty())
            .expect("root paned 2");
        assert!(
            near(root_paned2.position(), left_at, 2),
            "wide edge reopened at {}, left at {left_at}",
            root_paned2.position()
        );
        restore_fit_limits(&mut saved2);
        win2.close();
        pump(&video2, Duration::from_millis(40));

        // Part B: non-video side split (H[video, V[live_info, live_chat]])
        // collapsed all the way to 0 and to max (`child_visible == false`).
        let side_tree = Node::Split {
            orientation: Orientation::Horizontal,
            ratio: 0.7,
            start: Box::new(Node::Panel(PanelId::Video)),
            end: Box::new(Node::Split {
                orientation: Orientation::Vertical,
                ratio: 0.5,
                start: Box::new(Node::Panel(PanelId::LiveInfo)),
                end: Box::new(Node::Panel(PanelId::LiveChat)),
            }),
        };
        for collapse_to_end in [false, true] {
            let built_s = build(&side_tree, &ExpandFactory, None);
            let video_s = built_s.video_path.last().expect("video_s").clone();
            let mut saved_s = FitLimits::default();
            apply_unlocked_limits(&built_s.paneds, &side_tree, &video_s, &mut saved_s);
            let win_s = gtk4::Window::new();
            win_s.set_default_size(1600, 900);
            win_s.set_child(Some(&built_s.root));
            win_s.present();
            let _clock_s = start_clock(&video_s);
            assert!(wait_alloc(&video_s), "side tree never allocated");
            pump(&video_s, Duration::from_millis(80));

            let (side_paned, _) = built_s
                .paneds
                .iter()
                .find(|(_, p)| p.as_slice() == [1])
                .expect("side paned");
            let target = if collapse_to_end {
                side_paned.max_position()
            } else {
                0
            };
            side_paned.set_position(target);
            pump(&video_s, Duration::from_millis(80));
            let collapsed_child = if collapse_to_end {
                side_paned.end_child().expect("end")
            } else {
                side_paned.start_child().expect("start")
            };
            assert!(
                collapsed_child.is_visible() && !collapsed_child.is_child_visible(),
                "expected GTK to collapse side child (vis={}, child_vis={})",
                collapsed_child.is_visible(),
                collapsed_child.is_child_visible()
            );

            let ratios_s = current_ratios(&built_s.paneds);
            let side_ratio = ratios_s
                .iter()
                .find(|(p, _)| p.as_slice() == [1])
                .expect("collapsed side split must not be skipped")
                .1;
            let expected = if collapse_to_end {
                RATIO_MAX
            } else {
                RATIO_MIN
            };
            assert_eq!(side_ratio, expected);

            // Truly hidden panel (`set_visible(false)`) must still be skipped.
            collapsed_child.set_visible(false);
            let hidden_ratios = current_ratios(&built_s.paneds);
            assert!(
                !hidden_ratios.iter().any(|(p, _)| p.as_slice() == [1]),
                "truly hidden split should be skipped"
            );
            collapsed_child.set_visible(true);

            restore_fit_limits(&mut saved_s);
            win_s.close();
            pump(&video_s, Duration::from_millis(40));

            // Reopen: clamped to 0.02 / 0.98, both children visible and handle draggable back.
            let next_tree = DetailLayout {
                root: side_tree.clone(),
            }
            .with_ratios(&ratios_s)
            .expect("apply collapsed side ratio")
            .root;
            let built_r = build(&next_tree, &ExpandFactory, None);
            let video_r = built_r.video_path.last().expect("video_r").clone();
            let win_r = gtk4::Window::new();
            win_r.set_default_size(1600, 900);
            win_r.set_child(Some(&built_r.root));
            win_r.present();
            let _clock_r = start_clock(&video_r);
            assert!(wait_alloc(&video_r), "reopened side tree never allocated");
            pump(&video_r, Duration::from_millis(80));
            let (side_r, _) = built_r
                .paneds
                .iter()
                .find(|(_, p)| p.as_slice() == [1])
                .expect("reopened side paned");
            let start_r = side_r.start_child().expect("start_r");
            let end_r = side_r.end_child().expect("end_r");
            assert!(
                start_r.is_child_visible() && end_r.is_child_visible(),
                "reopened side split children must be child-visible so handle is draggable back"
            );
            let base = ratio_base(side_r).expect("base");
            let want_pos = layout_fit::position_for_ratio(expected, base);
            assert!(
                near(side_r.position(), want_pos, 2),
                "reopened side pos {} != expected {want_pos}",
                side_r.position()
            );
            win_r.close();
            pump(&video_r, Duration::from_millis(40));
        }
    }

    struct WideSiblingFactory {
        comments_min_w: i32,
    }

    impl PanelFactory for WideSiblingFactory {
        fn create(&self, id: PanelId) -> gtk4::Widget {
            let w = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            w.set_hexpand(true);
            w.set_vexpand(true);
            w.set_widget_name(id.id());
            if id == PanelId::Comments {
                w.set_size_request(self.comments_min_w, -1);
            }
            w.upcast()
        }
    }

    /// R2 (L14 / K2): when a sibling's natural minimum width exceeds
    /// `SIBLING_MIN` (e.g. 320px), landscape lock limits, drag follow, and
    /// release all respect the actual GTK limit so both axes stay at DAR on
    /// the grid; growing the window afterwards expands freely (no monotonic
    /// tightening from reading back our own size requests).
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn landscape_lock_with_wide_sibling_holds_dar_and_does_not_tighten() {
        assert!(init());
        let dar = 16.0 / 9.0;
        let q = 2.0;
        let sibling_min_w = 320;
        let node = default_landscape().root;
        let built = build(
            &node,
            &WideSiblingFactory {
                comments_min_w: sibling_min_w,
            },
            None,
        );
        let video = built.video_path.last().expect("video").clone();
        let mut saved = FitLimits::default();
        apply_unlocked_limits(&built.paneds, &node, &video, &mut saved);

        built.root.set_halign(gtk4::Align::Start);
        built.root.set_valign(gtk4::Align::Start);
        built.root.set_hexpand(false);
        built.root.set_vexpand(false);
        built.root.set_size_request(1600, 1000);

        let win = gtk4::Window::new();
        win.set_default_size(2300, 1300);
        win.set_child(Some(&wrap_with_odd_rail(&built.root)));
        win.present();
        let _clock = start_clock(&video);
        assert!(wait_alloc(&video), "video never allocated");
        pump(&video, Duration::from_millis(80));

        let grid = video_grid_cell(&video, q);
        apply_fit_to_video_q(&video, &built.paneds, &node, dar, q, grid);
        apply_fit_limits(&built.paneds, &node, dar, &mut saved);
        pump(&video, Duration::from_millis(120));
        assert_locked_flush("wide-sib-initial", &video, "RB");

        let (h_paned, _) = built
            .paneds
            .iter()
            .find(|(_, p)| p.is_empty())
            .expect("h paned");
        let (v_paned, _) = built
            .paneds
            .iter()
            .find(|(_, p)| p.as_slice() == [0])
            .expect("v paned");
        let comments = h_paned.end_child().expect("comments");

        // Drag vertical handle to its extreme (and beyond what the 320px
        // comments column allows horizontally), follow, then release.
        let v_path = vec![0u8];
        v_paned.set_position(v_paned.max_position());
        follow_dar_drag(&v_path, &built.paneds, &node, dar);
        pump(&video, Duration::from_millis(80));
        release_dar_drag(&v_path, &video, &built.paneds, &node, dar, q);
        apply_fit_limits(&built.paneds, &node, dar, &mut saved);
        pump(&video, Duration::from_millis(120));

        let (vw, vh) = (f64::from(video.width()), f64::from(video.height()));
        assert!(
            layout_fit::holds_dar(vw, vh, dar, q),
            "wide-sibling drag release off DAR: {vw}x{vh}"
        );
        assert_locked_flush("wide-sib-release", &video, "RB");
        assert!(
            comments.width() >= sibling_min_w,
            "comments width {} dropped below natural min {sibling_min_w}",
            comments.width()
        );

        // Grow container and re-apply limits several times: the video cell
        // must expand freely rather than staying locked to the narrow limit.
        let narrow_w = video.width();
        built.root.set_size_request(2100, 1200);
        assert!(
            wait_until(&video, Duration::from_secs(2), || {
                video.width() > narrow_w + 100
            }),
            "video did not grow when window expanded (still {})",
            video.width()
        );
        pump(&video, Duration::from_millis(80));
        for _ in 0..3 {
            apply_fit_limits(&built.paneds, &node, dar, &mut saved);
            refit_landscape_after_resize(None, &video, &built.paneds, &node, dar, q);
            pump(&video, Duration::from_millis(80));
        }
        let (gw, gh) = (f64::from(video.width()), f64::from(video.height()));
        assert!(
            gw > f64::from(narrow_w) + 100.0,
            "repeated apply_fit_limits tightened/locked video width: {gw} vs {narrow_w}"
        );
        assert!(
            layout_fit::holds_dar(gw, gh, dar, q),
            "expanded wide-sibling refit off DAR: {gw}x{gh}"
        );
        assert_locked_flush("wide-sib-grown", &video, "RB");
        assert!(
            comments.width() >= sibling_min_w,
            "expanded comments width {} below natural min {sibling_min_w}",
            comments.width()
        );

        restore_fit_limits(&mut saved);
        win.close();
    }
}
