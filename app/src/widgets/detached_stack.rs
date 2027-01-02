//! Single-page container that unparents inactive pages from the widget tree so
//! GTK hover/crossing invalidations never cascade into hidden tabs or pages.
//!
//! Descendant `ScrolledWindow` scroll offsets are snapshotted before unparent
//! and restored on re-mount, including a bounded post-mount guard for
//! `GtkViewport` adjustments that reset to `0.0..=1.0` on the next layout pass.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

const RESTORE_GUARD_MS: u64 = 250;
const MAX_RESTORE_REAPPLIES: u8 = 4;
const SNAPSHOT_MIN_VALUE: f64 = 0.0;
const RESET_MAX_VALUE: f64 = 1.0;
const RESTORE_EPSILON: f64 = 0.5;

struct PageEntry {
    name: Option<String>,
    child: gtk4::Widget,
    saved_scroll: Vec<(glib::WeakRef<gtk4::Adjustment>, f64)>,
}

struct RestoreGuard {
    adj: glib::WeakRef<gtk4::Adjustment>,
    changed_id: Option<glib::SignalHandlerId>,
    value_id: Option<glib::SignalHandlerId>,
    timeout_id: Option<glib::SourceId>,
    writing: bool,
    restored_once: bool,
    reapplies: u8,
}

impl RestoreGuard {
    fn cancel(&mut self) {
        if let Some(id) = self.timeout_id.take() {
            id.remove();
        }
        if let Some(adj) = self.adj.upgrade() {
            if let Some(id) = self.changed_id.take() {
                adj.disconnect(id);
            }
            if let Some(id) = self.value_id.take() {
                adj.disconnect(id);
            }
        } else {
            self.changed_id = None;
            self.value_id = None;
        }
    }
}

fn collect_scrolled_windows(root: &gtk4::Widget, out: &mut Vec<gtk4::ScrolledWindow>) {
    let mut stack = vec![root.clone()];
    while let Some(widget) = stack.pop() {
        if widget.is::<gtk4::Popover>() {
            continue;
        }
        if let Ok(scroll) = widget.clone().downcast::<gtk4::ScrolledWindow>() {
            out.push(scroll);
        }
        let mut child = widget.first_child();
        while let Some(node) = child {
            child = node.next_sibling();
            stack.push(node);
        }
    }
}

fn snapshot_scroll(root: &gtk4::Widget) -> Vec<(glib::WeakRef<gtk4::Adjustment>, f64)> {
    let mut scrollers = Vec::new();
    collect_scrolled_windows(root, &mut scrollers);
    let mut saved = Vec::new();
    for scroll in scrollers {
        for adj in [scroll.vadjustment(), scroll.hadjustment()] {
            let value = adj.value();
            if value > SNAPSHOT_MIN_VALUE {
                saved.push((adj.downgrade(), value));
            }
        }
    }
    saved
}

fn can_restore(adj: &gtk4::Adjustment, saved: f64) -> Option<f64> {
    let edge = adj.upper() - adj.page_size();
    if edge >= saved - RESTORE_EPSILON {
        Some(saved.clamp(adj.lower(), edge.max(adj.lower())))
    } else {
        None
    }
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct DetachedStack {
        pub(super) pages: RefCell<Vec<PageEntry>>,
        pub(super) visible_name: RefCell<Option<String>>,
        pub(super) active_child: RefCell<Option<gtk4::Widget>>,
        pub(super) restore_guards: RefCell<Vec<Rc<RefCell<RestoreGuard>>>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DetachedStack {
        type ParentType = gtk4::Widget;
        type Type = super::DetachedStack;
        const NAME: &'static str = "BilinuxDetachedStack";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }
    }

    impl ObjectImpl for DetachedStack {
        fn dispose(&self) {
            self.obj().clear();
        }
    }

    impl WidgetImpl for DetachedStack {}
}

glib::wrapper! {
    pub struct DetachedStack(ObjectSubclass<imp::DetachedStack>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Default for DetachedStack {
    fn default() -> Self {
        Self::new()
    }
}

impl DetachedStack {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn add_named(&self, child: &impl IsA<gtk4::Widget>, name: Option<&str>) {
        let imp = self.imp();
        let child: gtk4::Widget = child.clone().upcast();
        let name_owned = name.map(str::to_owned);
        if let Some(ref target) = name_owned
            && let Some(pos) = imp
                .pages
                .borrow()
                .iter()
                .position(|entry| entry.name.as_deref() == Some(target.as_str()))
        {
            let removed = imp.pages.borrow_mut().remove(pos);
            if removed.child.parent().as_ref() == Some(self.upcast_ref()) {
                removed.child.unparent();
            }
            if imp.active_child.borrow().as_ref() == Some(&removed.child) {
                imp.active_child.borrow_mut().take();
                imp.visible_name.borrow_mut().take();
            }
        }
        let make_visible = imp.active_child.borrow().is_none();
        imp.pages.borrow_mut().push(PageEntry {
            name: name_owned.clone(),
            child: child.clone(),
            saved_scroll: Vec::new(),
        });
        if make_visible {
            child.set_parent(self);
            *imp.active_child.borrow_mut() = Some(child);
            *imp.visible_name.borrow_mut() = name_owned;
        }
    }

    pub fn set_visible_child_name(&self, name: &str) {
        let imp = self.imp();
        if imp.visible_name.borrow().as_deref() == Some(name) {
            return;
        }
        let next = {
            let mut pages = imp.pages.borrow_mut();
            let Some(entry) = pages
                .iter_mut()
                .find(|entry| entry.name.as_deref() == Some(name))
            else {
                return;
            };
            (entry.child.clone(), std::mem::take(&mut entry.saved_scroll))
        };
        self.cancel_restore_guards();

        let previous = imp.active_child.borrow_mut().take();
        let previous_name = imp.visible_name.borrow_mut().take();
        if let Some(old) = previous {
            let saved = snapshot_scroll(&old);
            if let Some(ref prev_name) = previous_name
                && let Some(entry) = imp
                    .pages
                    .borrow_mut()
                    .iter_mut()
                    .find(|entry| entry.name.as_deref() == Some(prev_name.as_str()))
            {
                entry.saved_scroll = saved;
            }
            if old.parent().as_ref() == Some(self.upcast_ref()) {
                old.unparent();
            }
        }

        let (child, saved_scroll) = next;
        child.set_parent(self);
        *imp.active_child.borrow_mut() = Some(child);
        *imp.visible_name.borrow_mut() = Some(name.to_owned());
        self.restore_scroll_offsets(saved_scroll);
    }

    pub fn visible_child_name(&self) -> Option<String> {
        self.imp().visible_name.borrow().clone()
    }

    pub fn visible_child(&self) -> Option<gtk4::Widget> {
        self.imp().active_child.borrow().clone()
    }

    pub fn clear(&self) {
        let imp = self.imp();
        self.cancel_restore_guards();
        if let Some(active) = imp.active_child.borrow_mut().take()
            && active.parent().as_ref() == Some(self.upcast_ref())
        {
            active.unparent();
        }
        imp.visible_name.borrow_mut().take();
        let pages = std::mem::take(&mut *imp.pages.borrow_mut());
        for entry in pages {
            if entry.child.parent().as_ref() == Some(self.upcast_ref()) {
                entry.child.unparent();
            }
        }
    }

    fn cancel_restore_guards(&self) {
        let guards = std::mem::take(&mut *self.imp().restore_guards.borrow_mut());
        for guard in guards {
            guard.borrow_mut().cancel();
        }
    }

    fn remove_restore_guard(&self, target: &Rc<RefCell<RestoreGuard>>) {
        self.imp()
            .restore_guards
            .borrow_mut()
            .retain(|guard| !Rc::ptr_eq(guard, target));
    }

    fn restore_scroll_offsets(&self, saved_scroll: Vec<(glib::WeakRef<gtk4::Adjustment>, f64)>) {
        for (weak_adj, saved) in saved_scroll {
            let Some(adj) = weak_adj.upgrade() else {
                continue;
            };
            let restored_once = if let Some(target) = can_restore(&adj, saved) {
                adj.set_value(target);
                true
            } else {
                false
            };
            if restored_once && saved <= RESET_MAX_VALUE {
                continue;
            }
            let guard = Rc::new(RefCell::new(RestoreGuard {
                adj: adj.downgrade(),
                changed_id: None,
                value_id: None,
                timeout_id: None,
                writing: false,
                restored_once,
                reapplies: 0,
            }));

            let stack_weak = self.downgrade();
            let guard_weak = Rc::downgrade(&guard);
            let changed_id = adj.connect_changed(move |adj| {
                let Some(guard) = guard_weak.upgrade() else {
                    return;
                };
                let target = {
                    let mut g = guard.borrow_mut();
                    if g.writing {
                        return;
                    }
                    let Some(target) = can_restore(adj, saved) else {
                        return;
                    };
                    let val = adj.value();
                    if (val - target).abs() <= RESTORE_EPSILON {
                        g.restored_once = true;
                        return;
                    }
                    let needs_restore = !g.restored_once
                        || (saved > RESET_MAX_VALUE
                            && val <= RESET_MAX_VALUE
                            && g.reapplies < MAX_RESTORE_REAPPLIES);
                    if !needs_restore {
                        return;
                    }
                    g.writing = true;
                    if g.restored_once {
                        g.reapplies += 1;
                    } else {
                        g.restored_once = true;
                    }
                    target
                };
                adj.set_value(target);
                guard.borrow_mut().writing = false;
                if saved <= RESET_MAX_VALUE {
                    guard.borrow_mut().cancel();
                    if let Some(stack) = stack_weak.upgrade() {
                        stack.remove_restore_guard(&guard);
                    }
                }
            });

            let stack_weak = self.downgrade();
            let guard_weak = Rc::downgrade(&guard);
            let value_id = adj.connect_value_changed(move |adj| {
                let Some(guard) = guard_weak.upgrade() else {
                    return;
                };
                enum Action {
                    None,
                    Restore(f64),
                    Cancel,
                }
                let action = {
                    let mut g = guard.borrow_mut();
                    if g.writing {
                        return;
                    }
                    let val = adj.value();
                    if (val - saved).abs() <= RESTORE_EPSILON {
                        g.restored_once = true;
                        Action::None
                    } else if (SNAPSHOT_MIN_VALUE..=RESET_MAX_VALUE).contains(&val)
                        && saved > RESET_MAX_VALUE
                    {
                        if let Some(target) = can_restore(adj, saved)
                            && g.reapplies < MAX_RESTORE_REAPPLIES
                        {
                            g.writing = true;
                            g.restored_once = true;
                            g.reapplies += 1;
                            Action::Restore(target)
                        } else {
                            Action::None
                        }
                    } else {
                        Action::Cancel
                    }
                };
                match action {
                    Action::None => {}
                    Action::Restore(target) => {
                        adj.set_value(target);
                        guard.borrow_mut().writing = false;
                    }
                    Action::Cancel => {
                        guard.borrow_mut().cancel();
                        if let Some(stack) = stack_weak.upgrade() {
                            stack.remove_restore_guard(&guard);
                        }
                    }
                }
            });

            let stack_weak = self.downgrade();
            let guard_weak = Rc::downgrade(&guard);
            let timeout_id =
                glib::timeout_add_local_once(Duration::from_millis(RESTORE_GUARD_MS), move || {
                    if let Some(guard) = guard_weak.upgrade() {
                        guard.borrow_mut().timeout_id = None;
                        guard.borrow_mut().cancel();
                        if let Some(stack) = stack_weak.upgrade() {
                            stack.remove_restore_guard(&guard);
                        }
                    }
                });

            {
                let mut g = guard.borrow_mut();
                g.changed_id = Some(changed_id);
                g.value_id = Some(value_id);
                g.timeout_id = Some(timeout_id);
            }
            self.imp().restore_guards.borrow_mut().push(guard);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::settings::tests::settle;
    use crate::widgets::virtual_list_view::{HeightMode, VirtualListView};
    use gtk4::gio;
    use libadwaita as adw;

    #[test]
    #[ignore = "isolated Xvfb; verifies unparent/reparent, scroll preservation, and teardown"]
    fn detached_stack_widget_checks() {
        adw::init().unwrap();
        let stack = DetachedStack::new();
        let box_content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        for i in 0..80 {
            box_content.append(
                &gtk4::Label::builder()
                    .label(format!("row {i}"))
                    .height_request(40)
                    .build(),
            );
        }
        let box_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .child(&box_content)
            .build();

        let model = gio::ListStore::new::<gtk4::StringObject>();
        for i in 0..80 {
            model.append(&gtk4::StringObject::new(&format!("item {i}")));
        }
        let vlist = VirtualListView::new(&model, HeightMode::Uniform, false);
        vlist.set_factory(
            |_| gtk4::Label::builder().height_request(40).build(),
            |label: &gtk4::Label, item: &gtk4::StringObject, _| {
                label.set_label(&item.string());
            },
            |_| {},
        );
        let vlist_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .child(&vlist)
            .build();

        let other = gtk4::Label::new(Some("other"));
        stack.add_named(&box_scroll, Some("box"));
        stack.add_named(&vlist_scroll, Some("vlist"));
        stack.add_named(&other, Some("other"));
        assert_eq!(stack.visible_child_name().as_deref(), Some("box"));
        assert!(box_scroll.parent().is_some());
        assert!(vlist_scroll.parent().is_none());
        assert!(other.parent().is_none());

        let window = gtk4::Window::builder()
            .title(format!("bilinux-detached-stack-{}", std::process::id()))
            .default_width(480)
            .default_height(400)
            .child(&stack)
            .build();
        window.present();
        settle(100);

        // Box / GtkViewport scroll preservation across detach/re-mount.
        let box_target = 1234.5;
        box_scroll.vadjustment().set_value(box_target);
        settle(40);
        stack.set_visible_child_name("other");
        settle(40);
        assert!(box_scroll.parent().is_none());
        assert!(other.parent().is_some());
        assert!(!box_scroll.is_mapped());
        assert!(other.is_mapped());

        stack.set_visible_child_name("box");
        settle(320);
        assert!(box_scroll.parent().is_some());
        assert!(other.parent().is_none());
        assert!(
            (box_scroll.vadjustment().value() - box_target).abs() <= 2.0,
            "box scroll lost: got {}",
            box_scroll.vadjustment().value()
        );
        assert!(
            stack.imp().restore_guards.borrow().is_empty(),
            "restore guards must clean up after timeout"
        );

        // VirtualListView scroll preservation across detach/re-mount.
        stack.set_visible_child_name("vlist");
        settle(80);
        let vlist_target = 920.0;
        vlist_scroll.vadjustment().set_value(vlist_target);
        settle(40);
        stack.set_visible_child_name("other");
        settle(40);
        assert!(vlist_scroll.parent().is_none());
        stack.set_visible_child_name("vlist");
        settle(320);
        assert!(
            (vlist_scroll.vadjustment().value() - vlist_target).abs() <= 2.0,
            "vlist scroll lost: got {}",
            vlist_scroll.vadjustment().value()
        );

        // User scrolling away during the guard window cancels the guard.
        stack.set_visible_child_name("other");
        settle(30);
        stack.set_visible_child_name("box");
        box_scroll.vadjustment().set_value(400.0);
        settle(120);
        assert!(
            (box_scroll.vadjustment().value() - 400.0).abs() <= 2.0,
            "guard must not fight user scroll: got {}",
            box_scroll.vadjustment().value()
        );

        // Window destroy + clear leaks zero page widgets.
        let weak_stack = stack.downgrade();
        let weak_box = box_scroll.downgrade();
        let weak_vlist = vlist_scroll.downgrade();
        let weak_other = other.downgrade();
        stack.clear();
        window.set_child(None::<&gtk4::Widget>);
        window.close();
        drop(box_scroll);
        drop(vlist_scroll);
        drop(other);
        drop(stack);
        settle(40);
        assert!(weak_stack.upgrade().is_none());
        assert!(weak_box.upgrade().is_none());
        assert!(weak_vlist.upgrade().is_none());
        assert!(weak_other.upgrade().is_none());
    }
}
