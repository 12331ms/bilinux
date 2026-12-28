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
    sync_dropdown_active(drop);
    drop.connect_selected_notify(sync_dropdown_active);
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
    }
}
