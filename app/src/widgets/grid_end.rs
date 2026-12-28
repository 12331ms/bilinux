use std::{cell::Cell, rc::Rc};

use gtk4::prelude::*;

use crate::theme;

pub const END_FOOTER_RESERVE: i32 = 54;

pub fn should_show_end_footer(
    end: bool,
    has_items: bool,
    upper: f64,
    value: f64,
    page_size: f64,
) -> bool {
    end && has_items
        && page_size > 0.0
        && (upper <= page_size + 1.0 || value + page_size >= upper - 2.0)
}

pub struct GridEndOverlay {
    root: gtk4::Overlay,
    scrolled: gtk4::ScrolledWindow,
    target: gtk4::Widget,
    footer: gtk4::Label,
    end: Rc<Cell<bool>>,
    has_items: Rc<Cell<bool>>,
}

impl GridEndOverlay {
    pub fn new(scrolled: &gtk4::ScrolledWindow, grid: &gtk4::GridView) -> Self {
        Self::for_widget(scrolled, grid)
    }

    pub fn for_widget(scrolled: &gtk4::ScrolledWindow, target: &impl IsA<gtk4::Widget>) -> Self {
        let root = gtk4::Overlay::new();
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
        let this = Self {
            root,
            scrolled: scrolled.clone(),
            target: target.clone().upcast(),
            footer,
            end: Rc::new(Cell::new(false)),
            has_items: Rc::new(Cell::new(false)),
        };
        this.bind_adjustment();
        this
    }

    fn bind_adjustment(&self) {
        let adjustment = self.scrolled.vadjustment();
        let sync = |adjustment: &gtk4::Adjustment,
                    end: &Cell<bool>,
                    has_items: &Cell<bool>,
                    footer: &gtk4::glib::WeakRef<gtk4::Label>| {
            let Some(footer) = footer.upgrade() else {
                return;
            };
            let visible = should_show_end_footer(
                end.get(),
                has_items.get(),
                adjustment.upper(),
                adjustment.value(),
                adjustment.page_size(),
            );
            if footer.is_visible() != visible {
                footer.set_visible(visible);
            }
        };
        {
            let end = self.end.clone();
            let has_items = self.has_items.clone();
            let footer = self.footer.downgrade();
            adjustment.connect_value_changed(move |adjustment| {
                sync(adjustment, &end, &has_items, &footer);
            });
        }
        {
            let end = self.end.clone();
            let has_items = self.has_items.clone();
            let footer = self.footer.downgrade();
            adjustment.connect_changed(move |adjustment| {
                sync(adjustment, &end, &has_items, &footer);
            });
        }
    }

    pub fn widget(&self) -> &gtk4::Overlay {
        &self.root
    }

    pub fn set_end(&self, end: bool, has_items: bool) {
        self.end.set(end);
        self.has_items.set(has_items);
        let margin = if end && has_items {
            END_FOOTER_RESERVE
        } else {
            0
        };
        if self.target.margin_bottom() != margin {
            self.target.set_margin_bottom(margin);
        }
        let adjustment = self.scrolled.vadjustment();
        let visible = should_show_end_footer(
            end,
            has_items,
            adjustment.upper(),
            adjustment.value(),
            adjustment.page_size(),
        );
        if self.footer.is_visible() != visible {
            self.footer.set_visible(visible);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn footer_only_shows_at_end() {
        assert!(!should_show_end_footer(false, true, 1000.0, 800.0, 200.0));
        assert!(!should_show_end_footer(true, false, 1000.0, 800.0, 200.0));
        assert!(!should_show_end_footer(true, true, 1000.0, 100.0, 200.0));
        assert!(should_show_end_footer(true, true, 1000.0, 800.0, 200.0));
        assert!(should_show_end_footer(true, true, 100.0, 0.0, 200.0));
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
        assert_eq!(grid.margin_bottom(), END_FOOTER_RESERVE);
        end.set_end(false, false);
        assert_eq!(grid.margin_bottom(), 0);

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
        assert_eq!(list_view.margin_bottom(), END_FOOTER_RESERVE);
        list_end.set_end(false, false);
        assert_eq!(list_view.margin_bottom(), 0);
    }
}
