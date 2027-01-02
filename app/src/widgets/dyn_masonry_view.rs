//! Virtualized multi-column masonry widget for dynamics feeds (`GtkScrollable`).
//!
//! Mounts directly inside `adw::ClampScrollable` > `gtk4::ScrolledWindow` so it
//! preserves single-column 690 px centering, `ScrollTrigger` hysteresis,
//! `GridEndOverlay` end-of-list footers, UP-strip / space-header scroll
//! collapse, and `GifPlayer`'s four-layer visibility gating.
//!
//! Only cards intersecting the visible viewport plus an overscan margin are
//! bound at any time; off-screen cards are `unbind()`-ed and returned to a
//! bounded recycling pool (`MAX_IDLE_POOL`) so memory stays O(viewport) even
//! after dozens of pages.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::OnceLock;

use bili_api::DynPic;
use gtk4::gio;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, graphene, gsk};

use crate::cover_cache::CoverCache;
use crate::dyn_interact::DynActions;
use crate::feed_model::{
    DYN_SINGLE_COL_CELL, DYNAMICS_CLAMP_MAX, DynAction, dyn_pics_of, entry_orig_action,
};
use crate::link_open::LinkFn;
use crate::masonry::{
    MasonryLayout, NavDir, column_rect, effective_columns, estimate_dyn_card_height,
    is_narrow_dyn_column,
};
use crate::widgets::dyn_card::{DynCard, DynObject};

/// Maximum unbound `DynCard` instances kept in the idle recycling pool.
const MAX_IDLE_POOL: usize = 32;

/// Picture-click callback type for [`DynMasonryCallbacks`].
pub(crate) type DynMasonryPicFn = Rc<dyn Fn(Rc<[DynPic]>, usize)>;

/// Callbacks wired once onto every pooled [`DynCard`].
pub(crate) struct DynMasonryCallbacks {
    pub on_owner: Option<Rc<dyn Fn(i64, String)>>,
    pub on_pic: Option<DynMasonryPicFn>,
    pub on_orig: Option<Rc<dyn Fn(DynAction)>>,
    pub on_link: Option<LinkFn>,
    pub tab_open: Option<crate::tab_open::TabOpenHooks>,
}

#[derive(Clone, Copy)]
struct Measurement {
    column_width: i32,
    narrow: bool,
    width: i32,
    height: i32,
}

struct PoolSlot {
    measured: Cell<Option<Measurement>>,
    card: DynCard,
    /// Currently bound `gio::ListStore` index; resolved dynamically on click so
    /// recycled cards never open a stale item's pictures or original post.
    bound_index: Rc<Cell<Option<usize>>>,
}

struct MasonryInner {
    layout: MasonryLayout,
    active: BTreeMap<usize, PoolSlot>,
    idle: Vec<PoolSlot>,
    /// Last `narrow` flag applied to cards (`is_narrow_dyn_column(col_w)`).
    last_narrow: bool,
    /// Scroll offset (logical px) used by the most recent `size_allocate`.
    last_scroll_y: f64,
}

fn item_at(items: &gio::ListStore, index: usize) -> Option<DynObject> {
    let pos = u32::try_from(index).ok()?;
    items.item(pos).and_downcast::<DynObject>()
}

fn estimate_at(items: &gio::ListStore, index: usize, col_width: i32, narrow: bool) -> i32 {
    item_at(items, index)
        .map(|obj| estimate_dyn_card_height(obj.entry(), col_width, narrow))
        .unwrap_or(200)
}

fn recycle_slot(idle: &mut Vec<PoolSlot>, slot: PoolSlot) {
    slot.bound_index.set(None);
    slot.card.unbind();
    slot.card.set_child_visible(false);
    if idle.len() < MAX_IDLE_POOL {
        idle.push(slot);
    } else {
        slot.card.unparent();
    }
}

fn drain_active_for_recycle(inner: &mut MasonryInner) -> (Vec<DynCard>, Vec<DynCard>) {
    let mut to_hide = Vec::with_capacity(inner.active.len());
    let mut to_unparent = Vec::new();
    for (_, slot) in std::mem::take(&mut inner.active) {
        slot.bound_index.set(None);
        to_hide.push(slot.card.clone());
        if inner.idle.len() < MAX_IDLE_POOL {
            inner.idle.push(slot);
        } else {
            to_unparent.push(slot.card);
        }
    }
    (to_hide, to_unparent)
}

fn finish_recycle(to_hide: Vec<DynCard>, to_unparent: Vec<DynCard>) {
    for card in to_hide {
        card.unbind();
        card.set_child_visible(false);
    }
    for card in to_unparent {
        card.unparent();
    }
}

fn create_pool_slot(view: &DynMasonryView, callbacks: Option<&DynMasonryCallbacks>) -> PoolSlot {
    let card = DynCard::new();
    card.set_focusable(true);
    card.add_css_class(crate::theme::DYN_MASONRY_ITEM);
    let bound_index = Rc::new(Cell::new(None::<usize>));

    if let Some(cb) = callbacks {
        card.set_on_link(cb.on_link.clone());
        if let Some(hooks) = &cb.tab_open {
            card.set_tab_open(hooks.clone());
        }
        if let Some(on_owner) = &cb.on_owner {
            let on_owner = Rc::clone(on_owner);
            card.connect_owner_activated(move |_, mid, name| on_owner(mid, name.to_owned()));
        }
        if let Some(on_pic) = &cb.on_pic {
            let on_pic = Rc::clone(on_pic);
            let weak = view.downgrade();
            let bound = Rc::clone(&bound_index);
            card.connect_pic_activated(move |_, nested, index| {
                let Some(view) = weak.upgrade() else {
                    return;
                };
                let Some(item_idx) = bound.get() else {
                    return;
                };
                let Some(dyn_object) = view.item_at(item_idx) else {
                    return;
                };
                let pics = dyn_pics_of(dyn_object.entry(), nested);
                let index = index as usize;
                if index < pics.len() {
                    on_pic(Rc::from(pics), index);
                }
            });
        }
        if let Some(on_orig) = &cb.on_orig {
            let on_orig = Rc::clone(on_orig);
            let weak = view.downgrade();
            let bound = Rc::clone(&bound_index);
            card.connect_orig_activated(move |_| {
                let Some(view) = weak.upgrade() else {
                    return;
                };
                let Some(item_idx) = bound.get() else {
                    return;
                };
                let action = view
                    .item_at(item_idx)
                    .and_then(|object| entry_orig_action(object.entry()));
                if let Some(action) = action {
                    on_orig(action);
                }
            });
        }
    }

    // Bubble-phase release activation: inner controls (ReplyText drag/selection,
    // DynOrigBlock, author avatar/name, picture tiles, topic pills, action-row
    // buttons) claim their own sequences first, automatically cancelling this
    // gesture before `released` fires.
    let click = gtk4::GestureClick::new();
    click.set_button(gdk::BUTTON_PRIMARY);
    {
        let weak_view = view.downgrade();
        let weak_card = card.downgrade();
        let bound = Rc::clone(&bound_index);
        click.connect_released(move |gesture, _, x, y| {
            let (Some(view), Some(card)) = (weak_view.upgrade(), weak_card.upgrade()) else {
                return;
            };
            if x < 0.0 || y < 0.0 || x > f64::from(card.width()) || y > f64::from(card.height()) {
                return;
            }
            if let Some(idx) = bound.get() {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                view.emit_by_name::<()>("activate", &[&(idx as u32)]);
            }
        });
    }
    card.add_controller(click);

    // Keyboard activation & arrow navigation when the card itself holds focus
    // (never intercepts keys aimed at inner buttons).
    let keys = gtk4::EventControllerKey::new();
    {
        let weak_view = view.downgrade();
        let weak_card = card.downgrade();
        let bound = Rc::clone(&bound_index);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let (Some(view), Some(card)) = (weak_view.upgrade(), weak_card.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            if !card.is_focus() {
                return glib::Propagation::Proceed;
            }
            if crate::pages::home::is_menu_key(key, mods) && card.popup_tab_menu(None) {
                return glib::Propagation::Stop;
            }
            let Some(idx) = bound.get() else {
                return glib::Propagation::Proceed;
            };
            match key {
                gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space => {
                    view.emit_by_name::<()>("activate", &[&(idx as u32)]);
                    glib::Propagation::Stop
                }
                gdk::Key::Up => {
                    if view.focus_neighbor(idx, NavDir::Up) {
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    }
                }
                gdk::Key::Down => {
                    if view.focus_neighbor(idx, NavDir::Down) {
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    }
                }
                gdk::Key::Left => {
                    if view.focus_neighbor(idx, NavDir::Left) {
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    }
                }
                gdk::Key::Right => {
                    if view.focus_neighbor(idx, NavDir::Right) {
                        glib::Propagation::Stop
                    } else {
                        glib::Propagation::Proceed
                    }
                }
                _ => glib::Propagation::Proceed,
            }
        });
    }
    card.add_controller(keys);

    // Keep keyboard-focused cards (Tab / Shift+Tab / arrow navigation) scrolled
    // into view when focus lands on an overscan or partially clipped card.
    {
        let weak_view = view.downgrade();
        let bound = Rc::clone(&bound_index);
        card.connect_has_focus_notify(move |card| {
            if !card.has_focus() {
                return;
            }
            if let (Some(view), Some(idx)) = (weak_view.upgrade(), bound.get()) {
                view.ensure_slot_visible(idx);
            }
        });
    }

    card.set_child_visible(false);
    card.set_parent(view);

    PoolSlot {
        card,
        bound_index,
        measured: Cell::default(),
    }
}

mod imp {
    use super::*;

    pub struct DynMasonryView {
        pub(super) hadjustment: RefCell<Option<gtk4::Adjustment>>,
        pub(super) vadjustment: RefCell<Option<gtk4::Adjustment>>,
        pub(super) vadj_handler: RefCell<Option<(gtk4::Adjustment, glib::SignalHandlerId)>>,
        pub(super) hscroll_policy: Cell<gtk4::ScrollablePolicy>,
        pub(super) vscroll_policy: Cell<gtk4::ScrollablePolicy>,
        /// Guards `vadj.configure` inside `size_allocate` so our own
        /// `value-changed` listener never re-queues an allocation.
        pub(super) updating_adj: Cell<bool>,
        resize_pending: Cell<bool>,
        pub(super) items: RefCell<Option<gio::ListStore>>,
        pub(super) items_handler: RefCell<Option<(gio::ListStore, glib::SignalHandlerId)>>,
        pub(super) cache: RefCell<Option<Rc<CoverCache>>>,
        pub(super) actions: RefCell<Option<Rc<DynActions>>>,
        pub(super) callbacks: RefCell<Option<Rc<DynMasonryCallbacks>>>,
        pub(super) inner: RefCell<MasonryInner>,
        pub(super) pending_scroll: Cell<Option<f64>>,
        pub(super) pending_focus: Cell<Option<usize>>,
        pub(super) bottom_reserve: Cell<i32>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DynMasonryView {
        const NAME: &'static str = "BilinuxDynMasonryView";
        type Type = super::DynMasonryView;
        type ParentType = gtk4::Widget;
        type Interfaces = (gtk4::Scrollable,);

        fn new() -> Self {
            Self {
                hadjustment: RefCell::new(None),
                vadjustment: RefCell::new(None),
                vadj_handler: RefCell::new(None),
                hscroll_policy: Cell::new(gtk4::ScrollablePolicy::Minimum),
                vscroll_policy: Cell::new(gtk4::ScrollablePolicy::Minimum),
                resize_pending: Cell::default(),
                updating_adj: Cell::new(false),
                items: RefCell::new(None),
                items_handler: RefCell::new(None),
                cache: RefCell::new(None),
                actions: RefCell::new(None),
                callbacks: RefCell::new(None),
                inner: RefCell::new(MasonryInner {
                    layout: MasonryLayout::new(1),
                    active: BTreeMap::new(),
                    idle: Vec::new(),
                    last_narrow: false,
                    last_scroll_y: 0.0,
                }),
                pending_scroll: Cell::new(None),
                pending_focus: Cell::new(None),
                bottom_reserve: Cell::new(0),
            }
        }
    }

    impl ObjectImpl for DynMasonryView {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: OnceLock<Vec<glib::subclass::Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("activate")
                        .param_types([u32::static_type()])
                        .run_first()
                        .build(),
                ]
            })
        }

        fn properties() -> &'static [glib::ParamSpec] {
            static PROPS: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPS.get_or_init(|| {
                vec![
                    glib::ParamSpecOverride::for_interface::<gtk4::Scrollable>("hadjustment"),
                    glib::ParamSpecOverride::for_interface::<gtk4::Scrollable>("vadjustment"),
                    glib::ParamSpecOverride::for_interface::<gtk4::Scrollable>("hscroll-policy"),
                    glib::ParamSpecOverride::for_interface::<gtk4::Scrollable>("vscroll-policy"),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            match pspec.name() {
                "hadjustment" => {
                    let adj = value.get::<Option<gtk4::Adjustment>>().ok().flatten();
                    *self.hadjustment.borrow_mut() = adj;
                    self.obj().queue_allocate();
                }
                "vadjustment" => {
                    let old_handler = self.vadj_handler.borrow_mut().take();
                    if let Some((old, id)) = old_handler {
                        old.disconnect(id);
                    }
                    let adj = value.get::<Option<gtk4::Adjustment>>().ok().flatten();
                    if let Some(adj) = &adj {
                        let weak = self.obj().downgrade();
                        let id = adj.connect_value_changed(move |adj| {
                            if let Some(view) = weak.upgrade()
                                && !view.imp().updating_adj.get()
                            {
                                view.imp().pending_scroll.set(None);
                                view.sync_before_layout(adj.value());
                                view.queue_allocate();
                            }
                        });
                        *self.vadj_handler.borrow_mut() = Some((adj.clone(), id));
                    }
                    *self.vadjustment.borrow_mut() = adj;
                    self.obj().queue_allocate();
                }
                "hscroll-policy" => {
                    if let Ok(policy) = value.get::<gtk4::ScrollablePolicy>() {
                        self.hscroll_policy.set(policy);
                    }
                }
                "vscroll-policy" => {
                    if let Ok(policy) = value.get::<gtk4::ScrollablePolicy>() {
                        self.vscroll_policy.set(policy);
                    }
                }
                name => unreachable!("unknown DynMasonryView property {name}"),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "hadjustment" => self.hadjustment.borrow().to_value(),
                "vadjustment" => self.vadjustment.borrow().to_value(),
                "hscroll-policy" => self.hscroll_policy.get().to_value(),
                "vscroll-policy" => self.vscroll_policy.get().to_value(),
                name => unreachable!("unknown DynMasonryView property {name}"),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_overflow(gtk4::Overflow::Hidden);
            obj.add_css_class(crate::theme::DYN_MASONRY);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }

        fn dispose(&self) {
            let items_handler = self.items_handler.borrow_mut().take();
            if let Some((items, id)) = items_handler {
                items.disconnect(id);
            }
            let vadj_handler = self.vadj_handler.borrow_mut().take();
            if let Some((vadj, id)) = vadj_handler {
                vadj.disconnect(id);
            }
            self.vadjustment.replace(None);
            self.hadjustment.replace(None);
            let (active, idle) = {
                let mut inner = self.inner.borrow_mut();
                inner.layout.clear();
                (
                    std::mem::take(&mut inner.active),
                    std::mem::take(&mut inner.idle),
                )
            };
            for (_, slot) in active {
                slot.bound_index.set(None);
                slot.card.unbind();
                slot.card.unparent();
            }
            for slot in idle {
                slot.bound_index.set(None);
                slot.card.unparent();
            }
            self.items.replace(None);
            self.cache.replace(None);
            self.actions.replace(None);
            self.callbacks.replace(None);
        }
    }

    impl WidgetImpl for DynMasonryView {
        fn measure(&self, orientation: gtk4::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            // A descendant queue_resize invalidates our GTK request cache.
            // A scroll-only queue_allocate leaves it intact. should_layout()
            // merely tests visibility and surface ownership.
            self.resize_pending.set(true);
            match orientation {
                gtk4::Orientation::Horizontal => {
                    let max_cols = i32::from(self.inner.borrow().layout.max_columns());
                    let nat = if max_cols <= 1 {
                        DYNAMICS_CLAMP_MAX
                    } else {
                        DYN_SINGLE_COL_CELL * max_cols
                    };
                    (0, nat, -1, -1)
                }
                gtk4::Orientation::Vertical => (0, 0, -1, -1),
                _ => (0, 0, -1, -1),
            }
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            if width <= 0 || height <= 0 {
                return;
            }
            let obj = self.obj();
            let vadj = self.vadjustment.borrow().clone();
            let hadj = self.hadjustment.borrow().clone();
            let items = self.items.borrow().clone();
            let cache = self.cache.borrow().clone();
            let actions = self.actions.borrow().clone();

            let pending_scroll = self.pending_scroll.take();
            let mut scroll_y =
                pending_scroll.unwrap_or_else(|| vadj.as_ref().map_or(0.0, |a| a.value()));
            if !scroll_y.is_finite() || scroll_y < 0.0 {
                scroll_y = 0.0;
            }

            let (total_h, card_to_focus, deferred_hide, deferred_unparent) = {
                let mut inner = self.inner.borrow_mut();
                let mut deferred_hide = Vec::new();
                let mut deferred_unparent = Vec::new();
                let max_cols = inner.layout.max_columns();
                let new_cols = effective_columns(width, max_cols);
                let (_, col_w) = column_rect(0, new_cols, width);
                let narrow = is_narrow_dyn_column(col_w);
                let narrow_changed = inner.last_narrow != narrow;
                inner.last_narrow = narrow;
                if narrow_changed {
                    for slot in inner.active.values() {
                        slot.card.set_narrow(narrow);
                    }
                }

                if let Some(items_ref) = items.as_ref() {
                    if inner.layout.viewport_width() == 0 {
                        let anchored = inner.layout.reflow_new_columns(
                            width,
                            new_cols,
                            scroll_y,
                            |idx, col_w| estimate_at(items_ref, idx, col_w, narrow),
                        );
                        if pending_scroll.is_none() {
                            scroll_y = anchored;
                        }
                    } else if new_cols != inner.layout.effective_columns() {
                        scroll_y = inner.layout.reflow_new_columns(
                            width,
                            new_cols,
                            scroll_y,
                            |idx, col_w| estimate_at(items_ref, idx, col_w, narrow),
                        );
                    } else if width != inner.layout.viewport_width() || narrow_changed {
                        inner.layout.relayout_same_columns(width, |idx, col_w| {
                            estimate_at(items_ref, idx, col_w, narrow)
                        });
                    }
                } else {
                    inner
                        .layout
                        .reflow_new_columns(width, new_cols, 0.0, |_, _| 1);
                    scroll_y = 0.0;
                }

                let overscan = (f64::from(height) * 0.75).clamp(400.0, 900.0);
                let mut wanted = Vec::new();
                if self.resize_pending.take() {
                    for slot in inner.active.values() {
                        slot.measured.set(None);
                    }
                }

                let reserve = if items.as_ref().is_some_and(|m| m.n_items() > 0) {
                    self.bottom_reserve.get()
                } else {
                    0
                };

                if let (Some(items_ref), Some(cache_ref)) = (items.as_ref(), cache.as_ref()) {
                    for _pass in 0..2 {
                        let max_scroll = f64::from(
                            (inner.layout.total_height().saturating_add(reserve) - height).max(0),
                        );
                        scroll_y = scroll_y.clamp(0.0, max_scroll);
                        inner.layout.visible_indices(
                            scroll_y,
                            f64::from(height),
                            overscan,
                            &mut wanted,
                        );

                        obj.sync_slots(&mut inner, &wanted, items_ref, cache_ref, actions.as_ref());

                        let mut col_deltas = [0.0f64; crate::masonry::MAX_MASONRY_COLUMNS];
                        let mut max_abs_diff = 0i32;
                        for &idx in &wanted {
                            let Some(slot_info) = inner.layout.slot(idx) else {
                                continue;
                            };
                            let (_, col_w) = inner.layout.column_rect(slot_info.col);
                            let slot = &inner.active[&idx];
                            let real_h = match slot.measured.get() {
                                Some(m) if m.column_width == col_w && m.narrow == narrow => {
                                    m.height
                                }
                                _ => {
                                    let width = col_w.max(
                                        slot.card.measure(gtk4::Orientation::Horizontal, -1).0,
                                    );
                                    let height = slot
                                        .card
                                        .measure(gtk4::Orientation::Vertical, width)
                                        .1
                                        .max(1);
                                    slot.measured.set(Some(Measurement {
                                        column_width: col_w,
                                        narrow,
                                        width,
                                        height,
                                    }));
                                    height
                                }
                            };
                            if real_h == slot_info.height {
                                continue;
                            }
                            let diff = (real_h - slot_info.height).abs();
                            if diff > max_abs_diff {
                                max_abs_diff = diff;
                            }
                            let delta = inner.layout.reconcile_height(idx, real_h, scroll_y);
                            if delta != 0.0 {
                                col_deltas[usize::from(slot_info.col)] += delta;
                            }
                        }

                        let mut changed_cols = 0u32;
                        let mut sum_delta = 0.0f64;
                        for &d in &col_deltas[..inner.layout.effective_columns()] {
                            if d != 0.0 {
                                changed_cols += 1;
                                sum_delta += d;
                            }
                        }
                        let scroll_delta = if changed_cols > 0 {
                            sum_delta / f64::from(changed_cols)
                        } else {
                            0.0
                        };

                        scroll_y = (scroll_y + scroll_delta).max(0.0);
                        let max_scroll = f64::from(
                            (inner.layout.total_height().saturating_add(reserve) - height).max(0),
                        );
                        scroll_y = scroll_y.clamp(0.0, max_scroll);
                        if max_abs_diff == 0 && scroll_delta.abs() < 0.5 {
                            break;
                        }
                    }
                } else {
                    let (hide, unparent) = drain_active_for_recycle(&mut inner);
                    deferred_hide = hide;
                    deferred_unparent = unparent;
                }

                inner.last_scroll_y = scroll_y;
                let pending_focus = self.pending_focus.take();
                let mut card_to_focus = None;

                for (&idx, slot) in &inner.active {
                    let Some(info) = inner.layout.slot(idx) else {
                        continue;
                    };
                    let (x, col_w) = inner.layout.column_rect(info.col);
                    let alloc_w = slot.measured.get().map_or(col_w, |m| m.width);
                    let offset =
                        graphene::Point::new(x as f32, (f64::from(info.y) - scroll_y) as f32);
                    slot.card.allocate(
                        alloc_w,
                        info.height,
                        -1,
                        Some(gsk::Transform::new().translate(&offset)),
                    );
                    if pending_focus == Some(idx) {
                        card_to_focus = Some(slot.card.clone());
                    }
                }

                (
                    inner.layout.total_height().saturating_add(reserve),
                    card_to_focus,
                    deferred_hide,
                    deferred_unparent,
                )
            };

            // All RefCell borrows released before touching recycled cards,
            // adjustments, or focus.
            finish_recycle(deferred_hide, deferred_unparent);
            if let Some(vadj) = vadj {
                let page = f64::from(height);
                let upper = f64::from(total_h).max(page);
                let val = scroll_y.clamp(0.0, (upper - page).max(0.0));
                let step = (page * 0.1).max(32.0);
                let page_inc = (page * 0.9).max(1.0);
                if (vadj.upper() - upper).abs() > 0.5
                    || (vadj.page_size() - page).abs() > 0.5
                    || vadj.value() != val
                {
                    self.updating_adj.set(true);
                    vadj.configure(val, 0.0, upper, step, page_inc, page);
                    self.updating_adj.set(false);
                }
            }
            if let Some(hadj) = hadj {
                let w = f64::from(width);
                if (hadj.upper() - w).abs() > 0.5
                    || (hadj.page_size() - w).abs() > 0.5
                    || hadj.value().abs() > 0.5
                {
                    self.updating_adj.set(true);
                    hadj.configure(0.0, 0.0, w, (w * 0.1).max(16.0), (w * 0.9).max(1.0), w);
                    self.updating_adj.set(false);
                }
            }
            if let Some(card) = card_to_focus {
                card.grab_focus();
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let height = obj.height();
            if height <= 0 {
                return;
            }
            let visible_cards: Vec<DynCard> = {
                let inner = self.inner.borrow();
                let sy = inner.last_scroll_y;
                inner
                    .active
                    .iter()
                    .filter_map(|(&idx, slot)| {
                        let info = inner.layout.slot(idx)?;
                        let rel_y = f64::from(info.y) - sy;
                        (rel_y + f64::from(info.height) > 0.0 && rel_y < f64::from(height))
                            .then(|| slot.card.clone())
                    })
                    .collect()
            };
            for card in visible_cards {
                obj.snapshot_child(&card, snapshot);
            }
        }
    }

    impl ScrollableImpl for DynMasonryView {
        fn border(&self) -> Option<gtk4::Border> {
            None
        }
    }
}

glib::wrapper! {
    pub struct DynMasonryView(ObjectSubclass<imp::DynMasonryView>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Scrollable;
}

impl DynMasonryView {
    pub(crate) fn new(
        items: &gio::ListStore,
        cache: &Rc<CoverCache>,
        callbacks: DynMasonryCallbacks,
        actions: Option<Rc<DynActions>>,
    ) -> Self {
        let this: Self = glib::Object::new();
        let imp = this.imp();
        *imp.items.borrow_mut() = Some(items.clone());
        *imp.cache.borrow_mut() = Some(Rc::clone(cache));
        *imp.actions.borrow_mut() = actions;
        *imp.callbacks.borrow_mut() = Some(Rc::new(callbacks));

        let weak = this.downgrade();
        let handler = items.connect_items_changed(move |_, pos, removed, added| {
            if let Some(view) = weak.upgrade() {
                view.on_items_changed(pos, removed, added);
            }
        });
        *imp.items_handler.borrow_mut() = Some((items.clone(), handler));

        let existing = items.n_items();
        if existing > 0 {
            this.on_items_changed(0, 0, existing);
        }
        this
    }

    /// Emitted when an item is activated via click or Enter/Space.
    pub fn connect_activate<F: Fn(&Self, u32) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("activate", false, move |values| {
            let view = values[0].get::<DynMasonryView>().expect("masonry view arg");
            let position = values[1].get::<u32>().expect("position arg");
            f(&view, position);
            None
        })
    }

    /// Configured maximum columns (`1..=3`). Does not clear or reload items.
    pub fn set_max_columns(&self, columns: u8) {
        let clamped = columns.clamp(1, 3);
        let changed = {
            let mut inner = self.imp().inner.borrow_mut();
            if inner.layout.max_columns() == clamped {
                false
            } else {
                inner.layout.set_max_columns(clamped);
                true
            }
        };
        if changed {
            self.queue_resize();
        }
    }

    pub fn max_columns(&self) -> u8 {
        self.imp().inner.borrow().layout.max_columns()
    }

    pub fn set_bottom_reserve(&self, px: i32) {
        let px = px.max(0);
        if self.imp().bottom_reserve.replace(px) != px {
            self.queue_allocate();
        }
    }

    pub fn bottom_reserve(&self) -> i32 {
        self.imp().bottom_reserve.get()
    }

    fn item_at(&self, index: usize) -> Option<DynObject> {
        let items = self.imp().items.borrow();
        item_at(items.as_ref()?, index)
    }

    fn sync_before_layout(&self, scroll: f64) {
        let imp = self.imp();
        if !self.is_mapped() || self.height() <= 0 {
            return;
        }
        let Ok(mut inner) = imp.inner.try_borrow_mut() else {
            return;
        };
        if inner.layout.viewport_width() != self.width() {
            return;
        }
        let (Some(items), Some(cache)) = (imp.items.borrow().clone(), imp.cache.borrow().clone())
        else {
            return;
        };
        let height = f64::from(self.height());
        let mut wanted = Vec::new();
        inner.layout.visible_indices(
            scroll,
            height,
            (height * 0.75).clamp(400.0, 900.0),
            &mut wanted,
        );
        self.sync_slots(
            &mut inner,
            &wanted,
            &items,
            &cache,
            imp.actions.borrow().as_ref(),
        );
    }

    fn sync_slots(
        &self,
        inner: &mut MasonryInner,
        wanted: &[usize],
        items: &gio::ListStore,
        cache: &Rc<CoverCache>,
        actions: Option<&Rc<DynActions>>,
    ) {
        let leaving: Vec<_> = inner
            .active
            .keys()
            .copied()
            .filter(|idx| wanted.binary_search(idx).is_err())
            .collect();
        let mut reuse = Vec::new();
        for idx in leaving {
            let slot = inner.active.remove(&idx).unwrap();
            if slot
                .card
                .state_flags()
                .contains(gtk4::StateFlags::FOCUS_WITHIN)
            {
                recycle_slot(&mut inner.idle, slot);
            } else {
                reuse.push(slot);
            }
        }
        for &idx in wanted {
            if inner.active.contains_key(&idx) {
                continue;
            }
            let slot = reuse.pop().or_else(|| inner.idle.pop()).unwrap_or_else(|| {
                create_pool_slot(self, self.imp().callbacks.borrow().as_deref())
            });
            let recycled = slot.bound_index.replace(Some(idx)).is_some();
            slot.measured.set(None);
            slot.card.set_narrow(inner.last_narrow);
            if let Some(item) = item_at(items, idx) {
                slot.card.bind(&item, cache, actions);
            }
            if !recycled {
                slot.card.set_child_visible(true);
            }
            inner.active.insert(idx, slot);
        }
        for slot in reuse {
            recycle_slot(&mut inner.idle, slot);
        }
    }

    fn on_items_changed(&self, pos: u32, removed: u32, added: u32) {
        let items = {
            let guard = self.imp().items.borrow();
            match guard.as_ref() {
                Some(items) => items.clone(),
                None => return,
            }
        };
        let n = items.n_items() as usize;
        let pos_usize = pos as usize;
        let removed_usize = removed as usize;
        let added_usize = added as usize;

        let (to_hide, to_unparent) = {
            let mut inner = self.imp().inner.borrow_mut();
            let max_cols = inner.layout.max_columns();
            let eff_fallback = inner.layout.effective_columns();
            let vw = inner.layout.viewport_width();
            let fallback_w = if vw > 0 {
                vw
            } else if max_cols >= 2 {
                DYN_SINGLE_COL_CELL * i32::from(max_cols)
            } else {
                DYNAMICS_CLAMP_MAX
            };
            let (_, fallback_col_w) = column_rect(0, eff_fallback, fallback_w);
            let narrow = is_narrow_dyn_column(fallback_col_w);
            if n == 0 {
                let recycled = drain_active_for_recycle(&mut inner);
                inner.layout.clear();
                inner.last_scroll_y = 0.0;
                self.imp().pending_focus.set(None);
                self.imp().pending_scroll.set(Some(0.0));
                recycled
            } else if removed_usize == 0 && pos_usize == inner.layout.len() && added_usize > 0 {
                for idx in pos_usize..(pos_usize + added_usize) {
                    let col = inner.layout.next_append_column();
                    let (_, col_w) = column_rect(col, eff_fallback, fallback_w);
                    let est = estimate_at(&items, idx, col_w, narrow);
                    inner.layout.append_items([est]);
                }
                (Vec::new(), Vec::new())
            } else {
                let recycled = drain_active_for_recycle(&mut inner);
                inner.layout.clear();
                for idx in 0..n {
                    let col = inner.layout.next_append_column();
                    let (_, col_w) = column_rect(col, eff_fallback, fallback_w);
                    let est = estimate_at(&items, idx, col_w, narrow);
                    inner.layout.append_items([est]);
                }
                recycled
            }
        };
        finish_recycle(to_hide, to_unparent);

        if self.width() > 0 && self.height() > 0 {
            self.queue_allocate();
        } else {
            self.queue_resize();
        }
    }

    fn scroll_for_slot(
        slot: crate::masonry::MasonrySlot,
        cur_scroll: f64,
        viewport_h: i32,
    ) -> Option<f64> {
        if viewport_h <= 0 {
            return None;
        }
        let top = f64::from(slot.y);
        let bottom = f64::from(slot.y + slot.height);
        let vh = f64::from(viewport_h);
        if top < cur_scroll {
            Some(top.max(0.0))
        } else if bottom > cur_scroll + vh {
            let desired = if f64::from(slot.height) <= vh {
                bottom - vh
            } else {
                top
            };
            Some(desired.max(0.0))
        } else {
            None
        }
    }

    fn ensure_slot_visible(&self, index: usize) {
        let viewport_h = self.height();
        let vadj = self.imp().vadjustment.borrow().clone();
        let new_scroll = {
            let inner = self.imp().inner.borrow();
            let Some(slot) = inner.layout.slot(index) else {
                return;
            };
            let cur_scroll = vadj.as_ref().map_or(inner.last_scroll_y, |a| a.value());
            Self::scroll_for_slot(slot, cur_scroll, viewport_h)
        };
        if let (Some(vadj), Some(scroll)) = (vadj, new_scroll) {
            vadj.set_value(scroll);
        }
    }

    fn focus_neighbor(&self, current_idx: usize, dir: NavDir) -> bool {
        let viewport_h = self.height();
        let vadj = self.imp().vadjustment.borrow().clone();
        let (target_idx, target_slot, existing_card, cur_scroll) = {
            let inner = self.imp().inner.borrow();
            let Some(target_idx) = inner.layout.neighbor(current_idx, dir) else {
                return false;
            };
            let Some(target_slot) = inner.layout.slot(target_idx) else {
                return false;
            };
            let card = inner.active.get(&target_idx).map(|s| s.card.clone());
            let scroll = vadj.as_ref().map_or(inner.last_scroll_y, |a| a.value());
            (target_idx, target_slot, card, scroll)
        };

        let new_scroll = Self::scroll_for_slot(target_slot, cur_scroll, viewport_h);

        if let Some(card) = existing_card {
            card.grab_focus();
            if let (Some(vadj), Some(scroll)) = (vadj, new_scroll) {
                vadj.set_value(scroll);
            }
        } else {
            self.imp().pending_focus.set(Some(target_idx));
            if let (Some(vadj), Some(scroll)) = (vadj, new_scroll) {
                vadj.set_value(scroll);
            } else if let Some(scroll) = new_scroll {
                self.imp().pending_scroll.set(Some(scroll));
            }
            self.queue_allocate();
        }
        true
    }

    #[cfg(test)]
    fn active_count(&self) -> usize {
        self.imp().inner.borrow().active.len()
    }

    #[cfg(test)]
    fn idle_count(&self) -> usize {
        self.imp().inner.borrow().idle.len()
    }

    #[cfg(test)]
    fn effective_columns(&self) -> usize {
        self.imp().inner.borrow().layout.effective_columns()
    }

    #[cfg(test)]
    fn slot(&self, index: usize) -> Option<crate::masonry::MasonrySlot> {
        self.imp().inner.borrow().layout.slot(index)
    }

    #[cfg(test)]
    fn active_card(&self, index: usize) -> Option<DynCard> {
        self.imp()
            .inner
            .borrow()
            .active
            .get(&index)
            .map(|s| s.card.clone())
    }

    #[cfg(test)]
    fn layout_len(&self) -> usize {
        self.imp().inner.borrow().layout.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    use bili_api::{
        DynAuthor, DynBody, DynContent, DynForward, DynPic, DynStat, DynTopic, DynamicsEntry,
        RichNode,
    };
    use libadwaita as adw;

    use crate::dyn_interact::DynStateStore;
    use crate::feed_model::GRID_MARGIN;
    use crate::gif_decode::{AnimatedFrame, AnimatedImage, DecodedImage};
    use crate::pages::home::apply_dyn_clamp;
    use crate::widgets::grid_end::{END_FOOTER_RESERVE, GridEndOverlay};

    fn entry(id: u32, text: &str, body: DynBody) -> DynamicsEntry {
        DynamicsEntry {
            dyn_id: id.to_string(),
            author: DynAuthor {
                mid: i64::from(id) + 10,
                name: format!("UP{id}"),
                ..Default::default()
            },
            pinned: false,
            stat: DynStat::default(),
            content: DynContent {
                topic: None,
                title: None,
                nodes: if text.is_empty() {
                    Vec::new()
                } else {
                    vec![RichNode::Text(text.to_owned())]
                },
                truncated: false,
                article: false,
                body,
            },
        }
    }

    fn tall_pics_entry(id: u32) -> DynamicsEntry {
        let pics = vec![
            DynPic {
                url: String::new(),
                width: 600,
                height: 600,
            };
            9
        ];
        entry(
            id,
            "第一行很长的正文内容用来拉高卡片高度\n第二行\n第三行\n第四行\n第五行",
            DynBody::Pics(pics),
        )
    }

    fn short_entry(id: u32) -> DynamicsEntry {
        entry(id, "短动态", DynBody::Text)
    }

    fn pump_ms(ms: u64) {
        let ctx = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            while ctx.iteration(false) {}
            std::thread::sleep(Duration::from_millis(4));
        }
    }

    fn count_paints(win: &gtk4::Window, ms: u64) -> u32 {
        let clock = win.frame_clock().expect("frame clock");
        let paints = Rc::new(Cell::new(0u32));
        let p = Rc::clone(&paints);
        let id = clock.connect_after_paint(move |_| p.set(p.get() + 1));
        let ctx = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            glib::timeout_add_local_once(Duration::from_millis(10), || {});
            ctx.iteration(true);
        }
        clock.disconnect(id);
        paints.get()
    }

    fn make_solid(r: u8, g: u8, b: u8) -> gdk::Texture {
        let mut bytes = Vec::with_capacity(16 * 16 * 4);
        for _ in 0..(16 * 16) {
            bytes.extend_from_slice(&[r, g, b, 255]);
        }
        gdk::MemoryTexture::new(
            16,
            16,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(bytes),
            16 * 4,
        )
        .upcast()
    }

    // One combined GTK test so GTK is initialized on a single thread per process.
    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24 -extension RANDR' cargo test -p bilinux dyn_masonry_widget_checks -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn dyn_masonry_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        crate::theme::install();
        crate::pages::home::install_css();
        gtk4::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);

        check_staggered_clamp_virtualization_and_columns();
        check_xdotool_drag_click_and_keyboard();
        check_gif_gating_and_idle_paints();
    }

    fn check_staggered_clamp_virtualization_and_columns() {
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let store = DynStateStore::new();
        let items = gio::ListStore::new::<DynObject>();

        // Item 0: tall 9-pic card; Item 1: short text card; Item 2: short text card.
        // In 2-column masonry, item 2 must land right below item 1 in col 1 (no big gap!).
        items.append(&DynObject::new(tall_pics_entry(0), &store));
        items.append(&DynObject::new(short_entry(1), &store));
        items.append(&DynObject::new(short_entry(2), &store));

        let view = DynMasonryView::new(
            &items,
            &cache,
            DynMasonryCallbacks {
                on_owner: None,
                on_pic: None,
                on_orig: None,
                on_link: None,
                tab_open: None,
            },
            None,
        );
        view.set_margin_start(GRID_MARGIN);
        view.set_margin_end(GRID_MARGIN);
        let clamp = adw::ClampScrollable::builder()
            .child(&view)
            .hexpand(true)
            .vexpand(true)
            .unit(adw::LengthUnit::Px)
            .build();
        let scrolled = gtk4::ScrolledWindow::builder()
            .overlay_scrolling(false)
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .child(&clamp)
            .build();
        let end_overlay = GridEndOverlay::for_widget(&scrolled, &view);
        let vadj = scrolled.vadjustment();

        let win = gtk4::Window::builder()
            .decorated(false)
            .default_width(1280)
            .default_height(720)
            .child(end_overlay.widget())
            .build();

        // 1. Wide window (2200x720): 1/2/3 cols all cap at DYN_SINGLE_COL_CELL (504)
        // and stay centered with wide card padding.
        win.set_default_size(2200, 720);
        view.set_max_columns(1);
        apply_dyn_clamp(&clamp, 1);
        win.present();
        pump_ms(180);

        assert_eq!(view.effective_columns(), 1);
        assert_eq!(
            view.width(),
            DYN_SINGLE_COL_CELL,
            "1-col home masonry width must equal DYN_SINGLE_COL_CELL"
        );
        let card0 = view.active_card(0).expect("card 0 active");
        assert!(
            !card0
                .first_child()
                .expect("surface")
                .has_css_class(crate::theme::DYN_CARD_NARROW),
            "1-col mode must use wide card padding"
        );

        view.set_max_columns(2);
        apply_dyn_clamp(&clamp, 2);
        pump_ms(180);
        assert_eq!(view.effective_columns(), 2);
        assert_eq!(view.width(), DYN_SINGLE_COL_CELL * 2);
        let card0 = view.active_card(0).expect("card 0 active");
        assert!(
            !card0
                .first_child()
                .expect("surface")
                .has_css_class(crate::theme::DYN_CARD_NARROW),
            "wide 2-col cards (504px >= 460px) must keep wide card padding"
        );
        let s0 = view.slot(0).expect("slot 0");
        let s1 = view.slot(1).expect("slot 1");
        let s2 = view.slot(2).expect("slot 2");
        assert_eq!(s0.col, 0);
        assert_eq!(s1.col, 1);
        assert_eq!(s2.col, 1, "item 2 must go into shorter column 1");
        assert_eq!(s2.y, s1.height, "item 2 must sit flush below item 1");
        assert!(
            s2.y < s0.height,
            "staggered col 1 item 2 (y={}) must start above tall col 0 bottom ({})",
            s2.y,
            s0.height
        );

        view.set_max_columns(3);
        apply_dyn_clamp(&clamp, 3);
        pump_ms(180);
        assert_eq!(view.effective_columns(), 3);
        assert_eq!(view.width(), DYN_SINGLE_COL_CELL * 3);
        let card0 = view.active_card(0).expect("card 0 active");
        assert!(
            !card0
                .first_child()
                .expect("surface")
                .has_css_class(crate::theme::DYN_CARD_NARROW),
            "wide 3-col cards (504px >= 460px) must keep wide card padding"
        );

        // 2. Medium window (1280x720): 2-col stays wide (col_w 504); 3-col switches narrow (col_w ~408).
        win.set_default_size(1280, 720);
        view.set_max_columns(2);
        apply_dyn_clamp(&clamp, 2);
        pump_ms(180);
        assert_eq!(view.effective_columns(), 2);
        assert!(view.width() <= DYN_SINGLE_COL_CELL * 2);
        let card0 = view.active_card(0).expect("card 0 active");
        assert!(
            !card0
                .first_child()
                .expect("surface")
                .has_css_class(crate::theme::DYN_CARD_NARROW),
            "1280px 2-col cards (504px >= 460px) must stay wide"
        );

        view.set_max_columns(3);
        apply_dyn_clamp(&clamp, 3);
        pump_ms(180);
        assert_eq!(view.effective_columns(), 3);
        let card0 = view.active_card(0).expect("card 0 active");
        assert!(
            card0
                .first_child()
                .expect("surface")
                .has_css_class(crate::theme::DYN_CARD_NARROW),
            "1280px 3-col cards (~408px < 460px) must use narrow card class"
        );

        // 3. Narrow window auto-downgrade (360px min column width).
        win.set_default_size(840, 720);
        pump_ms(180);
        assert_eq!(
            view.effective_columns(),
            2,
            "narrow window (~784 px inner) must auto-downgrade from 3 to 2 columns"
        );

        win.set_default_size(680, 720);
        pump_ms(180);
        assert_eq!(
            view.effective_columns(),
            1,
            "very narrow window (~624 px inner < 720) must auto-downgrade to 1 column"
        );

        // Restore wide 3-column window for virtualization & pagination checks.
        win.set_default_size(1280, 720);
        pump_ms(180);
        assert_eq!(view.effective_columns(), 3);

        // 4. Virtualization with 60 -> 80 items + incremental append stability.
        for i in 3..60 {
            let e = if i % 4 == 0 {
                tall_pics_entry(i)
            } else {
                short_entry(i)
            };
            items.append(&DynObject::new(e, &store));
        }
        pump_ms(200);
        assert_eq!(view.layout_len(), 60);
        assert!(
            view.active_count() > 0 && view.active_count() < 36,
            "virtualization must bind only viewport + overscan (active={})",
            view.active_count()
        );

        let before_append: Vec<(u8, usize)> = (0..60)
            .map(|i| {
                let s = view.slot(i).expect("slot");
                (s.col, s.col_pos)
            })
            .collect();

        for i in 60..80 {
            items.append(&DynObject::new(short_entry(i), &store));
        }
        pump_ms(180);
        assert_eq!(view.layout_len(), 80);
        for (i, (col, col_pos)) in before_append.into_iter().enumerate() {
            let s = view.slot(i).expect("slot");
            assert_eq!(
                (s.col, s.col_pos),
                (col, col_pos),
                "incremental append must not move existing item {i}"
            );
        }
        assert!(
            view.active_count() + view.idle_count() <= 64,
            "pool size must stay bounded (active={}, idle={})",
            view.active_count(),
            view.idle_count()
        );

        // 5. Mid-list scroll + live 3 -> 1 -> 2 column switching preserves content & anchor.
        vadj.set_value(12.375);
        pump_ms(90);
        assert_eq!(vadj.value(), 12.375);
        let first = view.active_card(0).unwrap();
        assert!((first.compute_bounds(&view).unwrap().y() + 12.375).abs() < 0.001);
        let original = view.slot(0).unwrap().height;
        first.set_height_request(original + 50);
        pump_ms(90);
        assert_eq!(view.slot(0).unwrap().height, original + 50);
        first.set_height_request(-1);
        pump_ms(90);
        assert_eq!(view.slot(0).unwrap().height, original);
        vadj.set_value(1200.0);
        pump_ms(180);
        assert!(
            vadj.value() >= 1000.0,
            "scroll down failed: value={}, upper={}, page={}",
            vadj.value(),
            vadj.upper(),
            vadj.page_size()
        );
        assert!(
            view.active_count() < 36,
            "scrolling down must recycle off-screen cards (active={})",
            view.active_count()
        );

        view.set_max_columns(1);
        apply_dyn_clamp(&clamp, 1);
        pump_ms(180);
        assert_eq!(items.n_items(), 80);
        assert!(
            vadj.value() > 500.0,
            "switching 3->1 columns mid-list must stay anchored (vadj={})",
            vadj.value()
        );

        view.set_max_columns(2);
        apply_dyn_clamp(&clamp, 2);
        pump_ms(180);
        assert_eq!(items.n_items(), 80);
        assert!(
            vadj.value() > 200.0,
            "switching 1->2 columns mid-list must stay anchored (vadj={})",
            vadj.value()
        );

        // 6. Stationary idle: 0 paints over 1.2 s.
        pump_ms(150);
        let idle_paints = count_paints(&win, 1200);
        assert_eq!(idle_paints, 0, "stationary masonry view must emit 0 paints");

        // 7. GridEndOverlay integration.
        end_overlay.set_end(true, true);
        assert_eq!(view.margin_bottom(), 0);
        assert_eq!(view.bottom_reserve(), END_FOOTER_RESERVE);
        vadj.set_value((vadj.upper() - vadj.page_size()).max(0.0));
        pump_ms(120);
        end_overlay.set_end(false, false);
        assert_eq!(view.margin_bottom(), 0);
        assert_eq!(view.bottom_reserve(), 0);

        // 8. Reset clears active cards and layout cleanly.
        items.remove_all();
        pump_ms(120);
        assert_eq!(view.layout_len(), 0);
        assert_eq!(view.active_count(), 0);

        win.close();
        pump_ms(60);
    }

    fn check_xdotool_drag_click_and_keyboard() {
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let store = DynStateStore::new();
        let items = gio::ListStore::new::<DynObject>();

        let orig = DynForward::Orig {
            dyn_id: "2".into(),
            author: DynAuthor {
                mid: 5,
                name: "原作者".into(),
                ..Default::default()
            },
            content: DynContent {
                topic: Some(DynTopic {
                    id: 20,
                    name: "原动态话题".into(),
                    jump_url: String::new(),
                }),
                title: None,
                nodes: vec![RichNode::Text(
                    "转发原动态正文很长用来测试拖选与点击".into(),
                )],
                truncated: false,
                article: false,
                body: DynBody::Text,
            },
        };
        let mut fwd = entry(
            0,
            "卡片顶部正文很长用来测试拖选与点击",
            DynBody::Forward(Box::new(orig)),
        );
        fwd.content.topic = Some(DynTopic {
            id: 10,
            name: "顶层话题".into(),
            jump_url: "https://m.bilibili.com/topic-detail?topic_id=10".into(),
        });
        items.append(&DynObject::new(fwd, &store));
        for i in 1..12 {
            items.append(&DynObject::new(short_entry(i), &store));
        }

        let activate_hits: Rc<RefCell<Vec<u32>>> = Rc::new(RefCell::new(Vec::new()));
        let orig_hits = Rc::new(Cell::new(0u32));
        let link_hits: Rc<RefCell<Vec<crate::link_open::RichLink>>> =
            Rc::new(RefCell::new(Vec::new()));

        let view = DynMasonryView::new(
            &items,
            &cache,
            DynMasonryCallbacks {
                on_owner: None,
                on_pic: None,
                on_orig: {
                    let oh = Rc::clone(&orig_hits);
                    Some(Rc::new(move |_| oh.set(oh.get() + 1)))
                },
                on_link: {
                    let lh = Rc::clone(&link_hits);
                    Some(Rc::new(move |link| lh.borrow_mut().push(link.clone())))
                },
                tab_open: None,
            },
            None,
        );
        {
            let ah = Rc::clone(&activate_hits);
            view.connect_activate(move |_, pos| ah.borrow_mut().push(pos));
        }
        view.set_max_columns(2);

        let scrolled = gtk4::ScrolledWindow::builder()
            .overlay_scrolling(false)
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .child(&view)
            .build();
        let win = gtk4::Window::builder()
            .decorated(false)
            .default_width(900)
            .default_height(600)
            .child(&scrolled)
            .build();
        win.present();
        pump_ms(220);

        let card0 = view.active_card(0).expect("card 0 active");

        // Real X11 drag / click disambiguation (when xdotool is available).
        if std::process::Command::new("xdotool")
            .arg("--version")
            .output()
            .is_ok()
        {
            let xdo = |args: &[&str]| {
                let st = std::process::Command::new("xdotool")
                    .args(args)
                    .status()
                    .expect("xdotool");
                assert!(st.success(), "xdotool {args:?} failed");
                pump_ms(80);
            };

            // Topic clicks fire on_link only (no orig or item activation).
            let top_topic = card0.test_top_topic_btn();
            let top_tpt = top_topic
                .compute_point(
                    &win,
                    &gtk4::graphene::Point::new(
                        top_topic.width() as f32 / 2.0,
                        top_topic.height() as f32 / 2.0,
                    ),
                )
                .expect("top topic point");
            xdo(&[
                "mousemove",
                &(top_tpt.x().round() as i32).to_string(),
                &(top_tpt.y().round() as i32).to_string(),
            ]);
            xdo(&["mousedown", "1"]);
            xdo(&["mouseup", "1"]);

            let orig_topic = card0.test_orig_topic_btn();
            let orig_tpt = orig_topic
                .compute_point(
                    &win,
                    &gtk4::graphene::Point::new(
                        orig_topic.width() as f32 / 2.0,
                        orig_topic.height() as f32 / 2.0,
                    ),
                )
                .expect("orig topic point");
            xdo(&[
                "mousemove",
                &(orig_tpt.x().round() as i32).to_string(),
                &(orig_tpt.y().round() as i32).to_string(),
            ]);
            xdo(&["mousedown", "1"]);
            xdo(&["mouseup", "1"]);
            assert_eq!(link_hits.borrow().len(), 2);
            assert_eq!(orig_hits.get(), 0);
            assert!(activate_hits.borrow().is_empty());

            // Drag in forwarded original text -> selects, 0 orig, 0 activate.
            let orig_text = card0.test_orig_text();
            let opt = orig_text
                .compute_point(
                    &win,
                    &gtk4::graphene::Point::new(8.0, orig_text.height() as f32 / 2.0),
                )
                .expect("orig text point");
            let (ox0, oy0) = (opt.x().round() as i32, opt.y().round() as i32);
            let ox1 = ox0 + 90;
            xdo(&["mousemove", &ox0.to_string(), &oy0.to_string()]);
            xdo(&["mousedown", "1"]);
            xdo(&[
                "mousemove",
                &((ox0 + ox1) / 2).to_string(),
                &oy0.to_string(),
            ]);
            xdo(&["mousemove", &ox1.to_string(), &oy0.to_string()]);
            xdo(&["mouseup", "1"]);
            assert!(orig_text.has_selection());
            assert_eq!(orig_hits.get(), 0);
            assert!(activate_hits.borrow().is_empty());

            // Click to clear selection -> 0 orig, 0 activate.
            xdo(&["mousemove", &ox0.to_string(), &oy0.to_string()]);
            xdo(&["mousedown", "1"]);
            xdo(&["mouseup", "1"]);
            assert!(!orig_text.has_selection());
            assert_eq!(orig_hits.get(), 0);
            assert!(activate_hits.borrow().is_empty());

            // Fresh click on forward body -> 1 orig, 0 activate.
            pump_ms(500);
            xdo(&["mousemove", &ox0.to_string(), &oy0.to_string()]);
            xdo(&["mousedown", "1"]);
            xdo(&["mouseup", "1"]);
            assert_eq!(orig_hits.get(), 1);
            assert!(activate_hits.borrow().is_empty());

            // Drag in card top body -> selects, 0 activate; clear -> 0; click -> 1.
            let top_text = card0.test_top_text();
            let tpt = top_text
                .compute_point(
                    &win,
                    &gtk4::graphene::Point::new(8.0, top_text.height() as f32 / 2.0),
                )
                .expect("top text point");
            let (tx0, ty0) = (tpt.x().round() as i32, tpt.y().round() as i32);
            let tx1 = tx0 + 90;
            xdo(&["mousemove", &tx0.to_string(), &ty0.to_string()]);
            xdo(&["mousedown", "1"]);
            xdo(&[
                "mousemove",
                &((tx0 + tx1) / 2).to_string(),
                &ty0.to_string(),
            ]);
            xdo(&["mousemove", &tx1.to_string(), &ty0.to_string()]);
            xdo(&["mouseup", "1"]);
            assert!(top_text.has_selection());
            assert!(activate_hits.borrow().is_empty());

            xdo(&["mousemove", &tx0.to_string(), &ty0.to_string()]);
            xdo(&["mousedown", "1"]);
            xdo(&["mouseup", "1"]);
            assert!(!top_text.has_selection());
            assert!(activate_hits.borrow().is_empty());

            pump_ms(500);
            xdo(&["mousemove", &tx0.to_string(), &ty0.to_string()]);
            xdo(&["mousedown", "1"]);
            xdo(&["mouseup", "1"]);
            assert_eq!(*activate_hits.borrow(), vec![0]);

            // Keyboard: focus card 0, Enter activates 0, Right moves to col 1, Down moves within col.
            activate_hits.borrow_mut().clear();
            assert!(card0.grab_focus());
            pump_ms(60);
            assert!(card0.is_focus());
            xdo(&["key", "Return"]);
            assert_eq!(*activate_hits.borrow(), vec![0]);

            let expected_right = view
                .imp()
                .inner
                .borrow()
                .layout
                .neighbor(0, NavDir::Right)
                .expect("right neighbor");
            xdo(&["key", "Right"]);
            let right_card = view.active_card(expected_right).expect("right card");
            assert!(
                right_card.is_focus(),
                "Right arrow must focus col 1 neighbor"
            );

            let expected_down = view
                .imp()
                .inner
                .borrow()
                .layout
                .neighbor(expected_right, NavDir::Down)
                .expect("down neighbor");
            xdo(&["key", "Down"]);
            let down_card = view.active_card(expected_down).expect("down card");
            assert!(
                down_card.is_focus(),
                "Down arrow must focus next card in col"
            );

            xdo(&["key", "Up"]);
            assert!(
                right_card.is_focus(),
                "Up arrow must move back up within col"
            );

            xdo(&["key", "Left"]);
            assert!(card0.is_focus(), "Left arrow must move back to col 0");
        }

        win.close();
        pump_ms(60);
    }

    fn check_gif_gating_and_idle_paints() {
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let gif_url = "https://i0.hdslb.com/bfs/new_dyn/masonry_test.gif";
        let anim = AnimatedImage::from_frames(
            vec![
                AnimatedFrame {
                    texture: make_solid(255, 0, 0),
                    delay_ms: 40,
                },
                AnimatedFrame {
                    texture: make_solid(0, 255, 0),
                    delay_ms: 40,
                },
                AnimatedFrame {
                    texture: make_solid(0, 0, 255),
                    delay_ms: 40,
                },
            ],
            200,
            200,
            16 * 16 * 4 * 3,
        );
        cache.insert_test_gif(gif_url, DecodedImage::Animated(anim));

        let store = DynStateStore::new();
        let items = gio::ListStore::new::<DynObject>();
        items.append(&DynObject::new(
            entry(
                0,
                "带 GIF 动图的动态",
                DynBody::Pics(vec![DynPic {
                    url: gif_url.to_owned(),
                    width: 200,
                    height: 200,
                }]),
            ),
            &store,
        ));
        for i in 1..24 {
            items.append(&DynObject::new(short_entry(i), &store));
        }

        let view = DynMasonryView::new(
            &items,
            &cache,
            DynMasonryCallbacks {
                on_owner: None,
                on_pic: None,
                on_orig: None,
                on_link: None,
                tab_open: None,
            },
            None,
        );
        view.set_max_columns(2);

        let scrolled = gtk4::ScrolledWindow::builder()
            .overlay_scrolling(false)
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .child(&view)
            .build();
        let vadj = scrolled.vadjustment();
        let win = gtk4::Window::builder()
            .decorated(false)
            .default_width(800)
            .default_height(420)
            .child(&scrolled)
            .build();
        win.present();
        pump_ms(200);

        // GIF in viewport must advance frames (paints > 0).
        let visible_paints = count_paints(&win, 300);
        assert!(
            visible_paints >= 2,
            "GIF in viewport must animate (paints={visible_paints})"
        );

        // Scroll far past item 0 so the GIF card leaves the viewport -> 0 paints for 1.2 s.
        vadj.set_value((vadj.upper() - vadj.page_size()).max(0.0));
        pump_ms(220);
        let hidden_paints = count_paints(&win, 1200);
        assert_eq!(
            hidden_paints, 0,
            "scrolled-out GIF in masonry view must stop painting (paints={hidden_paints})"
        );

        win.close();
        pump_ms(60);
    }
}
