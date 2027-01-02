//! Virtual scrollable for uniform lists, variable-height lists and grids.
//! Rows keep their GTK sibling position. Visual order lives in the index map.

use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib, graphene, gsk};
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::OnceLock;

use super::virtual_grid_view::Columns;
use crate::pages::home::is_menu_key;

const MAX_IDLE_POOL: usize = 48;

#[derive(Clone, Copy)]
pub(crate) enum HeightMode {
    Uniform,
    Variable { estimated_height: i32 },
}

// Fenwick tree over variable row heights. Point corrections, prefix sums and
// offset lookup cost O(log n). Tail inserts never rebuild previous entries.
#[derive(Default)]
struct Heights {
    values: Vec<i32>,
    sums: Vec<i64>,
}

impl Heights {
    fn prefix(&self, mut n: usize) -> i64 {
        let mut sum = 0;
        while n > 0 {
            sum += self.sums[n - 1];
            n &= n - 1;
        }
        sum
    }

    fn index(&self, y: f64) -> usize {
        let mut step = self.values.len().next_power_of_two();
        let (mut n, mut total) = (0, 0);
        while step > 0 {
            let next = n + step;
            if next <= self.sums.len() && (total + self.sums[next - 1]) as f64 <= y {
                total += self.sums[next - 1];
                n = next;
            }
            step >>= 1;
        }
        n
    }

    fn set(&mut self, i: usize, height: i32) {
        let delta = i64::from(height - self.values[i]);
        if delta == 0 {
            return;
        }
        self.values[i] = height;
        let mut n = i + 1;
        while n <= self.sums.len() {
            self.sums[n - 1] += delta;
            n += n & n.wrapping_neg();
        }
    }

    fn splice(&mut self, pos: usize, removed: usize, added: usize, estimate: i32) {
        if removed == added {
            for i in pos..pos + added {
                self.set(i, estimate);
            }
            return;
        }
        self.values
            .splice(pos..pos + removed, std::iter::repeat_n(estimate, added));
        if pos == self.sums.len() {
            for i in pos..self.values.len() {
                let start = (i + 1) & i;
                self.sums
                    .push(i64::from(estimate) + self.prefix(i) - self.prefix(start));
            }
        } else {
            self.sums.clear();
            self.sums.extend(self.values.iter().copied().map(i64::from));
            for i in 0..self.sums.len() {
                let parent = i | (i + 1);
                if parent < self.sums.len() {
                    self.sums[parent] += self.sums[i];
                }
            }
        }
    }
}

#[derive(Default)]
struct Layout {
    columns: Columns,
    uniform: i32,
    heights: Heights,
    width: i32,
    scroll: f64,
    page: f64,
    n: usize,
    bottom_reserve: i32,
}

impl Layout {
    fn top(&self, index: usize) -> f64 {
        if self.uniform > 0 {
            (index / self.columns.count) as f64 * f64::from(self.uniform)
        } else {
            self.heights.prefix(index) as f64
        }
    }

    fn height(&self, index: usize) -> i32 {
        if self.uniform > 0 {
            self.uniform
        } else {
            self.heights.values[index]
        }
    }

    fn index(&self, y: f64) -> usize {
        let index = if self.uniform > 0 {
            (y / f64::from(self.uniform)).floor() as usize * self.columns.count
        } else {
            self.heights.index(y)
        };
        index.min(self.n.saturating_sub(1))
    }

    fn max_scroll(&self) -> f64 {
        if self.n == 0 {
            return 0.0;
        }
        let total = if self.uniform > 0 {
            self.n.div_ceil(self.columns.count) as f64 * f64::from(self.uniform)
        } else {
            self.heights.prefix(self.n) as f64
        };
        (total + f64::from(self.bottom_reserve) - self.page).max(0.0)
    }

    fn range(&self, y: f64, overscan: f64) -> Range<usize> {
        let start = self.index((y - overscan).max(0.0));
        let end = self.index(y + self.page + overscan) + self.columns.count;
        start..end.min(self.n)
    }

    fn keep(&self, scroll: f64) -> Range<usize> {
        self.range(scroll, (self.page * 0.45).clamp(128.0, 480.0))
    }

    fn target(&self, goal: Goal) -> f64 {
        if self.n == 0 {
            return 0.0;
        }
        let y = match goal {
            Goal::Anchor(i, offset) => {
                let i = i.min(self.n - 1);
                let height = f64::from(self.height(i));
                self.top(i)
                    + if offset < height {
                        offset
                    } else {
                        height - 1.0
                    }
            }
            Goal::Reveal(i) => {
                let i = i.min(self.n - 1);
                let top = self.top(i);
                let bottom = top + f64::from(self.height(i));
                self.scroll.clamp((bottom - self.page).min(top), top)
            }
            Goal::Bottom => self.max_scroll(),
        };
        y.clamp(0.0, self.max_scroll())
    }

    fn anchor(&self, y: f64) -> Goal {
        let i = self.index(y);
        Goal::Anchor(i, y - self.top(i))
    }
}

#[derive(Clone, Copy)]
enum Goal {
    Anchor(usize, f64),
    Reveal(usize),
    Bottom,
}

// Setup-time handlers resolve the current item even after a splice. A notify
// subscription belongs to the binding and is disconnected before rebind.
#[derive(Default, Clone)]
pub(crate) struct RowBinding(Rc<BindingState>);

#[derive(Default)]
struct BindingState {
    item: RefCell<Option<glib::Object>>,
    position: Cell<Option<u32>>,
    notify: RefCell<Option<glib::SignalHandlerId>>,
}

impl RowBinding {
    pub fn item<T: IsA<glib::Object>>(&self) -> Option<T> {
        self.0.item.borrow().clone().and_downcast()
    }

    pub fn position(&self) -> Option<u32> {
        self.0.position.get()
    }

    pub fn watch(&self, id: glib::SignalHandlerId) {
        self.0.notify.replace(Some(id));
    }

    fn clear(&self) {
        self.0.position.set(None);
        if let Some(item) = self.0.item.take()
            && let Some(id) = self.0.notify.take()
        {
            item.disconnect(id);
        }
    }
}

struct Slot {
    row: gtk4::Widget,
    binding: RowBinding,
    index: Rc<Cell<Option<usize>>>,
    dirty: Cell<bool>,
    measured: Cell<bool>,
}

type Bind = dyn Fn(&gtk4::Widget, &glib::Object, &RowBinding);
type RowFn = dyn Fn(&gtk4::Widget);

struct Factory {
    make: Box<dyn Fn(RowBinding) -> gtk4::Widget>,
    bind: Box<Bind>,
    unbind: Box<RowFn>,
}

// GtkBox and GtkLabel can delegate grab_focus to a descendant. Keyboard
// navigation targets the row itself, independently of its implementation.
fn focus_row(row: &gtk4::Widget) -> bool {
    if let Some(root) = row.root() {
        root.set_focus(Some(row));
    }
    row.is_focus()
}

mod imp {
    use super::*;

    pub struct VirtualListView {
        pub(super) hadjustment: RefCell<Option<gtk4::Adjustment>>,
        pub(super) vadjustment: RefCell<Option<gtk4::Adjustment>>,
        pub(super) vadj_handler: RefCell<Option<glib::SignalHandlerId>>,
        hscroll_policy: Cell<gtk4::ScrollablePolicy>,
        vscroll_policy: Cell<gtk4::ScrollablePolicy>,
        pub(super) updating_adj: Cell<bool>,
        pub(super) items: OnceCell<gio::ListModel>,
        pub(super) items_handler: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) mode: Cell<HeightMode>,
        pub(super) grid: Cell<u32>,
        pub(super) single: Cell<bool>,
        pub(super) factory: OnceCell<Factory>,
        pub(super) menu: OnceCell<Box<RowFn>>,
        pub(super) layout: RefCell<Layout>,
        pub(super) active: RefCell<BTreeMap<usize, Slot>>,
        pub(super) idle: RefCell<Vec<Slot>>,
        pub(super) synced: Cell<Option<(usize, usize)>>,
        pub(super) goal: Cell<Option<Goal>>,
        pub(super) pending_focus: Cell<Option<usize>>,
        pub(super) resize: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for VirtualListView {
        const NAME: &'static str = "BilinuxVirtualListView";
        type Type = super::VirtualListView;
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
                items: OnceCell::new(),
                items_handler: RefCell::default(),
                mode: Cell::new(HeightMode::Uniform),
                grid: Cell::default(),
                single: Cell::default(),
                factory: OnceCell::new(),
                menu: OnceCell::new(),
                layout: RefCell::default(),
                active: RefCell::default(),
                idle: RefCell::default(),
                synced: Cell::default(),
                goal: Cell::default(),
                pending_focus: Cell::default(),
                resize: Cell::default(),
            }
        }
    }

    impl VirtualListView {
        fn disconnect_vertical(&self) {
            let old = self.vadjustment.take();
            let handler = self.vadj_handler.take();
            if let (Some(adj), Some(id)) = (old, handler) {
                adj.disconnect(id);
            }
        }
    }

    impl ObjectImpl for VirtualListView {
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
                name => unreachable!("unknown VirtualListView property {name}"),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "hadjustment" => self.hadjustment.borrow().to_value(),
                "vadjustment" => self.vadjustment.borrow().to_value(),
                "hscroll-policy" => self.hscroll_policy.get().to_value(),
                "vscroll-policy" => self.vscroll_policy.get().to_value(),
                name => unreachable!("unknown VirtualListView property {name}"),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_overflow(gtk4::Overflow::Hidden);
            obj.set_hexpand(true);
            obj.set_vexpand(true);
        }

        fn dispose(&self) {
            if let (Some(items), Some(id)) = (self.items.get(), self.items_handler.take()) {
                items.disconnect(id);
            }
            self.disconnect_vertical();
            self.hadjustment.take();
            for slot in self.active.take().into_values().chain(self.idle.take()) {
                slot.index.set(None);
                slot.binding.clear();
                if let Some(factory) = self.factory.get() {
                    (factory.unbind)(&slot.row);
                }
                slot.row.unparent();
            }
        }
    }

    impl WidgetImpl for VirtualListView {
        fn map(&self) {
            self.parent_map();
            self.obj().queue_allocate();
        }

        fn measure(&self, orientation: gtk4::Orientation, _: i32) -> (i32, i32, i32, i32) {
            // GTK invalidates this request on descendant queue_resize, but
            // retains it through scroll-only queue_allocate.
            self.resize.set(true);
            if orientation == gtk4::Orientation::Horizontal {
                Columns::request(self.grid.get())
            } else {
                (0, 0, -1, -1)
            }
        }

        fn size_allocate(&self, width: i32, height: i32, _: i32) {
            if width > 0 && height > 0 && self.obj().is_mapped() && self.factory.get().is_some() {
                self.obj().layout_rows(width, height);
            }
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let (pad_top, pad_bottom) = obj.compute_bounds(&*obj).map_or((0.0, 0.0), |b| {
                let top = f64::from(-b.y()).max(0.0);
                let bottom = (f64::from(b.y() + b.height()) - f64::from(obj.height())).max(0.0);
                (top, bottom)
            });
            for row in obj.paint_rows(pad_top, pad_bottom) {
                obj.snapshot_child(&row, snapshot);
            }
        }

        fn focus(&self, dir: gtk4::DirectionType) -> bool {
            let obj = self.obj();
            if let Some(child) = obj.focus_child() {
                if child.child_focus(dir) {
                    return true;
                }
                let Some(i) = obj.index_of(&child) else {
                    return false;
                };
                let next = match dir {
                    gtk4::DirectionType::TabBackward => i.checked_sub(1),
                    gtk4::DirectionType::TabForward => Some(i + 1),
                    _ => None,
                };
                return next.is_some_and(|j| obj.move_focus(j));
            }
            let mut rows = obj.visible_rows();
            if matches!(
                dir,
                gtk4::DirectionType::TabBackward
                    | gtk4::DirectionType::Up
                    | gtk4::DirectionType::Left
            ) {
                rows.reverse();
            }
            rows.iter().any(focus_row)
        }

        fn grab_focus(&self) -> bool {
            self.obj().visible_rows().iter().any(focus_row)
        }
    }

    impl ScrollableImpl for VirtualListView {
        fn border(&self) -> Option<gtk4::Border> {
            None
        }
    }
}

glib::wrapper! {
    pub struct VirtualListView(ObjectSubclass<imp::VirtualListView>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Scrollable;
}

impl VirtualListView {
    pub(crate) fn new(items: &impl IsA<gio::ListModel>, mode: HeightMode, single: bool) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        let model: gio::ListModel = items.clone().upcast();
        imp.mode.set(mode);
        imp.single.set(single);
        imp.items.set(model.clone()).unwrap();
        let weak = obj.downgrade();
        let id = model.connect_items_changed(move |_, pos, removed, added| {
            if let Some(view) = weak.upgrade() {
                view.items_changed(pos as usize, removed as usize, added as usize);
            }
        });
        imp.items_handler.replace(Some(id));
        obj.items_changed(0, 0, model.n_items() as usize);
        obj
    }

    pub(super) fn set_grid_columns(&self, max: u32) {
        self.imp().grid.set(max);
    }

    pub(crate) fn set_factory<W: IsA<gtk4::Widget>, T: IsA<glib::Object>>(
        &self,
        make: impl Fn(RowBinding) -> W + 'static,
        bind: impl Fn(&W, &T, &RowBinding) + 'static,
        unbind: impl Fn(&W) + 'static,
    ) {
        let factory = Factory {
            make: Box::new(move |binding| make(binding).upcast()),
            bind: Box::new(move |row, item, binding| {
                bind(
                    row.downcast_ref().unwrap(),
                    item.downcast_ref().unwrap(),
                    binding,
                );
            }),
            unbind: Box::new(move |row| unbind(row.downcast_ref().unwrap())),
        };
        assert!(self.imp().factory.set(factory).is_ok());
        self.queue_allocate();
    }

    pub(crate) fn set_menu<W: IsA<gtk4::Widget>>(&self, popup: impl Fn(&W) + 'static) {
        let _ = self
            .imp()
            .menu
            .set(Box::new(move |row| popup(row.downcast_ref().unwrap())));
    }

    pub(crate) fn model(&self) -> &gio::ListModel {
        self.imp().items.get().unwrap()
    }

    /// Force a single logical position to rebind and re-measure on the next
    /// allocation (e.g. when a section header moves onto a neighboring row).
    pub(crate) fn rebind_position(&self, position: u32) {
        let pos = position as usize;
        let imp = self.imp();
        if let Some(slot) = imp.active.borrow().get(&pos) {
            slot.dirty.set(true);
            slot.measured.set(false);
            imp.synced.set(None);
            self.queue_allocate();
            return;
        }
        if let HeightMode::Variable { estimated_height } = imp.mode.get() {
            let mut l = imp.layout.borrow_mut();
            if pos < l.heights.values.len() {
                l.heights.set(pos, estimated_height.max(1));
                drop(l);
                self.queue_allocate();
            }
        }
    }
    pub(crate) fn is_single_click_activate(&self) -> bool {
        self.imp().single.get()
    }

    pub fn connect_activate<F: Fn(&Self, u32) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("activate", false, move |args| {
            f(&args[0].get().unwrap(), args[1].get().unwrap());
            None
        })
    }

    pub fn focused_row(&self) -> Option<gtk4::Widget> {
        self.focus_child()
    }

    fn index_of(&self, row: &gtk4::Widget) -> Option<usize> {
        self.imp()
            .active
            .borrow()
            .iter()
            .find_map(|(&i, s)| (&s.row == row).then_some(i))
    }

    fn visible_rows(&self) -> Vec<gtk4::Widget> {
        let imp = self.imp();
        let l = imp.layout.borrow();
        if l.width <= 0 || l.n == 0 || (l.uniform == 0 && l.heights.values.is_empty()) {
            return vec![];
        }
        imp.active
            .borrow()
            .range(l.range(l.scroll, 0.0))
            .filter(|(i, _)| l.top(**i) < l.scroll + l.page)
            .map(|(_, slot)| slot.row.clone())
            .collect()
    }

    fn paint_rows(&self, pad_top: f64, pad_bottom: f64) -> Vec<gtk4::Widget> {
        let imp = self.imp();
        let l = imp.layout.borrow();
        if l.width <= 0 || l.n == 0 || (l.uniform == 0 && l.heights.values.is_empty()) {
            return vec![];
        }
        let min_y = l.scroll - pad_top;
        let bot_y = l.scroll + l.page + pad_bottom;
        let start = l.index(min_y.max(0.0));
        let end = (l.index(bot_y) + l.columns.count).min(l.n);
        imp.active
            .borrow()
            .range(start..end)
            .filter(|(i, _)| {
                let top = l.top(**i);
                top + f64::from(l.height(**i)) > min_y && top < bot_y
            })
            .map(|(_, slot)| slot.row.clone())
            .collect()
    }

    pub fn set_bottom_reserve(&self, px: i32) {
        let px = px.max(0);
        let mut l = self.imp().layout.borrow_mut();
        if l.bottom_reserve != px {
            l.bottom_reserve = px;
            drop(l);
            self.queue_allocate();
        }
    }

    pub fn bottom_reserve(&self) -> i32 {
        self.imp().layout.borrow().bottom_reserve
    }

    #[cfg(test)]
    pub(super) fn paint_rows_for_test(&self) -> Vec<gtk4::Widget> {
        let (pad_top, pad_bottom) = self.compute_bounds(self).map_or((0.0, 0.0), |b| {
            let top = f64::from(-b.y()).max(0.0);
            let bottom = (f64::from(b.y() + b.height()) - f64::from(self.height())).max(0.0);
            (top, bottom)
        });
        self.paint_rows(pad_top, pad_bottom)
    }

    fn items_changed(&self, pos: usize, removed: usize, added: usize) {
        let imp = self.imp();
        let mut l = imp.layout.borrow_mut();
        let tail = pos == l.n && removed == 0;
        let shift = |i: usize| {
            if i < pos {
                i
            } else if i >= pos + removed {
                i - removed + added
            } else {
                pos + (i - pos).min(added.saturating_sub(1))
            }
        };
        if !tail {
            let goal = imp
                .goal
                .get()
                .or_else(|| (l.width > 0 && l.n > 0).then(|| l.anchor(l.scroll)));
            imp.goal.set(goal.map(|goal| match goal {
                Goal::Anchor(i, offset) => Goal::Anchor(shift(i), offset),
                Goal::Reveal(i) => Goal::Reveal(shift(i)),
                Goal::Bottom => Goal::Bottom,
            }));
            imp.pending_focus.set(imp.pending_focus.get().map(shift));
        }
        if let HeightMode::Variable { estimated_height } = imp.mode.get() {
            l.heights
                .splice(pos, removed, added, estimated_height.max(1));
        }
        l.n = l.n - removed + added;
        let empty = l.n == 0;
        if empty {
            l.scroll = 0.0;
            l.uniform = 0;
            imp.goal.set(None);
            imp.pending_focus.set(None);
        }
        drop(l);
        if !tail {
            imp.synced.set(None);
            let old = imp.active.take();
            for (i, slot) in old {
                if (pos..pos + removed).contains(&i) {
                    if i - pos >= added {
                        self.retire(slot);
                        continue;
                    }
                    slot.dirty.set(true);
                    slot.binding.clear();
                }
                let j = shift(i);
                slot.index.set(Some(j));
                if !slot.dirty.get() {
                    slot.binding.0.position.set(Some(j as u32));
                }
                imp.active.borrow_mut().insert(j, slot);
            }
        }
        if empty && let Some(adj) = self.vadjustment() {
            adj.set_value(0.0);
        }
        self.queue_allocate();
    }

    fn on_scroll_value_changed(&self, y: f64) {
        let imp = self.imp();
        imp.goal.set(None);
        let range = {
            let mut l = imp.layout.borrow_mut();
            l.scroll = y;
            (self.is_mapped()
                && self.width() > 0
                && l.width == self.width()
                && l.n > 0
                && (l.uniform > 0 || !l.heights.values.is_empty()))
            .then(|| l.keep(y))
        };
        if let Some(range) = range {
            self.sync(range);
        }
        self.queue_allocate();
    }

    fn retire(&self, slot: Slot) {
        let imp = self.imp();
        slot.index.set(None);
        slot.binding.clear();
        (imp.factory.get().unwrap().unbind)(&slot.row);
        slot.row.set_child_visible(false);
        if imp.idle.borrow().len() < MAX_IDLE_POOL {
            imp.idle.borrow_mut().push(slot);
        } else {
            slot.row.unparent();
        }
    }

    fn sync(&self, keep: Range<usize>) {
        let imp = self.imp();
        let range = (keep.start, keep.end);
        if imp.synced.get() == Some(range) {
            return;
        }
        let factory = imp.factory.get().unwrap();
        let exiting: Vec<_> = imp
            .active
            .borrow()
            .keys()
            .copied()
            .filter(|i| !keep.contains(i))
            .collect();
        let mut reuse = Vec::new();
        for i in exiting {
            let slot = imp.active.borrow_mut().remove(&i).unwrap();
            if slot
                .row
                .state_flags()
                .contains(gtk4::StateFlags::FOCUS_WITHIN)
            {
                self.retire(slot);
            } else {
                reuse.push(slot);
            }
        }
        for i in keep {
            if imp
                .active
                .borrow()
                .get(&i)
                .is_some_and(|slot| !slot.dirty.get())
            {
                continue;
            }
            let slot = imp
                .active
                .borrow_mut()
                .remove(&i)
                .or_else(|| reuse.pop())
                .or_else(|| imp.idle.borrow_mut().pop())
                .unwrap_or_else(|| self.create_slot(factory));
            slot.index.set(None);
            slot.binding.clear();
            let item = self.model().item(i as u32).unwrap();
            slot.binding.0.item.replace(Some(item.clone()));
            slot.binding.0.position.set(Some(i as u32));
            (factory.bind)(&slot.row, &item, &slot.binding);
            slot.index.set(Some(i));
            slot.dirty.set(false);
            slot.measured.set(false);
            if !slot.row.is_child_visible() {
                slot.row.set_child_visible(true);
            }
            imp.active.borrow_mut().insert(i, slot);
        }
        for slot in reuse {
            self.retire(slot);
        }
        imp.synced.set(Some(range));
    }

    fn layout_rows(&self, width: i32, height: i32) {
        let imp = self.imp();
        let mut l = imp.layout.borrow_mut();
        let width_changed = l.width != width;
        let adj = self.vadjustment();
        let value = adj.as_ref().map_or(0.0, gtk4::Adjustment::value);
        let goal = imp.goal.take().unwrap_or_else(|| {
            if l.n > 0 && (l.uniform > 0 || !l.heights.values.is_empty()) {
                l.anchor(value)
            } else {
                Goal::Anchor(0, 0.0)
            }
        });
        l.width = width;
        l.columns = Columns::new(width, imp.grid.get());
        l.page = f64::from(height);
        let variable = matches!(imp.mode.get(), HeightMode::Variable { .. });
        if width_changed && let HeightMode::Variable { estimated_height } = imp.mode.get() {
            let n = l.n;
            l.heights = Heights::default();
            l.heights.splice(0, 0, n, estimated_height.max(1));
        }
        let resize = imp.resize.take();
        if variable && (width_changed || resize) {
            for slot in imp.active.borrow().values() {
                slot.measured.set(false);
            }
        }
        if !variable && l.n > 0 && (l.uniform == 0 || width_changed) {
            if imp.active.borrow().is_empty() {
                self.sync(0..1);
            }
            let active = imp.active.borrow();
            let first = active.values().next().unwrap();
            l.uniform = first
                .row
                .measure(gtk4::Orientation::Vertical, l.columns.widest())
                .1
                .max(1);
        }
        // Recompute the same logical anchor after measuring. A jump to the
        // bottom can expose additional rows when estimates were too large.
        for _ in 0..16 {
            l.scroll = l.target(goal);
            let keep = l.keep(l.scroll);
            self.sync(keep.clone());
            if !variable {
                break;
            }
            for (&i, slot) in imp.active.borrow().iter() {
                if !slot.measured.replace(true) {
                    let h = slot
                        .row
                        .measure(gtk4::Orientation::Vertical, width)
                        .1
                        .max(1);
                    l.heights.set(i, h);
                }
            }
            l.scroll = l.target(goal);
            let needed = l.keep(l.scroll);
            if needed.start >= keep.start && needed.end <= keep.end {
                break;
            }
        }
        for (&i, slot) in imp.active.borrow().iter() {
            let (x, w) = l.columns.rect(i);
            let point = graphene::Point::new(x as f32, (l.top(i) - l.scroll) as f32);
            slot.row.allocate(
                w,
                l.height(i),
                -1,
                Some(gsk::Transform::new().translate(&point)),
            );
        }
        let (y, page, upper) = (l.scroll, l.page, l.max_scroll() + l.page);
        drop(l);
        imp.updating_adj.set(true);
        if let Some(adj) = adj {
            if adj.upper() != upper || adj.page_size() != page {
                adj.configure(y, 0.0, upper, (page * 0.1).max(32.0), page * 0.9, page);
            } else if y != value {
                adj.set_value(y);
            }
        }
        let w = f64::from(width);
        if let Some(adj) = self.hadjustment()
            && (adj.upper() != w || adj.page_size() != w)
        {
            adj.configure(0.0, 0.0, w, w * 0.1, w * 0.9, w);
        }
        imp.updating_adj.set(false);
        if let Some(i) = imp.pending_focus.take() {
            let row = imp.active.borrow().get(&i).map(|s| s.row.clone());
            if let Some(row) = row {
                focus_row(&row);
            }
        }
    }

    pub fn scroll_to(&self, position: u32) {
        if position < self.model().n_items() {
            self.imp().goal.set(Some(Goal::Reveal(position as usize)));
            self.queue_allocate();
        }
    }

    pub fn scroll_to_bottom(&self) {
        self.imp().goal.set(Some(Goal::Bottom));
        self.queue_allocate();
    }

    pub fn focus_position(&self, position: u32) {
        self.move_focus(position as usize);
    }

    fn move_focus(&self, i: usize) -> bool {
        if i >= self.model().n_items() as usize {
            return false;
        }
        self.imp().pending_focus.set(Some(i));
        self.scroll_to(i as u32);
        true
    }

    fn key(&self, i: usize, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        let Some(row) = self.focused_row().filter(|row| row.is_focus()) else {
            return false;
        };
        if is_menu_key(key, mods) {
            let Some(menu) = self.imp().menu.get() else {
                return false;
            };
            menu(&row);
            return true;
        }
        if matches!(key, gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space) {
            self.emit_by_name::<()>("activate", &[&(i as u32)]);
            return true;
        }
        let cols = self.imp().layout.borrow().columns.count;
        let next = match key {
            gdk::Key::Up => i.checked_sub(cols),
            gdk::Key::Down => Some(i + cols),
            gdk::Key::Left => i.checked_sub(1),
            gdk::Key::Right => Some(i + 1),
            gdk::Key::Home => Some(0),
            gdk::Key::End => (self.model().n_items() as usize).checked_sub(1),
            _ => return false,
        };
        if let Some(next) = next {
            self.move_focus(next);
        }
        true
    }

    fn create_slot(&self, factory: &Factory) -> Slot {
        let binding = RowBinding::default();
        let row = (factory.make)(binding.clone());
        row.add_css_class("bilinux-vlist-row");
        if self.imp().grid.get() > 0 {
            row.add_css_class(crate::theme::FEED_GRID_ITEM);
        }
        row.set_focusable(true);
        let index = Rc::new(Cell::new(None));
        if self.is_single_click_activate() {
            let click = gtk4::GestureClick::new();
            click.set_button(gdk::BUTTON_PRIMARY);
            let weak = self.downgrade();
            let bound = index.clone();
            let pressed = Rc::new(Cell::new(None));
            let start = pressed.clone();
            click.connect_pressed(move |_, _, _, _| start.set(bound.get()));
            let bound = index.clone();
            click.connect_released(move |gesture, count, x, y| {
                if let (Some(view), Some(row), Some(i)) =
                    (weak.upgrade(), gesture.widget(), bound.get())
                    && count == 1
                    && pressed.take() == Some(i)
                    && (0.0..f64::from(row.width())).contains(&x)
                    && (0.0..f64::from(row.height())).contains(&y)
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    focus_row(&row);
                    view.emit_by_name::<()>("activate", &[&(i as u32)]);
                }
            });
            row.add_controller(click);
        }
        let keys = gtk4::EventControllerKey::new();
        let weak = self.downgrade();
        let bound = index.clone();
        keys.connect_key_pressed(move |_, key, _, mods| {
            if let (Some(view), Some(i)) = (weak.upgrade(), bound.get())
                && view.key(i, key, mods)
            {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        row.add_controller(keys);
        row.set_child_visible(false);
        row.set_parent(self);
        Slot {
            row,
            binding,
            index,
            dirty: Cell::default(),
            measured: Cell::default(),
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::pages::settings::tests::settle;

    #[test]
    fn height_index_tracks_splices_and_corrections() {
        let mut h = Heights::default();
        h.splice(0, 0, 19, 30);
        h.set(3, 45);
        h.splice(0, 0, 3, 40);
        h.splice(5, 1, 0, 30);
        h.splice(21, 0, 8, 12);
        h.splice(6, 2, 2, 17);
        let mut total = 0;
        for (i, &v) in h.values.iter().enumerate() {
            assert_eq!(h.prefix(i), total);
            assert_eq!(h.index(total as f64), i);
            total += i64::from(v);
            assert_eq!(h.index(total as f64 - 0.125), i);
        }
        assert_eq!(h.prefix(h.values.len()), total);
    }

    pub(in crate::widgets) fn check(mode: HeightMode, grid: bool) {
        let items = gio::ListStore::new::<gtk4::StringObject>();
        let make = |i: u32| gtk4::StringObject::new(&i.to_string());
        items.extend_from_slice(&(0..2000).map(make).collect::<Vec<_>>());
        let view = if grid {
            VirtualListView::new_grid(&items, 6)
        } else {
            VirtualListView::new(&items, mode, true)
        };
        let variable = matches!(mode, HeightMode::Variable { .. });
        let binds = Rc::new(Cell::new(0));
        let count = binds.clone();
        view.set_factory(
            |_| gtk4::Label::new(None),
            move |row, item: &gtk4::StringObject, _| {
                let i = item.string().parse::<i32>().unwrap();
                row.set_height_request(if variable { 45 + i % 4 * 13 } else { 64 });
                row.set_label(&format!("测试行 {i}"));
                count.set(count.get() + 1);
            },
            |_| {},
        );
        let scrolled = gtk4::ScrolledWindow::builder().child(&view).build();
        let win = gtk4::Window::builder()
            .default_width(960)
            .default_height(480)
            .child(&scrolled)
            .build();
        assert_eq!(binds.get(), 0);
        win.present();
        settle(250);
        eprintln!("renderer={:?}", win.renderer().unwrap().type_());
        let adj = scrolled.vadjustment();
        let cols = if grid { 3 } else { 1 };
        assert_eq!(view.imp().layout.borrow().columns.count, cols);
        let row = |i: usize| view.imp().active.borrow()[&i].row.clone();
        let mut peak = 0;
        for k in 1..=16 {
            adj.set_value(f64::from(k * 413) + 0.375);
            settle(45);
            let l = view.imp().layout.borrow();
            let i = l.index(adj.value());
            let y = row(i).compute_bounds(&view).unwrap().y();
            assert!((f64::from(y) - (l.top(i) - adj.value())).abs() < 0.001);
            assert_eq!(adj.value().fract(), 0.375);
            peak = peak.max(view.imp().active.borrow().len() + view.imp().idle.borrow().len());
        }
        assert!(peak <= 64);
        let before = binds.get();
        items.append(&make(2000));
        settle(60);
        assert_eq!(binds.get(), before);
        let i = view.imp().layout.borrow().index(adj.value());
        let original = row(i);
        let y = original.compute_bounds(&view).unwrap().y();
        items.splice(0, 0, &(0..cols as u32).map(make).collect::<Vec<_>>());
        settle(90);
        let i = i + cols;
        assert_eq!(row(i), original);
        assert_eq!(original.compute_bounds(&view).unwrap().y(), y);
        if variable {
            let prev = row(i - 1);
            let old = adj.value();
            prev.set_height_request(prev.height() + 37);
            settle(100);
            assert_eq!(adj.value(), old + 37.0);
            assert_eq!(original.compute_bounds(&view).unwrap().y(), y);
        }
        items.splice(i as u32, 1, &[make(2222)]);
        settle(70);
        assert_eq!(row(i), original);
        assert_eq!(
            row(i).downcast::<gtk4::Label>().unwrap().text(),
            "测试行 2222"
        );
        view.focus_position(1200);
        settle(100);
        assert_eq!(view.focused_row(), Some(row(1200)));
        assert!(view.key(1200, gdk::Key::Down, gdk::ModifierType::empty()));
        settle(70);
        assert_eq!(view.focused_row(), Some(row(1200 + cols)));
        assert!(view.child_focus(gtk4::DirectionType::TabForward));
        settle(70);
        assert_eq!(view.focused_row(), Some(row(1201 + cols)));
        assert!(view.child_focus(gtk4::DirectionType::TabBackward));
        settle(70);
        assert_eq!(view.focused_row(), Some(row(1200 + cols)));
        view.scroll_to_bottom();
        settle(120);
        assert_eq!(adj.value(), adj.upper() - adj.page_size());
        let last = row(items.n_items() as usize - 1)
            .compute_bounds(&view)
            .unwrap();
        assert_eq!(last.y() + last.height(), view.height() as f32);
        settle(600);
        let paints = Rc::new(Cell::new(0));
        let counter = paints.clone();
        let clock = win.frame_clock().unwrap();
        let id = clock.connect_after_paint(move |_| counter.set(counter.get() + 1));
        settle(1200);
        clock.disconnect(id);
        eprintln!("peak children={peak}, idle paints={}", paints.get());
        assert_eq!(paints.get(), 0);
        let weak = view.downgrade();
        let weak_row = row(items.n_items() as usize - 1).downgrade();
        items.remove_all();
        settle(60);
        assert_eq!(adj.value(), 0.0);
        drop(original);
        win.close();
        drop((win, scrolled, view));
        settle(60);
        assert!(weak.upgrade().is_none() && weak_row.upgrade().is_none());
    }

    #[test]
    #[ignore = "requires isolated Xvfb"]
    fn virtual_list_view_widget_checks() {
        libadwaita::init().unwrap();
        crate::theme::install();
        check(HeightMode::Uniform, false);
        check(
            HeightMode::Variable {
                estimated_height: 80,
            },
            false,
        );
    }
}
