//! Uniform feed grid. Children stay in insertion order for their entire
//! lifetime. Only their bindings and translations change while scrolling.

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::OnceLock;

use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib, graphene, gsk};

use crate::appearance::AppearanceState;
use crate::cover_cache::CoverCache;
use crate::feed_model::{FEED_CELL_WIDTH, max_columns_for_grid_width};
use crate::pages::home::{FEED_GRID, FeedObject, GridOptions, is_menu_key};
use crate::widgets::feed_card::FeedCard;

const MAX_IDLE_POOL: usize = 48;

#[derive(Clone, Copy, Default)]
struct Layout {
    cols: usize,
    base_w: i32,
    rem: i32,
    row_height: i32,
    scroll_y: f64,
}

impl Layout {
    fn new(width: i32, max_columns: u32) -> Self {
        let cols = max_columns_for_grid_width(width).min(max_columns).max(1);
        Self {
            cols: cols as usize,
            base_w: width / cols as i32,
            rem: width % cols as i32,
            ..Self::default()
        }
    }

    fn column(self, index: usize) -> (i32, i32) {
        let c = (index % self.cols) as i32;
        (
            c * self.base_w + c.min(self.rem),
            self.base_w + i32::from(c < self.rem),
        )
    }

    fn y(self, index: usize) -> f64 {
        (index / self.cols) as f64 * f64::from(self.row_height) - self.scroll_y
    }

    fn anchored_scroll(self, old: Self, value: f64) -> f64 {
        if old.row_height == 0 || (old.cols == self.cols && old.row_height == self.row_height) {
            return value;
        }
        let old_h = f64::from(old.row_height);
        let first = (value / old_h).floor() as usize * old.cols;
        (first / self.cols) as f64 * f64::from(self.row_height)
            + (value % old_h).min(f64::from(self.row_height - 1))
    }

    fn range(self, n: usize, height: f64, overscan: f64) -> Range<usize> {
        if self.row_height == 0 {
            return 0..0;
        }
        let h = f64::from(self.row_height);
        let start = ((self.scroll_y - overscan).max(0.0) / h).floor() as usize;
        let end = ((self.scroll_y + height + overscan) / h).ceil() as usize;
        (start * self.cols).min(n)..(end * self.cols).min(n)
    }
}

struct PoolSlot {
    card: FeedCard,
    index: Rc<Cell<Option<usize>>>,
}

struct GridData {
    items: gio::ListStore,
    cache: Rc<CoverCache>,
    opts: GridOptions,
}

mod imp {
    use super::*;

    pub struct FeedGridView {
        pub(super) hadjustment: RefCell<Option<gtk4::Adjustment>>,
        pub(super) vadjustment: RefCell<Option<gtk4::Adjustment>>,
        vadj_handler: RefCell<Option<glib::SignalHandlerId>>,
        hscroll_policy: Cell<gtk4::ScrollablePolicy>,
        vscroll_policy: Cell<gtk4::ScrollablePolicy>,
        updating_adj: Cell<bool>,
        pub(super) restoring_focus: Cell<bool>,
        pub(super) data: OnceCell<GridData>,
        pub(super) items_handler: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) stats_handler: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) stats_gen: Cell<u64>,
        pub(super) row_key: Cell<Option<(i32, u64, bool)>>,
        row_has_stats: Cell<bool>,
        pub(super) max_columns: Cell<u32>,
        pub(super) bottom_reserve: Cell<i32>,
        pub(super) layout: Cell<Layout>,
        pub(super) active: RefCell<BTreeMap<usize, PoolSlot>>,
        pub(super) idle: RefCell<Vec<PoolSlot>>,
        pub(super) pending_focus: Cell<Option<usize>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FeedGridView {
        const NAME: &'static str = "BilinuxFeedGridView";
        type Type = super::FeedGridView;
        type ParentType = gtk4::Widget;
        type Interfaces = (gtk4::Scrollable,);

        fn new() -> Self {
            Self {
                hadjustment: RefCell::default(),
                vadjustment: RefCell::default(),
                vadj_handler: RefCell::default(),
                hscroll_policy: Cell::new(gtk4::ScrollablePolicy::Minimum),
                vscroll_policy: Cell::new(gtk4::ScrollablePolicy::Minimum),
                updating_adj: Cell::default(),
                restoring_focus: Cell::default(),
                data: OnceCell::new(),
                items_handler: RefCell::default(),
                stats_handler: RefCell::default(),
                stats_gen: Cell::default(),
                row_key: Cell::default(),
                row_has_stats: Cell::default(),
                max_columns: Cell::new(6),
                bottom_reserve: Cell::default(),
                layout: Cell::default(),
                active: RefCell::default(),
                idle: RefCell::default(),
                pending_focus: Cell::default(),
            }
        }
    }

    impl FeedGridView {
        fn disconnect_vertical(&self) {
            let old = self.vadjustment.take();
            let handler = self.vadj_handler.take();
            if let (Some(adj), Some(id)) = (old, handler) {
                adj.disconnect(id);
            }
        }
    }

    impl ObjectImpl for FeedGridView {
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
                    self.disconnect_vertical();
                    let adj = value.get::<Option<gtk4::Adjustment>>().ok().flatten();
                    if let Some(adj) = &adj {
                        let weak = self.obj().downgrade();
                        let id = adj.connect_value_changed(move |adj| {
                            if let Some(view) = weak.upgrade()
                                && !view.imp().updating_adj.get()
                            {
                                view.on_scroll_value_changed(adj.value());
                            }
                        });
                        *self.vadj_handler.borrow_mut() = Some(id);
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
                name => unreachable!("unknown FeedGridView property {name}"),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "hadjustment" => self.hadjustment.borrow().to_value(),
                "vadjustment" => self.vadjustment.borrow().to_value(),
                "hscroll-policy" => self.hscroll_policy.get().to_value(),
                "vscroll-policy" => self.vscroll_policy.get().to_value(),
                name => unreachable!("unknown FeedGridView property {name}"),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_overflow(gtk4::Overflow::Hidden);
            obj.add_css_class(FEED_GRID);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }

        fn dispose(&self) {
            let items_handler = self.items_handler.take();
            if let (Some(data), Some(id)) = (self.data.get(), items_handler) {
                data.items.disconnect(id);
            }
            let stats_handler = self.stats_handler.take();
            if let Some(id) = stats_handler {
                AppearanceState::get().disconnect(id);
            }
            self.disconnect_vertical();
            // Horizontal range changes are published only, never observed here.
            self.hadjustment.take();
            let active = self.active.take();
            let idle = self.idle.take();
            for slot in active.into_values().chain(idle) {
                slot.index.set(None);
                slot.card.unbind();
                slot.card.unparent();
            }
        }
    }

    impl WidgetImpl for FeedGridView {
        fn measure(&self, orientation: gtk4::Orientation, _: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk4::Orientation::Horizontal {
                let max = self.max_columns.get().min(i32::MAX as u32) as i32;
                (FEED_CELL_WIDTH, FEED_CELL_WIDTH.saturating_mul(max), -1, -1)
            } else {
                (0, 0, -1, -1)
            }
        }

        fn size_allocate(&self, width: i32, height: i32, _: i32) {
            let Some(data) = self.data.get() else { return };
            if width <= 0 {
                return;
            }
            let obj = self.obj();
            let n = data.items.n_items() as usize;
            let mut layout = Layout::new(width, self.max_columns.get());
            let old = self.layout.get();
            let key = (layout.base_w, self.stats_gen.get(), !data.opts.hide_owner);
            layout.row_height = old.row_height;
            if n > 0 && (old.row_height == 0 || self.row_key.get() != Some(key)) {
                // Bootstrap one bound card. Allow for the widest column even
                // when a subsequent resize changes only the remainder.
                if self.active.borrow().is_empty() {
                    obj.bind_slot(0, data);
                }
                let active = self.active.borrow();
                layout.row_height = active
                    .values()
                    .map(|slot| {
                        slot.card
                            .measure(gtk4::Orientation::Vertical, layout.base_w + 1)
                            .0
                    })
                    .max()
                    .unwrap_or(1)
                    .max(1);
                self.row_has_stats
                    .set(active.values().any(|slot| slot.card.has_visible_stats()));
                drop(active);
                self.row_key.set(Some(key));
            }

            let page = f64::from(height);
            let mut row_h = f64::from(layout.row_height);
            let reserve = if n > 0 {
                f64::from(self.bottom_reserve.get())
            } else {
                0.0
            };
            let mut upper = (n.div_ceil(layout.cols) as f64 * row_h + reserve).max(page);
            let vadj = self.vadjustment.borrow().clone();
            let value = vadj.as_ref().map_or(0.0, gtk4::Adjustment::value);
            layout.scroll_y = layout.anchored_scroll(old, value).clamp(0.0, upper - page);
            self.layout.set(layout);

            let range = layout.range(n, page, row_h);
            obj.sync_range(&range, data);
            // If item 0 lacked the configured stat(s), grow row_height once the
            // first card with a visible stats row is bound so no card is clipped.
            if !self.row_has_stats.get() {
                let taller = self
                    .active
                    .borrow()
                    .values()
                    .find(|slot| slot.card.has_visible_stats())
                    .map(|slot| {
                        slot.card
                            .measure(gtk4::Orientation::Vertical, layout.base_w + 1)
                            .0
                    });
                if let Some(h) = taller {
                    self.row_has_stats.set(true);
                    if h > layout.row_height {
                        layout.row_height = h;
                        row_h = f64::from(layout.row_height);
                        upper = (n.div_ceil(layout.cols) as f64 * row_h + reserve).max(page);
                        layout.scroll_y =
                            layout.anchored_scroll(old, value).clamp(0.0, upper - page);
                        self.layout.set(layout);
                        let range = layout.range(n, page, row_h);
                        obj.recycle_outside(&range);
                    }
                }
            }
            for (&idx, slot) in self.active.borrow().iter() {
                let (x, w) = layout.column(idx);
                let offset = graphene::Point::new(x as f32, layout.y(idx) as f32);
                slot.card.allocate(
                    w,
                    layout.row_height,
                    -1,
                    Some(gsk::Transform::new().translate(&offset)),
                );
            }

            // Range notifications can synchronously request another batch.
            // Keep fractional positions intact, including across tail splices.
            let hadj = self.hadjustment.borrow().clone();
            self.updating_adj.set(true);
            if let Some(adj) = vadj {
                if (adj.upper() - upper).abs() > 0.5
                    || (adj.page_size() - page).abs() > 0.5
                    || !(0.0..=upper - page).contains(&value)
                {
                    adj.configure(
                        layout.scroll_y,
                        0.0,
                        upper,
                        (page * 0.1).max(32.0),
                        (page * 0.9).max(1.0),
                        page,
                    );
                } else if layout.scroll_y != value {
                    // A reflow can move the anchor without changing the range.
                    adj.set_value(layout.scroll_y);
                }
            }
            let w = f64::from(width);
            if let Some(adj) = hadj
                && ((adj.upper() - w).abs() > 0.5 || (adj.page_size() - w).abs() > 0.5)
            {
                adj.configure(0.0, 0.0, w, (w * 0.1).max(16.0), (w * 0.9).max(1.0), w);
            }
            self.updating_adj.set(false);
            if let Some(idx) = self.pending_focus.take()
                && let Some(card) = obj.card_at(idx)
            {
                card.grab_focus();
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            for card in obj.visible_cards() {
                obj.snapshot_child(&card, snapshot);
            }
        }

        fn focus(&self, direction: gtk4::DirectionType) -> bool {
            let obj = self.obj();
            if let Some(child) = obj.focus_child() {
                return child.child_focus(direction);
            }
            let mut cards = obj.visible_cards();
            if matches!(
                direction,
                gtk4::DirectionType::TabBackward
                    | gtk4::DirectionType::Up
                    | gtk4::DirectionType::Left
            ) {
                cards.reverse();
            }
            self.restoring_focus.set(true);
            let focused = cards
                .into_iter()
                .any(|card| card.is_focusable() && card.grab_focus());
            self.restoring_focus.set(false);
            focused
        }

        fn grab_focus(&self) -> bool {
            // GTK can restore focus after the former focus child is recycled.
            // The first visible row may be clipped by a fractional offset.
            self.restoring_focus.set(true);
            let grabbed = self
                .obj()
                .visible_cards()
                .into_iter()
                .any(|card| card.is_focusable() && card.grab_focus());
            self.restoring_focus.set(false);
            grabbed
        }
    }

    impl ScrollableImpl for FeedGridView {
        fn border(&self) -> Option<gtk4::Border> {
            None
        }
    }
}

glib::wrapper! {
    pub struct FeedGridView(ObjectSubclass<imp::FeedGridView>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Scrollable;
}

impl FeedGridView {
    pub(crate) fn new(items: &gio::ListStore, cache: &Rc<CoverCache>, opts: GridOptions) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        imp.data.get_or_init(|| GridData {
            items: items.clone(),
            cache: Rc::clone(cache),
            opts,
        });
        let weak = obj.downgrade();
        let handler = items.connect_items_changed(move |items, pos, removed, added| {
            if let Some(view) = weak.upgrade() {
                view.items_changed(items.n_items(), pos, removed, added);
            }
        });
        imp.items_handler.replace(Some(handler));
        let handler = AppearanceState::get().connect_card_stats_while(&obj, |view, _| {
            let generation = &view.imp().stats_gen;
            generation.set(generation.get().wrapping_add(1));
            view.queue_allocate();
        });
        imp.stats_handler.replace(Some(handler));
        obj
    }

    pub fn connect_activate<F: Fn(&Self, u32) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("activate", false, move |args| {
            f(
                &args[0].get().expect("feed grid"),
                args[1].get().expect("position"),
            );
            None
        })
    }

    pub fn max_columns(&self) -> u32 {
        self.imp().max_columns.get()
    }

    pub fn set_max_columns(&self, max: u32) {
        let max = max.max(1);
        if self.imp().max_columns.replace(max) != max {
            self.queue_resize();
        }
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

    pub fn focused_card(&self) -> Option<FeedCard> {
        self.focus_child().and_downcast()
    }

    fn card_at(&self, idx: usize) -> Option<FeedCard> {
        self.imp()
            .active
            .borrow()
            .get(&idx)
            .map(|slot| slot.card.clone())
    }

    fn visible_cards(&self) -> Vec<FeedCard> {
        let imp = self.imp();
        let range = imp
            .layout
            .get()
            .range(usize::MAX, f64::from(self.height()), 0.0);
        imp.active
            .borrow()
            .range(range)
            .map(|(_, slot)| slot.card.clone())
            .collect()
    }

    fn items_changed(&self, n: u32, pos: u32, removed: u32, added: u32) {
        // pos + added == n iff the removed span ended at the old tail.
        // In particular, appending loading slots must never reset a fade.
        if n == 0 || pos + added != n {
            self.recycle_outside(&(0..0));
            self.imp().pending_focus.set(None);
        } else if removed > 0 {
            self.recycle_outside(&(0..pos as usize));
            if self
                .imp()
                .pending_focus
                .get()
                .is_some_and(|i| i >= pos as usize)
            {
                self.imp().pending_focus.set(None);
            }
        }
        if n == 0
            && let Some(adj) = self.vadjustment()
        {
            adj.set_value(0.0);
        }
        self.queue_allocate();
    }

    fn on_scroll_value_changed(&self, value: f64) {
        let imp = self.imp();
        if let Some(data) = imp.data.get() {
            let width = self.width();
            let height = self.height();
            let n = data.items.n_items() as usize;
            let old = imp.layout.get();
            if width > 0 && height > 0 && n > 0 && old.row_height > 0 {
                let mut layout = Layout::new(width, imp.max_columns.get());
                let key = (layout.base_w, imp.stats_gen.get(), !data.opts.hide_owner);
                if imp.row_key.get() == Some(key) {
                    layout.row_height = old.row_height;
                    let page = f64::from(height);
                    let row_h = f64::from(layout.row_height);
                    let reserve = f64::from(imp.bottom_reserve.get());
                    let upper = (n.div_ceil(layout.cols) as f64 * row_h + reserve).max(page);
                    layout.scroll_y = layout.anchored_scroll(old, value).clamp(0.0, upper - page);
                    let range = layout.range(n, page, row_h);
                    // Rebind exiting slots into entering slots before LAYOUT runs
                    // so label/stats updates do not trigger a second frame cycle.
                    self.sync_range(&range, data);
                }
            }
        }
        self.queue_allocate();
    }

    fn sync_range(&self, keep: &Range<usize>, data: &GridData) {
        let imp = self.imp();
        let (reusable, missing) = {
            let mut active = imp.active.borrow_mut();
            let mut retired = Vec::new();
            while active
                .first_key_value()
                .is_some_and(|(&i, _)| i < keep.start)
            {
                retired.push(active.pop_first().unwrap().1);
            }
            while active.last_key_value().is_some_and(|(&i, _)| i >= keep.end) {
                retired.push(active.pop_last().unwrap().1);
            }
            let mut missing = Vec::new();
            for idx in keep.clone() {
                if !active.contains_key(&idx) {
                    missing.push(idx);
                }
            }
            (retired, missing)
        };
        if reusable.is_empty() && missing.is_empty() {
            return;
        }
        let mut live_reuse = Vec::with_capacity(reusable.len());
        for slot in reusable {
            // Never teleport keyboard focus from an exiting card (or its undo
            // button) to a newly entering overscan card; hide focused slots.
            if slot
                .card
                .state_flags()
                .contains(gtk4::StateFlags::FOCUS_WITHIN)
            {
                self.retire_slot(slot);
            } else {
                live_reuse.push(slot);
            }
        }
        for idx in missing {
            let video = data.items.item(idx as u32).and_downcast::<FeedObject>();
            if let Some(video) = video {
                let (slot, was_mapped) = if let Some(slot) = live_reuse.pop() {
                    (slot, true)
                } else if let Some(slot) = imp.idle.borrow_mut().pop() {
                    (slot, false)
                } else {
                    (self.create_slot(&data.opts), false)
                };
                slot.card.set_focusable(true);
                slot.index.set(Some(idx));
                slot.card.bind(&video, &data.cache);
                if !was_mapped {
                    slot.card.set_child_visible(true);
                }
                imp.active.borrow_mut().insert(idx, slot);
            } else {
                let slot = if let Some(slot) = imp.idle.borrow_mut().pop() {
                    slot
                } else if let Some(slot) = live_reuse.pop() {
                    slot.index.set(None);
                    slot.card.unbind();
                    slot.card.set_child_visible(false);
                    slot
                } else {
                    self.create_slot(&data.opts)
                };
                slot.card.set_focusable(false);
                slot.card.bind_placeholder();
                slot.card.set_child_visible(true);
                imp.active.borrow_mut().insert(idx, slot);
            }
        }
        for slot in live_reuse {
            self.retire_slot(slot);
        }
    }

    fn retire_slot(&self, slot: PoolSlot) {
        let imp = self.imp();
        slot.index.set(None);
        slot.card.unbind();
        slot.card.set_child_visible(false);
        if imp.idle.borrow().len() < MAX_IDLE_POOL {
            imp.idle.borrow_mut().push(slot);
        } else {
            slot.card.unparent();
        }
    }

    fn recycle_outside(&self, keep: &Range<usize>) {
        let imp = self.imp();
        let retired = {
            let mut active = imp.active.borrow_mut();
            let mut retired = Vec::new();
            while active
                .first_key_value()
                .is_some_and(|(&i, _)| i < keep.start)
            {
                retired.push(active.pop_first().unwrap().1);
            }
            while active.last_key_value().is_some_and(|(&i, _)| i >= keep.end) {
                retired.push(active.pop_last().unwrap().1);
            }
            retired
        };
        for slot in retired {
            self.retire_slot(slot);
        }
    }

    fn bind_slot(&self, idx: usize, data: &GridData) {
        let imp = self.imp();
        let spare = imp.idle.borrow_mut().pop();
        let slot = spare.unwrap_or_else(|| self.create_slot(&data.opts));
        let video = data.items.item(idx as u32).and_downcast::<FeedObject>();
        slot.card.set_focusable(video.is_some());
        if let Some(video) = video {
            slot.index.set(Some(idx));
            slot.card.bind(&video, &data.cache);
        } else {
            slot.card.bind_placeholder();
        }
        slot.card.set_child_visible(true);
        imp.active.borrow_mut().insert(idx, slot);
    }

    fn create_slot(&self, opts: &GridOptions) -> PoolSlot {
        let card = FeedCard::new();
        card.add_css_class(crate::theme::FEED_GRID_ITEM);
        card.set_show_owner(!opts.hide_owner);
        if let Some(menu) = &opts.card_menu {
            card.set_menu(menu.clone());
        }
        if let Some(owner) = &opts.on_owner {
            let weak = Rc::downgrade(owner);
            card.connect_owner_activated(move |_, mid, name| {
                if let Some(owner) = weak.upgrade() {
                    owner(mid, name.to_owned());
                }
            });
        }

        let index = Rc::new(Cell::new(None));
        let click = gtk4::GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        let weak = self.downgrade();
        let bound = index.clone();
        click.connect_released(move |gesture, count, x, y| {
            let (Some(view), Some(card), Some(idx)) =
                (weak.upgrade(), gesture.widget(), bound.get())
            else {
                return;
            };
            if count == 1
                && (0.0..f64::from(card.width())).contains(&x)
                && (0.0..f64::from(card.height())).contains(&y)
            {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                card.grab_focus();
                view.activate_at(idx);
            }
        });
        card.add_controller(click);

        let keys = gtk4::EventControllerKey::new();
        let weak = self.downgrade();
        let bound = index.clone();
        keys.connect_key_pressed(move |_, key, _, mods| {
            let (Some(view), Some(idx)) = (weak.upgrade(), bound.get()) else {
                return glib::Propagation::Proceed;
            };
            let Some(card) = view.focused_card().filter(|card| card.is_focus()) else {
                return glib::Propagation::Proceed;
            };
            if is_menu_key(key, mods) {
                card.popup_menu(None);
            } else if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space) {
                view.activate_at(idx);
            } else if !view.navigate(idx, key) {
                return glib::Propagation::Proceed;
            }
            glib::Propagation::Stop
        });
        card.add_controller(keys);

        let weak = self.downgrade();
        let bound = index.clone();
        card.connect_has_focus_notify(move |card| {
            if card.has_focus()
                && let (Some(view), Some(idx)) = (weak.upgrade(), bound.get())
                && !view.imp().restoring_focus.get()
            {
                view.ensure_visible(idx);
            }
        });
        card.set_child_visible(false);
        card.set_parent(self);
        PoolSlot { card, index }
    }

    fn activate_at(&self, idx: usize) {
        if self
            .imp()
            .data
            .get()
            .and_then(|data| data.items.item(idx as u32))
            .and_downcast::<FeedObject>()
            .is_some_and(|item| !item.is_disliked())
        {
            self.emit_by_name::<()>("activate", &[&(idx as u32)]);
        }
    }

    fn ensure_visible(&self, idx: usize) {
        let Some(adj) = self.vadjustment() else {
            return;
        };
        let layout = self.imp().layout.get();
        let top = (idx / layout.cols) as f64 * f64::from(layout.row_height);
        let bottom = top + f64::from(layout.row_height);
        let value = adj.value().clamp((bottom - adj.page_size()).min(top), top);
        if value != adj.value() {
            adj.set_value(value);
        }
    }

    fn navigate(&self, idx: usize, key: gdk::Key) -> bool {
        let imp = self.imp();
        let Some(data) = imp.data.get() else {
            return false;
        };
        let cols = imp.layout.get().cols;
        let is_video = |i: usize| {
            data.items
                .item(i as u32)
                .is_some_and(|item| item.is::<FeedObject>())
        };
        let next = match key {
            gdk::Key::Up => idx.checked_sub(cols),
            gdk::Key::Down => Some(idx + cols),
            gdk::Key::Left => idx.checked_sub(1),
            gdk::Key::Right => Some(idx + 1),
            gdk::Key::Home => Some(0),
            // Only the short loading tail can contain placeholders.
            gdk::Key::End => (0..data.items.n_items() as usize)
                .rev()
                .find(|&i| is_video(i)),
            _ => return false,
        };
        if let Some(next) = next.filter(|&i| is_video(i)) {
            if let Some(card) = self.card_at(next) {
                card.grab_focus();
            } else {
                imp.pending_focus.set(Some(next));
                self.ensure_visible(next);
                self.queue_allocate();
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::appearance::CardStat;
    use crate::pages::home::RecommendationItems;
    use crate::pages::settings::tests::{descendants, settle};
    use crate::widgets::feed_card::{CardMenu, DislikeMenu};
    use crate::widgets::stats_row::StatsRow;

    #[test]
    fn uniform_columns_fill_every_pixel() {
        for max in 1..=6 {
            for width in FEED_CELL_WIDTH..=2560 {
                let grid = Layout::new(width, max);
                assert_eq!(
                    grid.cols,
                    (width / FEED_CELL_WIDTH).min(max as i32) as usize
                );
                let mut edge = 0;
                for i in 0..grid.cols {
                    let (x, w) = grid.column(i);
                    assert_eq!(x, edge);
                    assert!(w == grid.base_w || w == grid.base_w + 1);
                    assert_eq!(grid.column(i + grid.cols), (x, w));
                    edge += w;
                }
                assert_eq!(edge, width);
            }
        }
        assert_eq!(Layout::new(100, 0).cols, 1);
    }

    #[test]
    fn row_intersection_overscan_and_anchor() {
        let mut grid = Layout {
            row_height: 300,
            scroll_y: 600.0,
            ..Layout::new(1800, 6)
        };
        assert_eq!(grid.range(600, 900.0, 0.0), 12..30);
        assert_eq!(grid.range(600, 900.0, 300.0), 6..36);
        grid.scroll_y += 0.25;
        assert_eq!(grid.range(600, 900.0, 0.0), 12..36);
        assert_eq!(grid.range(38, 900.0, 300.0), 6..38);
        assert_eq!(grid.y(13), -0.25);
        let next = Layout {
            row_height: 350,
            ..Layout::new(1800, 5)
        };
        assert_eq!(next.anchored_scroll(grid, grid.scroll_y), 700.25);
    }

    fn video(i: u32) -> FeedObject {
        FeedObject::new(bili_api::FeedItem {
            bvid: format!("BV{i}"),
            cid: 0,
            title: format!("测试视频 {i}"),
            owner_name: "测试作者".into(),
            owner_mid: 1,
            cover: format!("fixture-{}", i % 48),
            duration: 123,
            view: i.into(),
            danmaku: Some(56),
            like: (i != 0).then_some(12),
            pubdate: 0,
            rank: None,
            dislike: None,
        })
    }

    fn cache() -> Rc<CoverCache> {
        let cache = CoverCache::new(bili_api::Client::new(Default::default()).unwrap());
        for i in 0..48 {
            let texture: gdk::Texture = gdk::MemoryTexture::new(
                320,
                180,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(vec![128 + i; 320 * 180 * 4]),
                320 * 4,
            )
            .upcast();
            for w in [320, 480, 672, 960, 1280] {
                cache.insert_test_texture(
                    &bili_api::cover_url(&format!("fixture-{i}"), w, w * 9 / 16),
                    texture.clone(),
                );
            }
        }
        cache
    }

    fn xdo(args: &[&str]) {
        let status = std::process::Command::new("xdotool")
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "xdotool {args:?}");
        settle(100);
    }

    fn check_input(grid: &FeedGridView, first: &FeedObject) {
        let activations = Rc::new(RefCell::new(Vec::new()));
        let events = activations.clone();
        grid.connect_activate(move |_, pos| events.borrow_mut().push(pos));
        assert!(grid.grab_focus());
        let card = grid.card_at(0).unwrap();
        assert_eq!(grid.focused_card(), Some(card.clone()));
        xdo(&["mousemove", "80", "80", "click", "1"]);
        xdo(&["key", "Return"]);
        xdo(&["key", "Right"]);
        xdo(&["key", "space"]);
        assert_eq!(*activations.borrow(), [0, 0, 1]);
        for (key, idx) in [
            ("Down", 7),
            ("Left", 6),
            ("Up", 0),
            ("End", 610),
            ("Home", 0),
        ] {
            xdo(&["key", key]);
            assert_eq!(grid.focused_card(), grid.card_at(idx), "{key}");
            assert!(grid.card_at(idx).unwrap().is_focus());
        }

        let card = grid.card_at(0).unwrap();
        for key in ["Menu", "shift+F10"] {
            settle(180);
            xdo(&["key", key]);
            settle(180);
            let menu = descendants(card.upcast_ref())
                .into_iter()
                .find(|child| child.is::<gtk4::PopoverMenu>())
                .expect("menu");
            assert!(menu.is_mapped(), "{key}");
            xdo(&["key", "Escape"]);
            assert!(!menu.is_mapped());
            assert!(card.grab_focus());
        }
        eprintln!("dislike overlay start");
        first.set_dislike_state(1);
        settle(100);
        let undo = descendants(card.upcast_ref())
            .into_iter()
            .filter_map(|child| child.downcast::<gtk4::Button>().ok())
            .find(|button| button.label().as_deref() == Some("撤销"))
            .expect("undo");
        assert!(undo.grab_focus());
        assert!(undo.has_focus());
        undo.emit_clicked();
        eprintln!("dislike overlay end");
        assert!(!first.is_disliked());
        assert!(card.is_focus());
        assert_eq!(*activations.borrow(), [0, 0, 1]);
    }

    fn check_scroll(grid: &FeedGridView, window: &gtk4::Window) {
        let adj = grid.vadjustment().unwrap();
        let clock = window.frame_clock().unwrap();
        let mut peak = 0;
        let mut order = Vec::new();
        let steps = 1..=36;
        for i in steps.clone().chain(steps.rev()).chain([0]) {
            let y = if i == 0 {
                0.0
            } else {
                f64::from(i * 360) + 0.375
            };
            adj.set_value(y);
            settle(35);
            assert_eq!(adj.value(), y);
            let layout = grid.imp().layout.get();
            assert_eq!(layout.scroll_y, y);
            let idx = (y / f64::from(layout.row_height)).floor() as usize * layout.cols;
            let bounds = grid.card_at(idx).unwrap().compute_bounds(grid).unwrap();
            assert!((f64::from(bounds.y()) - layout.y(idx)).abs() < 0.001);
            let mut children = Vec::new();
            let mut child = grid.first_child();
            while let Some(card) = child {
                child = card.next_sibling();
                children.push(card);
            }
            assert!(children.starts_with(&order), "child order changed");
            order = children;
            peak = peak.max(order.len());
            assert_eq!(
                order.len(),
                grid.imp().active.borrow().len() + grid.imp().idle.borrow().len()
            );
            assert!(peak <= 64);
        }
        // Verify visual-order Tab / Shift+Tab entry after recycling scrambled DOM order.
        let mid_y = f64::from(grid.imp().layout.get().row_height * 10) + 12.5;
        adj.set_value(mid_y);
        settle(80);
        GtkWindowExt::set_focus(window, None::<&gtk4::Widget>);
        grid.set_focus_child(None::<&gtk4::Widget>);
        assert!(grid.child_focus(gtk4::DirectionType::TabForward));
        assert_eq!(
            grid.focused_card(),
            grid.visible_cards().into_iter().find(|c| c.is_focusable())
        );
        assert_eq!(adj.value(), mid_y);
        GtkWindowExt::set_focus(window, None::<&gtk4::Widget>);
        grid.set_focus_child(None::<&gtk4::Widget>);
        assert!(grid.child_focus(gtk4::DirectionType::TabBackward));
        assert_eq!(
            grid.focused_card(),
            grid.visible_cards()
                .into_iter()
                .rev()
                .find(|c| c.is_focusable())
        );
        assert_eq!(adj.value(), mid_y);
        adj.set_value(0.0);
        settle(80);
        settle(600);
        let paints = Rc::new(Cell::new(0));
        let counter = paints.clone();
        let handler = clock.connect_after_paint(move |_| counter.set(counter.get() + 1));
        settle(1200);
        clock.disconnect(handler);
        assert_eq!(paints.get(), 0);
        eprintln!("peak children={peak}, idle paints={}", paints.get());
    }

    fn check_stats(grid: &FeedGridView) {
        let appearance = AppearanceState::get();
        let card = grid.card_at(0).unwrap();
        let row = descendants(card.upcast_ref())
            .into_iter()
            .find_map(|w| w.downcast::<StatsRow>().ok())
            .unwrap();
        let first = row.first_child().unwrap();
        assert!(first.is_visible());
        assert!(!row.has_css_class("dim-label"));
        let snapshot = gtk4::Snapshot::new();
        row.parent().unwrap().snapshot_child(&row, &snapshot);
        fn assert_no_opacity(node: &gsk::RenderNode) {
            assert!(node.downcast_ref::<gsk::OpacityNode>().is_none());
            if let Some(transform) = node.downcast_ref::<gsk::TransformNode>() {
                assert_no_opacity(&transform.child());
            } else if let Some(container) = node.downcast_ref::<gsk::ContainerNode>() {
                for i in 0..container.n_children() {
                    assert_no_opacity(&container.child(i));
                }
            }
        }
        assert_no_opacity(&snapshot.to_node().expect("rendered stats"));
        let full = grid.imp().layout.get().row_height;
        appearance.set_card_stats(&[]);
        settle(100);
        assert_eq!(row.first_child(), Some(first.clone()));
        assert!(!first.is_visible());
        assert!(!row.is_visible());
        assert!(grid.imp().layout.get().row_height < full);
        appearance.set_card_stats(&[CardStat::Like]);
        settle(100);
        assert!(!grid.card_at(0).unwrap().has_visible_stats());
        assert!(grid.card_at(1).unwrap().has_visible_stats());
        assert_eq!(grid.imp().layout.get().row_height, full);
        appearance.set_card_stats(&[CardStat::View, CardStat::Danmaku]);
        settle(100);
        assert_eq!(grid.imp().layout.get().row_height, full);
        assert_eq!(row.first_child(), Some(first.clone()));
        assert!(first.is_visible());
    }

    fn check_reflow_and_tail(grid: &FeedGridView, items: &RecommendationItems) {
        let adj = grid.vadjustment().unwrap();
        let layout = grid.imp().layout.get();
        adj.set_value(f64::from(layout.row_height * 20) + 15.25);
        settle(100);
        assert_eq!(grid.imp().layout.get().y(120), -15.25, "initial anchor");
        let anchor = items.store.item(120).unwrap();
        for cols in [5, 4, 3, 2, 1, 6] {
            grid.set_max_columns(cols);
            settle(110);
            let layout = grid.imp().layout.get();
            assert_eq!(layout.cols, cols as usize);
            assert_eq!(items.store.n_items(), 611);
            assert_eq!(items.store.item(120), Some(anchor.clone()));
            assert_eq!(
                layout.y(120),
                -15.25,
                "reflow to {cols}, height {}, scroll {}",
                layout.row_height,
                adj.value()
            );
            assert_eq!(adj.value(), layout.scroll_y);
        }
        adj.set_value(adj.upper() - adj.page_size());
        settle(300);
        let before = adj.value();
        let existing = grid.card_at(610).unwrap();
        let title = descendants(existing.upcast_ref())
            .into_iter()
            .find(|w| w.has_css_class("bilinux-feed-title") && w.is_child_visible())
            .and_downcast::<gtk4::Label>()
            .unwrap();
        assert_eq!(title.label(), "测试视频 610");
        let changes = Rc::new(Cell::new(0));
        let counter = changes.clone();
        title.connect_label_notify(move |_| counter.set(counter.get() + 1));
        items.show_loading(grid);
        settle(100);
        assert_eq!(items.store.n_items(), 618);
        let placeholder = grid.card_at(611).unwrap();
        assert!(!placeholder.is_focusable() && !placeholder.can_target());
        items.replace_loading(&[video(611), video(612)]);
        settle(100);
        assert_eq!(adj.value(), before);
        assert_eq!(grid.card_at(610), Some(existing));
        assert_eq!(changes.get(), 0, "an existing card was rebound");
        assert!(grid.card_at(611).unwrap().is_focusable());
        items.show_loading(grid);
        settle(100);
        items.replace_loading(&[]);
        settle(100);
        assert!(grid.card_at(613).is_none());
        assert_eq!(changes.get(), 0);
        items.store.remove(0);
        assert!(grid.imp().active.borrow().is_empty());
        settle(100);
        assert!(grid.card_at(610).is_some());
        items.store.remove_all();
        assert!(grid.imp().active.borrow().is_empty());
        assert!(grid.imp().idle.borrow().len() <= MAX_IDLE_POOL);
        assert_eq!(adj.value(), 0.0);
    }

    #[test]
    #[ignore = "requires isolated Xvfb and xdotool"]
    fn feed_grid_view_widget_checks() {
        libadwaita::init().unwrap();
        crate::theme::install();
        crate::pages::home::install_css();
        let state = AppearanceState::get();
        let original = state.card_stats();
        state.set_card_stats(&[CardStat::View, CardStat::Danmaku]);
        let items = RecommendationItems::new();
        let videos: Vec<_> = (0..611).map(video).collect();
        items.replace_loading(&videos);
        let cache = cache();
        let grid = FeedGridView::new(
            &items.store,
            &cache,
            GridOptions {
                hide_owner: false,
                on_owner: None,
                card_menu: Some(CardMenu {
                    on_watch_later: Rc::new(|_| {}),
                    enabled: Rc::new(|| true),
                    dislike: Some(DislikeMenu {
                        on_dislike: Rc::new(|_, _| {}),
                        on_undo: Rc::new(|item| item.set_dislike_state(0)),
                    }),
                    tab_open: None,
                }),
            },
        );
        assert_eq!(grid.max_columns(), 6);
        grid.set_max_columns(0);
        assert_eq!(grid.max_columns(), 1);
        grid.set_max_columns(6);
        assert_eq!(
            grid.measure(gtk4::Orientation::Horizontal, -1),
            (296, 1776, -1, -1)
        );
        assert_eq!(
            grid.measure(gtk4::Orientation::Vertical, -1),
            (0, 0, -1, -1)
        );
        let scroll = gtk4::ScrolledWindow::builder()
            .child(&grid)
            .overlay_scrolling(false)
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .build();
        let window = gtk4::Window::builder()
            .decorated(false)
            .default_width(2560)
            .default_height(1440)
            .child(&scroll)
            .build();
        window.present();
        settle(450);
        eprintln!(
            "renderer={}, viewport={}x{}",
            window.renderer().unwrap().type_().name(),
            grid.width(),
            grid.height()
        );
        assert_eq!(
            grid.hadjustment().unwrap().page_size(),
            f64::from(grid.width())
        );
        check_stats(&grid);
        check_scroll(&grid, &window);
        check_input(&grid, &videos[0]);
        let weak = grid.downgrade();
        let weak_card = grid.card_at(0).unwrap().downgrade();
        check_reflow_and_tail(&grid, &items);
        window.destroy();
        drop(window);
        drop(scroll);
        drop(grid);
        settle(150);
        assert!(weak.upgrade().is_none());
        assert!(weak_card.upgrade().is_none());
        state.set_card_stats(&original);
    }
}
