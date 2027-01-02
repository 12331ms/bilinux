//! A uniform grid is a list of equal-height lines. Share the scrollable,
//! focus, model and recycling machinery, including the one-column case.

use super::virtual_list_view::{HeightMode, VirtualListView};
use crate::feed_model::{FEED_CELL_WIDTH, max_columns_for_grid_width};
use gtk4::{gio, prelude::*};

pub(crate) type VirtualGridView = VirtualListView;

impl VirtualGridView {
    pub(crate) fn new_grid(items: &gio::ListStore, max_columns: u32) -> Self {
        let view = Self::new(items, HeightMode::Uniform, true);
        view.set_grid_columns(max_columns.max(1));
        view.add_css_class("bilinux-feed-grid");
        view
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Columns {
    pub count: usize,
    pub width: i32,
    remainder: i32,
}

impl Columns {
    pub fn new(width: i32, max: u32) -> Self {
        let count = max_columns_for_grid_width(width).min(max).max(1) as i32;
        Self {
            count: count as usize,
            width: width / count,
            remainder: width % count,
        }
    }

    pub fn rect(self, index: usize) -> (i32, i32) {
        let c = (index % self.count) as i32;
        (
            c * self.width + c.min(self.remainder),
            self.width + i32::from(c < self.remainder),
        )
    }

    pub fn widest(self) -> i32 {
        self.width + i32::from(self.remainder > 0)
    }

    pub fn request(max: u32) -> (i32, i32, i32, i32) {
        if max == 0 {
            (0, 0, -1, -1)
        } else {
            (
                FEED_CELL_WIDTH,
                FEED_CELL_WIDTH.saturating_mul(max as i32),
                -1,
                -1,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::settings::tests::settle;
    use std::{cell::Cell, rc::Rc};

    fn check_controls() {
        let model = gio::ListStore::new::<gtk4::StringObject>();
        for i in 0..90 {
            model.append(&gtk4::StringObject::new(&i.to_string()));
        }
        let grid = VirtualGridView::new_grid(&model, 6);
        let actions = Rc::new(Cell::new(0));
        let clicked = actions.clone();
        grid.set_factory(
            move |_| {
                let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
                row.set_height_request(80);
                let button = gtk4::Button::with_label("移除");
                button.set_width_request(90);
                let clicked = clicked.clone();
                button.connect_clicked(move |_| clicked.set(clicked.get() + 1));
                row.append(&button);
                row
            },
            |_, _: &gtk4::StringObject, _| {},
            |_| {},
        );
        let activations = Rc::new(Cell::new(0));
        let events = activations.clone();
        grid.connect_activate(move |_, i| {
            assert_eq!(i, 0);
            events.set(events.get() + 1);
        });
        let menus = Rc::new(Cell::new(0));
        let popup = menus.clone();
        grid.set_menu(move |_: &gtk4::Box| popup.set(popup.get() + 1));
        let scroll = gtk4::ScrolledWindow::builder().child(&grid).build();
        let win = gtk4::Window::builder()
            .decorated(false)
            .default_width(960)
            .default_height(460)
            .child(&scroll)
            .build();
        win.present();
        settle(220);
        let input = |args: &[&str]| {
            assert!(
                std::process::Command::new("xdotool")
                    .args(args)
                    .status()
                    .unwrap()
                    .success()
            );
            settle(80);
        };
        input(&["mousemove", "35", "35", "click", "1"]);
        assert_eq!(actions.get(), 1);
        assert_eq!(activations.get(), 0);
        input(&["mousemove", "180", "35", "click", "1"]);
        input(&["key", "Return"]);
        input(&["key", "space"]);
        assert_eq!(activations.get(), 3);
        for key in ["Menu", "shift+F10"] {
            input(&["key", key]);
        }
        assert_eq!(menus.get(), 2);
        input(&["key", "End"]);
        let adj = scroll.vadjustment();
        assert_eq!(adj.value(), adj.upper() - adj.page_size());
        input(&["key", "Home"]);
        assert_eq!(adj.value(), 0.0);
        win.destroy();
        settle(60);
    }

    #[test]
    #[ignore = "requires isolated Xvfb and xdotool"]
    fn virtual_grid_view_widget_checks() {
        libadwaita::init().unwrap();
        crate::theme::install();
        crate::pages::home::install_css();
        check_controls();
        crate::widgets::virtual_list_view::tests::check(HeightMode::Uniform, true);
    }
}
