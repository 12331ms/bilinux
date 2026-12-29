//! Unread counts share geometry across navigation, chips and session rows.

use gtk4::prelude::*;

use crate::theme;

pub fn new(class: &str) -> gtk4::Label {
    gtk4::Label::builder()
        .css_classes([class])
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .xalign(0.5)
        .can_target(false)
        .visible(false)
        .build()
}

/// Returns whether the displayed count changed.
pub fn update(badge: &gtk4::Label, count: u32) -> bool {
    let text = crate::dyn_alert::badge_text(count).unwrap_or_default();
    if badge.label() == text {
        return false;
    }
    for (class, enabled) in [
        (theme::UNREAD_MULTI, (10..=99).contains(&count)),
        (theme::UNREAD_WIDE, count > 99),
    ] {
        if enabled {
            badge.add_css_class(class);
        } else {
            badge.remove_css_class(class);
        }
    }
    badge.set_label(&text);
    badge.set_visible(count > 0);
    true
}
