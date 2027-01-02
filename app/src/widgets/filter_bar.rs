use gtk4::prelude::*;

use crate::theme;

pub const NARROW_BREAKPOINT: &str = "max-width: 760px";

pub fn is_non_default_selection(selected: u32) -> bool {
    selected != 0 && selected != gtk4::INVALID_LIST_POSITION
}

pub fn sync_dropdown_active(drop: &gtk4::DropDown) {
    if is_non_default_selection(drop.selected()) {
        drop.add_css_class(theme::FILTER_SET);
    } else {
        drop.remove_css_class(theme::FILTER_SET);
    }
}

pub fn style_dropdown(drop: &gtk4::DropDown) {
    drop.add_css_class(theme::FILTER_DROP);
    drop.set_valign(gtk4::Align::Center);
    if let Some(entry) = find_search_entry(drop.upcast_ref()) {
        crate::widgets::search_entry::style(&entry);
    }
    sync_dropdown_active(drop);
    drop.connect_selected_notify(sync_dropdown_active);
}

fn find_search_entry(widget: &gtk4::Widget) -> Option<gtk4::SearchEntry> {
    if let Ok(entry) = widget.clone().downcast::<gtk4::SearchEntry>() {
        return Some(entry);
    }
    let mut child = widget.first_child();
    while let Some(current) = child {
        if let Some(found) = find_search_entry(&current) {
            return Some(found);
        }
        child = current.next_sibling();
    }
    None
}

pub fn chip_scroller(chip_row: &gtk4::Box) -> gtk4::ScrolledWindow {
    gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Never)
        .overlay_scrolling(true)
        .propagate_natural_height(true)
        .propagate_natural_width(false)
        .hexpand(true)
        .child(chip_row)
        .build()
}

pub struct FilterBar {
    root: gtk4::Box,
    start: gtk4::Widget,
    end_scroll: Option<gtk4::ScrolledWindow>,
    narrow: std::cell::Cell<bool>,
}

impl FilterBar {
    pub fn new(start: &impl IsA<gtk4::Widget>, end: Option<&impl IsA<gtk4::Widget>>) -> Self {
        let root = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .css_classes([theme::FILTER_BAR])
            .build();
        let has_end = end.is_some();
        let start = start.clone().upcast::<gtk4::Widget>();
        start.set_hexpand(has_end);
        start.set_halign(if has_end {
            gtk4::Align::Fill
        } else {
            gtk4::Align::Start
        });
        root.append(&start);

        let end_scroll = end.map(|end| {
            let end_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
            end_box.append(end);
            let scroll = gtk4::ScrolledWindow::builder()
                .hscrollbar_policy(gtk4::PolicyType::Automatic)
                .vscrollbar_policy(gtk4::PolicyType::Never)
                .overlay_scrolling(true)
                .propagate_natural_height(true)
                .propagate_natural_width(true)
                .child(&end_box)
                .build();
            root.append(&scroll);
            scroll
        });

        Self {
            root,
            start,
            end_scroll,
            narrow: std::cell::Cell::new(false),
        }
    }

    pub fn widget(&self) -> &gtk4::Box {
        &self.root
    }

    pub fn set_narrow(&self, narrow: bool) {
        if self.narrow.replace(narrow) == narrow {
            return;
        }
        let has_end = self.end_scroll.is_some();
        if narrow {
            self.root.set_orientation(gtk4::Orientation::Vertical);
            self.root.set_spacing(6);
            self.root.add_css_class(theme::FILTER_BAR_NARROW);
            self.start.set_hexpand(false);
            self.start.set_halign(if has_end {
                gtk4::Align::Fill
            } else {
                gtk4::Align::Start
            });
            if let Some(end) = &self.end_scroll {
                end.set_hexpand(true);
            }
        } else {
            self.root.set_orientation(gtk4::Orientation::Horizontal);
            self.root.set_spacing(8);
            self.root.remove_css_class(theme::FILTER_BAR_NARROW);
            self.start.set_hexpand(has_end);
            self.start.set_halign(if has_end {
                gtk4::Align::Fill
            } else {
                gtk4::Align::Start
            });
            if let Some(end) = &self.end_scroll {
                end.set_hexpand(false);
            }
        }
    }

    pub fn set_end_visible(&self, visible: bool) {
        if let Some(end) = &self.end_scroll {
            end.set_visible(visible);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_default_selection_ignores_invalid() {
        assert!(!is_non_default_selection(0));
        assert!(is_non_default_selection(1));
        assert!(!is_non_default_selection(gtk4::INVALID_LIST_POSITION));
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn filter_bar_widget_checks() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();

        let start = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        let drop = gtk4::DropDown::from_strings(&["全部", "动画"]);
        drop.add_css_class(crate::theme::WEEKLY_DROP);
        style_dropdown(&drop);
        let bar = FilterBar::new(&start, Some(&drop));
        assert!(bar.widget().has_css_class(crate::theme::FILTER_BAR));
        assert_eq!(bar.widget().orientation(), gtk4::Orientation::Horizontal);
        bar.set_narrow(true);
        assert_eq!(bar.widget().orientation(), gtk4::Orientation::Vertical);
        assert!(bar.widget().has_css_class(crate::theme::FILTER_BAR_NARROW));
        bar.set_end_visible(false);
        assert!(!drop.is_visible());
        bar.set_end_visible(true);
        assert!(drop.is_visible());
        drop.set_selected(1);
        assert!(drop.has_css_class(crate::theme::FILTER_DROP));
        assert!(drop.has_css_class(crate::theme::FILTER_SET));
        assert!(
            drop.has_css_class(crate::theme::WEEKLY_DROP),
            "sync_dropdown_active must preserve unrelated classes"
        );
        drop.set_selected(0);
        assert!(!drop.has_css_class(crate::theme::FILTER_SET));
        assert!(drop.has_css_class(crate::theme::WEEKLY_DROP));

        // Searchable DropDown styles its internal SearchEntry clear button.
        let search_drop = gtk4::DropDown::builder()
            .model(&gtk4::StringList::new(&["alpha", "beta", "gamma"]))
            .enable_search(true)
            .build();
        style_dropdown(&search_drop);
        let search_entry =
            find_search_entry(search_drop.upcast_ref()).expect("DropDown internal SearchEntry");
        assert!(search_entry.has_css_class(crate::theme::LIBRARY_SEARCH));
        search_entry.set_text("al");
        let clear_icon = std::iter::successors(search_entry.first_child(), |c| c.next_sibling())
            .filter_map(|c| c.downcast::<gtk4::Image>().ok())
            .find(|img| img.has_css_class("right"))
            .expect("DropDown SearchEntry clear image");
        assert_eq!(clear_icon.icon_name().as_deref(), Some(crate::icons::CLOSE));
        assert_eq!(clear_icon.valign(), gtk4::Align::Center);

        fn find_popover(widget: &gtk4::Widget) -> Option<gtk4::Popover> {
            if let Ok(pop) = widget.clone().downcast::<gtk4::Popover>() {
                return Some(pop);
            }
            let mut child = widget.first_child();
            while let Some(current) = child {
                if let Some(found) = find_popover(&current) {
                    return Some(found);
                }
                child = current.next_sibling();
            }
            None
        }

        let pop = find_popover(search_drop.upcast_ref()).expect("DropDown popover");
        let win = gtk4::Window::builder().child(&search_drop).build();
        win.present();
        let ctx = gtk4::glib::MainContext::default();
        let wait_for = |cond: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while !cond() && std::time::Instant::now() < deadline {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(cond(), "DropDown popover state did not settle");
        };
        wait_for(&|| search_drop.is_mapped());
        pop.popup();
        wait_for(&|| {
            clear_icon.is_mapped() && clear_icon.width() == 24 && clear_icon.height() == 24
        });
        assert_eq!(clear_icon.width(), 24);
        assert_eq!(clear_icon.height(), 24);
        let eb = search_entry
            .compute_bounds(&pop)
            .expect("DropDown SearchEntry bounds");
        let ib = clear_icon
            .compute_bounds(&pop)
            .expect("DropDown clear icon bounds");
        let top = ib.y() - eb.y();
        let bottom = (eb.y() + eb.height()) - (ib.y() + ib.height());
        let right = (eb.x() + eb.width()) - (ib.x() + ib.width());
        assert!(
            top >= 4.5 && bottom >= 4.5 && right >= 4.5,
            "DropDown clear icon clearances too tight: top={top} bottom={bottom} right={right}"
        );
        pop.popdown();
        win.close();
    }
}
