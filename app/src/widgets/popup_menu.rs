//! Custom action menus sharing the feed card's native PopoverMenu geometry.
//! Only the outer body owns padding; sections and scroll children stay flush.

use gtk4::prelude::*;

use crate::theme;

pub fn section() -> gtk4::Box {
    gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(0)
        .vexpand(false)
        .build()
}

pub fn body() -> gtk4::Box {
    let body = section();
    body.add_css_class(theme::MENU_BODY);
    body
}

pub fn popover(body: &impl IsA<gtk4::Widget>) -> gtk4::Popover {
    gtk4::Popover::builder()
        .has_arrow(false)
        .css_classes(["menu", theme::POPUP_MENU])
        .child(body)
        .build()
}

/// The whole row is a hit target; alignment belongs on its child instead.
pub fn button(child: &impl IsA<gtk4::Widget>) -> gtk4::Button {
    gtk4::Button::builder()
        .child(child)
        .halign(gtk4::Align::Fill)
        .hexpand(true)
        .vexpand(false)
        .css_classes(["flat", theme::MENU_ROW])
        .build()
}

/// Keep a 32px avatar equally inset from the leading, top and bottom edges.
pub fn avatar_button(child: &impl IsA<gtk4::Widget>) -> gtk4::Button {
    let row = button(child);
    row.add_css_class(theme::MENU_AVATAR_ROW);
    row
}

pub fn text_button(text: &str) -> gtk4::Button {
    let label = gtk4::Label::builder()
        .label(text)
        .xalign(0.0)
        .hexpand(true)
        .build();
    button(&label)
}

pub fn icon_button(icon: &str, tooltip: &str) -> gtk4::Button {
    let row = gtk4::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .halign(gtk4::Align::Fill)
        .hexpand(true)
        .vexpand(false)
        .css_classes(["flat", theme::MENU_ROW])
        .build();
    row.update_property(&[gtk4::accessible::Property::Label(tooltip)]);
    row
}

pub fn check_row(text: &str) -> gtk4::CheckButton {
    gtk4::CheckButton::builder()
        .label(text)
        .halign(gtk4::Align::Fill)
        .hexpand(true)
        .vexpand(false)
        .css_classes([theme::MENU_ROW])
        .build()
}

pub fn separator() -> gtk4::Separator {
    gtk4::Separator::new(gtk4::Orientation::Horizontal)
}
