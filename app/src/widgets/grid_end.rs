use std::{cell::Cell, rc::Rc};

use gtk4::prelude::*;

use crate::theme;
use crate::widgets::dyn_masonry_view::DynMasonryView;
use crate::widgets::feed_grid_view::FeedGridView;
use crate::widgets::virtual_list_view::VirtualListView;

pub const END_FOOTER_RESERVE: i32 = 54;

pub fn end_footer_offset(
    end: bool,
    has_items: bool,
    upper: f64,
    value: f64,
    page_size: f64,
) -> Option<f64> {
    if !end || !has_items || page_size <= 0.0 {
        return None;
    }
    if upper <= page_size + 1.0 {
        return Some(0.0);
    }
    let remaining = (upper - (value + page_size)).max(0.0);
    (remaining < f64::from(END_FOOTER_RESERVE)).then_some(remaining)
}

#[cfg(test)]
pub fn should_show_end_footer(
    end: bool,
    has_items: bool,
    upper: f64,
    value: f64,
    page_size: f64,
) -> bool {
    end_footer_offset(end, has_items, upper, value, page_size).is_some()
}

fn set_target_reserve(target: &gtk4::Widget, reserve: i32) {
    if let Some(view) = target.downcast_ref::<VirtualListView>() {
        view.set_bottom_reserve(reserve);
    } else if let Some(grid) = target.downcast_ref::<FeedGridView>() {
        grid.set_bottom_reserve(reserve);
    } else if let Some(masonry) = target.downcast_ref::<DynMasonryView>() {
        masonry.set_bottom_reserve(reserve);
    } else if reserve > 0 {
        if !target.has_css_class(theme::LIST_END_RESERVE) {
            target.add_css_class(theme::LIST_END_RESERVE);
        }
    } else if target.has_css_class(theme::LIST_END_RESERVE) {
        target.remove_css_class(theme::LIST_END_RESERVE);
    }
}

fn sync_footer(
    adjustment: &gtk4::Adjustment,
    end: &Cell<bool>,
    has_items: &Cell<bool>,
    offset_y: &Cell<i32>,
    root: &gtk4::glib::WeakRef<gtk4::Overlay>,
    footer: &gtk4::glib::WeakRef<gtk4::Label>,
) {
    let Some(footer) = footer.upgrade() else {
        return;
    };
    match end_footer_offset(
        end.get(),
        has_items.get(),
        adjustment.upper(),
        adjustment.value(),
        adjustment.page_size(),
    ) {
        Some(remaining) => {
            let new_offset = remaining.round() as i32;
            let changed = offset_y.replace(new_offset) != new_offset;
            if !footer.is_visible() {
                footer.set_visible(true);
            } else if changed && let Some(root) = root.upgrade() {
                root.queue_allocate();
            }
        }
        None => {
            offset_y.set(0);
            if footer.is_visible() {
                footer.set_visible(false);
            }
        }
    }
}

pub struct GridEndOverlay {
    root: gtk4::Overlay,
    scrolled: gtk4::ScrolledWindow,
    target: gtk4::Widget,
    footer: gtk4::Label,
    end: Rc<Cell<bool>>,
    has_items: Rc<Cell<bool>>,
    offset_y: Rc<Cell<i32>>,
    pending_sync: Rc<Cell<bool>>,
}

impl GridEndOverlay {
    pub fn new(scrolled: &gtk4::ScrolledWindow, grid: &gtk4::GridView) -> Self {
        Self::for_widget(scrolled, grid)
    }

    pub fn for_widget(scrolled: &gtk4::ScrolledWindow, target: &impl IsA<gtk4::Widget>) -> Self {
        let root = gtk4::Overlay::new();
        root.set_overflow(gtk4::Overflow::Hidden);
        root.set_child(Some(scrolled));
        let footer = gtk4::Label::builder()
            .label("没有更多了")
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::End)
            .can_target(false)
            .focusable(false)
            .css_classes([theme::LIST_END, "dim-label"])
            .visible(false)
            .build();
        root.add_overlay(&footer);
        root.set_clip_overlay(&footer, true);
        let offset_y = Rc::new(Cell::new(0));
        {
            let footer_weak = footer.downgrade();
            let offset_pos = Rc::clone(&offset_y);
            root.connect_get_child_position(move |overlay, child| {
                let footer = footer_weak.upgrade()?;
                if child != footer.upcast_ref::<gtk4::Widget>() {
                    return None;
                }
                let ow = overlay.width();
                let oh = overlay.height();
                let nw = child.measure(gtk4::Orientation::Horizontal, -1).1;
                let width = if ow > 0 { nw.min(ow) } else { nw };
                let nh = child.measure(gtk4::Orientation::Vertical, width).1;
                let x = ((ow - width) / 2).max(0);
                let y = oh - nh + offset_pos.get();
                Some(gtk4::gdk::Rectangle::new(x, y, width, nh))
            });
        }
        let this = Self {
            root,
            scrolled: scrolled.clone(),
            target: target.clone().upcast(),
            footer,
            end: Rc::new(Cell::new(false)),
            has_items: Rc::new(Cell::new(false)),
            offset_y,
            pending_sync: Rc::new(Cell::new(false)),
        };
        this.bind_adjustment();
        this
    }

    fn bind_adjustment(&self) {
        let adjustment = self.scrolled.vadjustment();
        {
            let end = self.end.clone();
            let has_items = self.has_items.clone();
            let offset_y = self.offset_y.clone();
            let root = self.root.downgrade();
            let footer = self.footer.downgrade();
            adjustment.connect_value_changed(move |adjustment| {
                sync_footer(adjustment, &end, &has_items, &offset_y, &root, &footer);
            });
        }
        {
            let end = self.end.clone();
            let has_items = self.has_items.clone();
            let offset_y = self.offset_y.clone();
            let pending_sync = self.pending_sync.clone();
            let root = self.root.downgrade();
            let footer = self.footer.downgrade();
            adjustment.connect_changed(move |adjustment| {
                if !pending_sync.replace(true) {
                    let adj = adjustment.downgrade();
                    let end = end.clone();
                    let has_items = has_items.clone();
                    let offset_y = offset_y.clone();
                    let pending_sync = pending_sync.clone();
                    let root = root.clone();
                    let footer = footer.clone();
                    gtk4::glib::idle_add_local_once(move || {
                        pending_sync.set(false);
                        if let Some(adj) = adj.upgrade() {
                            sync_footer(&adj, &end, &has_items, &offset_y, &root, &footer);
                        }
                    });
                }
            });
        }
    }

    pub fn widget(&self) -> &gtk4::Overlay {
        &self.root
    }

    #[cfg(test)]
    pub(crate) fn footer(&self) -> &gtk4::Label {
        &self.footer
    }

    pub fn set_end(&self, end: bool, has_items: bool) {
        self.end.set(end);
        self.has_items.set(has_items);
        let reserve = if end && has_items {
            END_FOOTER_RESERVE
        } else {
            0
        };
        set_target_reserve(&self.target, reserve);
        let adjustment = self.scrolled.vadjustment();
        let root = self.root.downgrade();
        let footer = self.footer.downgrade();
        sync_footer(
            &adjustment,
            &self.end,
            &self.has_items,
            &self.offset_y,
            &root,
            &footer,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::settings::tests::settle;
    use crate::widgets::virtual_list_view::{HeightMode, VirtualListView};

    fn check_virtual_list_geometry(name: &str, mode: HeightMode, css_class: &str) {
        let items = gtk4::gio::ListStore::new::<gtk4::StringObject>();
        for i in 0..30 {
            items.append(&gtk4::StringObject::new(&format!("Row {i}")));
        }
        let view = VirtualListView::new(&items, mode, false);
        view.add_css_class(css_class);
        view.set_factory(
            |_| {
                gtk4::Label::builder()
                    .height_request(60)
                    .halign(gtk4::Align::Fill)
                    .xalign(0.0)
                    .build()
            },
            |row, item: &gtk4::StringObject, _| row.set_label(&item.string()),
            |_| {},
        );
        let clamp = libadwaita::ClampScrollable::builder()
            .maximum_size(860)
            .tightening_threshold(860)
            .child(&view)
            .build();
        let scrolled = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .vexpand(true)
            .child(&clamp)
            .build();
        let end = GridEndOverlay::for_widget(&scrolled, &view);
        let win = gtk4::Window::builder()
            .default_width(480)
            .default_height(360)
            .child(end.widget())
            .build();
        win.present();
        settle(160);

        let vadj = scrolled.vadjustment();
        end.set_end(true, true);
        settle(120);
        assert_eq!(
            view.margin_bottom(),
            0,
            "{name}: must not set margin_bottom"
        );
        assert_eq!(view.bottom_reserve(), END_FOOTER_RESERVE);

        let max_v = (vadj.upper() - vadj.page_size()).max(0.0);
        assert!(
            max_v > 200.0,
            "{name}: list must be scrollable (max_v={max_v})"
        );

        // Scroll to bottom: footer visible below last row, full viewport bounds.
        vadj.set_value(max_v);
        settle(120);
        assert_eq!(view.margin_bottom(), 0, "{name}: margin_bottom at bottom");
        let vb_bot = view.compute_bounds(&scrolled).unwrap();
        assert!(
            (vb_bot.y() + vb_bot.height() - scrolled.height() as f32).abs() <= 1.0,
            "{name}: view bounds bottom must match scrolled height at bottom ({vb_bot:?} vs {})",
            scrolled.height()
        );
        assert!(
            end.footer().is_visible(),
            "{name}: footer visible at bottom"
        );
        let fb_bot = end.footer().compute_bounds(end.widget()).unwrap();
        let painted_bot = view.paint_rows_for_test();
        let last_row_bottom = painted_bot
            .iter()
            .map(|r| {
                let b = r.compute_bounds(&scrolled).unwrap();
                b.y() + b.height()
            })
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(
            fb_bot.y() >= last_row_bottom - 0.5,
            "{name}: footer top ({}) must sit below last row bottom ({last_row_bottom})",
            fb_bot.y()
        );

        // Scroll up by 25 px: footer remains visible and slides down by ~25 px.
        vadj.set_value((max_v - 25.0).max(0.0));
        settle(120);
        assert!(
            end.footer().is_visible(),
            "{name}: footer visible near bottom"
        );
        let fb_mid_end = end.footer().compute_bounds(end.widget()).unwrap();
        assert!(
            ((fb_mid_end.y() - fb_bot.y()) - 25.0).abs() <= 1.5,
            "{name}: footer must slide with scroll (bot={}, near={})",
            fb_bot.y(),
            fb_mid_end.y()
        );

        // Scroll back to middle and top: footer hidden, full viewport bounds,
        // and painted rows reach the bottom edge of the ScrolledWindow.
        for pos in [max_v * 0.5, 0.0] {
            vadj.set_value(pos);
            settle(120);
            assert_eq!(view.margin_bottom(), 0, "{name}: margin_bottom at {pos}");
            assert!(!end.footer().is_visible(), "{name}: footer hidden at {pos}");
            let vb = view.compute_bounds(&scrolled).unwrap();
            assert!(
                (vb.y() + vb.height() - scrolled.height() as f32).abs() <= 1.0,
                "{name}: view bounds bottom must match scrolled height at {pos} ({vb:?} vs {})",
                scrolled.height()
            );
            let max_painted_bottom = view
                .paint_rows_for_test()
                .iter()
                .map(|r| {
                    let b = r.compute_bounds(&scrolled).unwrap();
                    b.y() + b.height()
                })
                .fold(f32::NEG_INFINITY, f32::max);
            assert!(
                max_painted_bottom >= scrolled.height() as f32 - 0.5,
                "{name}: painted rows must reach scrolled bottom at {pos} ({max_painted_bottom} vs {})",
                scrolled.height()
            );
        }

        // Idle check: 0 paints when stationary (wait for overlay scrollbar fade-out).
        settle(900);
        let paints = Rc::new(Cell::new(0u32));
        let counter = Rc::clone(&paints);
        let clock = win.frame_clock().unwrap();
        let id = clock.connect_after_paint(move |_| counter.set(counter.get() + 1));
        settle(400);
        clock.disconnect(id);
        assert_eq!(
            paints.get(),
            0,
            "{name}: stationary idle must emit 0 paints"
        );

        win.close();
        settle(60);
    }

    #[test]
    fn footer_only_shows_at_end() {
        assert!(!should_show_end_footer(false, true, 1000.0, 800.0, 200.0));
        assert!(!should_show_end_footer(true, false, 1000.0, 800.0, 200.0));
        assert!(!should_show_end_footer(true, true, 1000.0, 100.0, 200.0));
        assert!(should_show_end_footer(true, true, 1000.0, 800.0, 200.0));
        assert!(should_show_end_footer(true, true, 100.0, 0.0, 200.0));

        assert_eq!(
            end_footer_offset(true, true, 1000.0, 800.0, 200.0),
            Some(0.0)
        );
        assert_eq!(
            end_footer_offset(true, true, 1000.0, 775.0, 200.0),
            Some(25.0)
        );
        let near = end_footer_offset(true, true, 1000.0, 746.1, 200.0).unwrap();
        assert!((near - 53.9).abs() < 1e-6);
        assert_eq!(end_footer_offset(true, true, 1000.0, 746.0, 200.0), None);
        assert_eq!(end_footer_offset(true, true, 1000.0, 100.0, 200.0), None);
        assert_eq!(end_footer_offset(true, true, 100.0, 0.0, 200.0), Some(0.0));
        assert_eq!(end_footer_offset(true, true, 100.0, 0.0, 0.0), None);
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn grid_end_widget_checks() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();

        let factory = gtk4::SignalListItemFactory::new();
        let items = gtk4::gio::ListStore::new::<gtk4::glib::Object>();
        let selection = gtk4::NoSelection::new(Some(items));
        let grid = gtk4::GridView::new(Some(selection), Some(factory));
        let scrolled = gtk4::ScrolledWindow::new();
        scrolled.set_child(Some(&grid));
        let end = GridEndOverlay::new(&scrolled, &grid);
        assert!(end.widget().child().is_some());
        assert!(
            end.widget()
                .child()
                .and_downcast::<gtk4::ScrolledWindow>()
                .and_then(|scroll| scroll.child())
                .and_downcast::<gtk4::GridView>()
                .is_some()
        );
        end.set_end(true, true);
        assert_eq!(grid.margin_bottom(), 0);
        assert!(grid.has_css_class(theme::LIST_END_RESERVE));
        end.set_end(false, false);
        assert_eq!(grid.margin_bottom(), 0);
        assert!(!grid.has_css_class(theme::LIST_END_RESERVE));

        let list_factory = gtk4::SignalListItemFactory::new();
        let list_items = gtk4::gio::ListStore::new::<gtk4::glib::Object>();
        let list_sel = gtk4::NoSelection::new(Some(list_items));
        let list_view = gtk4::ListView::new(Some(list_sel), Some(list_factory));
        let clamp = libadwaita::ClampScrollable::builder()
            .maximum_size(880)
            .child(&list_view)
            .build();
        let list_scroll = gtk4::ScrolledWindow::new();
        list_scroll.set_child(Some(&clamp));
        let list_end = GridEndOverlay::for_widget(&list_scroll, &list_view);
        assert!(
            list_end
                .widget()
                .child()
                .and_downcast::<gtk4::ScrolledWindow>()
                .and_then(|scroll| scroll.child())
                .and_downcast::<libadwaita::ClampScrollable>()
                .is_some()
        );
        list_end.set_end(true, true);
        assert_eq!(list_view.margin_bottom(), 0);
        assert!(list_view.has_css_class(theme::LIST_END_RESERVE));
        list_end.set_end(false, false);
        assert_eq!(list_view.margin_bottom(), 0);
        assert!(!list_view.has_css_class(theme::LIST_END_RESERVE));

        // Presented-window geometry checks for VirtualListView with CSS padding.
        check_virtual_list_geometry(
            "msg-list-variable",
            HeightMode::Variable {
                estimated_height: 60,
            },
            theme::MSG_LIST,
        );
        check_virtual_list_geometry(
            "whisper-session-uniform",
            HeightMode::Uniform,
            theme::WHISPER_SESSION_LIST,
        );

        // Presented-window geometry check for built-in GtkListView with LIST_END_RESERVE.
        let lv_items = gtk4::gio::ListStore::new::<gtk4::StringObject>();
        for i in 0..30 {
            lv_items.append(&gtk4::StringObject::new(&format!("Builtin {i}")));
        }
        let lv_factory = gtk4::SignalListItemFactory::new();
        lv_factory.connect_setup(|_, obj| {
            let item = obj.downcast_ref::<gtk4::ListItem>().unwrap();
            item.set_child(Some(&gtk4::Label::builder().height_request(50).build()));
        });
        lv_factory.connect_bind(|_, obj| {
            let item = obj.downcast_ref::<gtk4::ListItem>().unwrap();
            let text = item.item().and_downcast::<gtk4::StringObject>().unwrap();
            item.child()
                .and_downcast::<gtk4::Label>()
                .unwrap()
                .set_label(&text.string());
        });
        let lv = gtk4::ListView::new(
            Some(gtk4::NoSelection::new(Some(lv_items))),
            Some(lv_factory),
        );
        let lv_clamp = libadwaita::ClampScrollable::builder()
            .maximum_size(880)
            .child(&lv)
            .build();
        let lv_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .vexpand(true)
            .child(&lv_clamp)
            .build();
        let lv_end = GridEndOverlay::for_widget(&lv_scroll, &lv);
        let lv_win = gtk4::Window::builder()
            .default_width(480)
            .default_height(360)
            .child(lv_end.widget())
            .build();
        lv_win.present();
        settle(160);
        lv_end.set_end(true, true);
        settle(120);
        assert_eq!(lv.margin_bottom(), 0);
        assert!(lv.has_css_class(theme::LIST_END_RESERVE));
        let lv_vadj = lv_scroll.vadjustment();
        let lv_max = (lv_vadj.upper() - lv_vadj.page_size()).max(0.0);
        lv_vadj.set_value(lv_max);
        settle(120);
        assert!(lv_end.footer().is_visible());
        let lv_vb_bot = lv.compute_bounds(&lv_scroll).unwrap();
        assert!((lv_vb_bot.y() + lv_vb_bot.height() - lv_scroll.height() as f32).abs() <= 1.0);
        lv_vadj.set_value(0.0);
        settle(120);
        assert!(!lv_end.footer().is_visible());
        assert_eq!(lv.margin_bottom(), 0);
        let lv_vb_top = lv.compute_bounds(&lv_scroll).unwrap();
        assert!((lv_vb_top.y() + lv_vb_top.height() - lv_scroll.height() as f32).abs() <= 1.0);
        let mut max_row_bottom = f32::NEG_INFINITY;
        let mut child = lv.first_child();
        while let Some(c) = child {
            if c.is_child_visible()
                && let Some(b) = c.compute_bounds(&lv_scroll)
            {
                max_row_bottom = max_row_bottom.max(b.y() + b.height());
            }
            child = c.next_sibling();
        }
        assert!(
            max_row_bottom >= lv_scroll.height() as f32 - 0.5,
            "GtkListView rows must reach scrolled bottom ({max_row_bottom} vs {})",
            lv_scroll.height()
        );
        lv_win.close();
        settle(60);
    }
}
