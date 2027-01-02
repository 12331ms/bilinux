//! Shared search field and width constraint for page headers and search bars.

use gtk4::prelude::*;
use libadwaita as adw;

pub const MAX_WIDTH: i32 = 520;

pub fn new(placeholder: &str) -> gtk4::SearchEntry {
    let entry = gtk4::SearchEntry::builder()
        .placeholder_text(placeholder)
        .hexpand(true)
        .max_width_chars(80)
        .build();
    style(&entry);
    entry
}

pub fn style(entry: &gtk4::SearchEntry) {
    entry.add_css_class(crate::theme::LIBRARY_SEARCH);
    if let Some(icon) = clear_icon(entry) {
        icon.add_css_class("right");
        icon.set_icon_name(Some(crate::icons::CLOSE));
        icon.set_halign(gtk4::Align::Center);
        icon.set_valign(gtk4::Align::Center);
    }
}

fn clear_icon(entry: &gtk4::SearchEntry) -> Option<gtk4::Image> {
    // SearchEntry has no public clear-icon property. GTK 4.14–4.24 omit
    // the `right` class, but attach a click gesture only to the clear image.
    // Match its type and role rather than a child index or physical position
    // (which also works in RTL). GTK only toggles its visibility on edits;
    // the icon name is set once during construction, not on map/realize.
    std::iter::successors(entry.first_child(), |child| child.next_sibling())
        .filter_map(|child| child.downcast::<gtk4::Image>().ok())
        .find(|image| {
            image.has_css_class("right")
                || image
                    .observe_controllers()
                    .iter::<gtk4::glib::Object>()
                    .any(|controller| controller.is_ok_and(|c| c.is::<gtk4::GestureClick>()))
        })
}

pub fn clamp(entry: &gtk4::SearchEntry) -> adw::Clamp {
    adw::Clamp::builder()
        .maximum_size(MAX_WIDTH)
        .tightening_threshold(MAX_WIDTH)
        .hexpand(true)
        .child(entry)
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    // GDK_BACKEND=x11 xvfb-run -a cargo test -p bilinux search_entry -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn search_entry_clear_icon_survives_edits_and_mapping() {
        gtk4::test_synced(|| {
            adw::init().expect("adw");
            crate::theme::install();
            let entry = new("搜索测试");
            let icon = clear_icon(&entry).expect("native clear image");
            let assert_icon = || {
                assert_eq!(icon.icon_name().as_deref(), Some(crate::icons::CLOSE));
                assert!(icon.has_css_class("right"));
                assert_eq!(icon.halign(), gtk4::Align::Center);
                assert_eq!(icon.valign(), gtk4::Align::Center);
            };
            assert_icon();
            assert!(!icon.is_child_visible());

            entry.set_text("first query");
            assert!(icon.is_child_visible());
            assert_icon();
            entry.set_text("");
            assert!(!icon.is_child_visible());
            assert_icon();
            entry.set_text("second query");
            assert!(icon.is_child_visible());
            assert_icon();

            let win = gtk4::Window::builder()
                .default_width(1280)
                .child(&clamp(&entry))
                .build();
            win.present();
            wait_for(|| icon.is_mapped() && icon.width() == 24 && icon.height() == 24);
            assert!(entry.is_realized());
            assert_icon();
            assert_eq!(icon.width(), 24);
            assert_eq!(icon.height(), 24);
            assert_eq!(entry.width(), 506);

            let assert_bounds = |expected_min_y_gap: f32, check_right_sym: bool| {
                let eb = entry.compute_bounds(&win).expect("entry bounds");
                let ib = icon.compute_bounds(&win).expect("clear icon bounds");
                assert!(
                    (ib.width() - 24.0).abs() <= 0.5 && (ib.height() - 24.0).abs() <= 0.5,
                    "clear icon must stay 24x24, got {}x{}",
                    ib.width(),
                    ib.height()
                );
                let top = ib.y() - eb.y();
                let bottom = (eb.y() + eb.height()) - (ib.y() + ib.height());
                let right = (eb.x() + eb.width()) - (ib.x() + ib.width());
                assert!(
                    top >= expected_min_y_gap && bottom >= expected_min_y_gap && right >= 4.5,
                    "clear icon clearances too tight: top={top} bottom={bottom} right={right}"
                );
                assert!(
                    (top - bottom).abs() <= 1.0 && (!check_right_sym || (top - right).abs() <= 1.0),
                    "clear icon clearances asymmetric: top={top} bottom={bottom} right={right}"
                );
            };
            assert_bounds(4.5, true);

            entry.grab_focus();
            wait_for(|| entry.is_focus() || icon.is_mapped());
            assert_bounds(4.5, true);

            // Exercise GTK's own clear handler, keeping its native interaction.
            let click = icon
                .observe_controllers()
                .iter::<gtk4::glib::Object>()
                .filter_map(Result::ok)
                .find_map(|c| c.downcast::<gtk4::GestureClick>().ok())
                .expect("native clear gesture");
            click.emit_by_name::<()>("released", &[&1_i32, &0_f64, &0_f64]);
            assert!(entry.text().is_empty());
            assert!(!icon.is_child_visible());
            assert_icon();
            entry.set_text("after clearing");
            wait_for(|| icon.is_mapped());
            assert_icon();

            // Taller entry (e.g. text scaling) must keep the clear button a centered 24x24 circle.
            entry.set_height_request(44);
            wait_for(|| entry.height() >= 44 && icon.is_mapped());
            assert_eq!(icon.width(), 24);
            assert_eq!(icon.height(), 24);
            assert_bounds(9.5, false);
            entry.set_height_request(-1);

            win.set_visible(false);
            assert!(!icon.is_mapped());
            win.present();
            wait_for(|| icon.is_mapped());
            assert_icon();
            win.close();
        });
    }

    fn wait_for(condition: impl Fn() -> bool) {
        let context = gtk4::glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while !condition() && std::time::Instant::now() < deadline {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(condition(), "widget state did not settle");
    }
}
