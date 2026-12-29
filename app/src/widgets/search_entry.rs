//! Shared search field and width constraint for page headers and search bars.

use libadwaita as adw;

pub const MAX_WIDTH: i32 = 520;

pub fn new(placeholder: &str) -> gtk4::SearchEntry {
    gtk4::SearchEntry::builder()
        .placeholder_text(placeholder)
        .hexpand(true)
        .max_width_chars(80)
        .css_classes([crate::theme::LIBRARY_SEARCH])
        .build()
}

pub fn clamp(entry: &gtk4::SearchEntry) -> adw::Clamp {
    adw::Clamp::builder()
        .maximum_size(MAX_WIDTH)
        .tightening_threshold(MAX_WIDTH)
        .hexpand(true)
        .child(entry)
        .build()
}
