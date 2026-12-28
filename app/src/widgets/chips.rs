//! Segmented chip switch: flat pill `ToggleButton`s joined with
//! `set_group`, used for the later / follow filters and the search / space
//! page mode switches. Chips never take focus.

use gtk4::prelude::*;

/// One chip; join the others with `set_group(Some(&first))`. Handle
/// `toggled` only when the chip became active, so one switch is handled
/// once.
pub fn group_chip(label: &str) -> gtk4::ToggleButton {
    group_chip_with_count(label, None)
}

/// Chip with an optional trailing member count (`4 px` gap, secondary
/// `CHIP_COUNT` style). Falls back to a plain label when `count` is `None`.
pub fn group_chip_with_count(label: &str, count: Option<i64>) -> gtk4::ToggleButton {
    let btn = gtk4::ToggleButton::builder()
        .css_classes(["flat", "pill", crate::theme::CHIP_BTN])
        .valign(gtk4::Align::Center)
        .can_focus(false)
        .focusable(false)
        .build();
    match count {
        Some(n) => {
            let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
            content.append(&gtk4::Label::new(Some(label)));
            let num = gtk4::Label::builder()
                .label(n.max(0).to_string())
                .css_classes([crate::theme::CHIP_COUNT, "dim-label"])
                .build();
            content.append(&num);
            btn.set_child(Some(&content));
        }
        None => btn.set_label(label),
    }
    btn
}
