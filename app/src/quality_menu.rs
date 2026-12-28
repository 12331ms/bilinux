//! Display-only OSD choices shared by the bar and the More stack.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuOption {
    pub id: u32,
    pub label: String,
    pub disabled_reason: Option<String>,
}

impl MenuOption {
    pub fn enabled(id: u32, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            disabled_reason: None,
        }
    }
}

/// An owned, read-only projection: no widget or callback ownership escapes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSnapshot {
    pub title: String,
    pub value: String,
    pub options: Vec<MenuOption>,
    pub selected: Option<u32>,
    pub sensitive: bool,
    pub tooltip: Option<String>,
}

pub struct QualityMenu {
    pub button: gtk4::MenuButton,
    popover: gtk4::Popover,
    list: gtk4::Box,
    rows: RefCell<Vec<(MenuOption, gtk4::ToggleButton, gtk4::Image)>>,
    title: String,
    selected: Cell<Option<u32>>,
    syncing: Cell<bool>,
    collapsed: Cell<bool>,
    on_select: Rc<dyn Fn(u32)>,
    button_text: RefCell<Option<ButtonText>>,
    value_text: RefCell<Option<ButtonText>>,
}

type ButtonText = Box<dyn Fn(u32, &str) -> String>;

/// Shared row geometry, including an empty check slot and an insensitive reason.
pub(crate) fn option_row(
    option: &MenuOption,
    selected: Option<u32>,
) -> (gtk4::ToggleButton, gtk4::Image) {
    let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    content.append(
        &gtk4::Label::builder()
            .label(&option.label)
            .hexpand(true)
            .xalign(0.0)
            .build(),
    );
    if let Some(reason) = &option.disabled_reason {
        content.append(
            &gtk4::Label::builder()
                .label(reason)
                .css_classes(["bilinux-osd-reason"])
                .build(),
        );
    }
    let check = gtk4::Image::builder()
        .pixel_size(16)
        .width_request(16)
        .build();
    if selected == Some(option.id) {
        check.set_icon_name(Some(crate::icons::CHECK));
    }
    content.append(&check);
    let row = gtk4::ToggleButton::builder()
        .child(&content)
        .height_request(36)
        .focusable(false)
        .can_focus(false)
        .focus_on_click(false)
        .css_classes(["bilinux-osd-item"])
        .build();
    row.set_active(selected == Some(option.id));
    if option.disabled_reason.is_some() {
        row.add_css_class("bilinux-osd-item-dis");
        row.set_sensitive(false);
    }
    (row, check)
}

/// Gate selection independently of GTK sensitivity (also used by More).
fn selectable(options: &[MenuOption], id: u32) -> bool {
    options
        .iter()
        .any(|o| o.id == id && o.disabled_reason.is_none())
}

impl QualityMenu {
    pub fn new(
        title: &str,
        options: Vec<MenuOption>,
        selected: Option<u32>,
        on_select: Rc<dyn Fn(u32)>,
        on_hold: impl Fn(bool) + 'static,
    ) -> Rc<Self> {
        let list = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let host = crate::controls::popover_focus_host(&list);
        let popover = gtk4::Popover::builder()
            .child(&host)
            .focusable(false)
            .autohide(true)
            .has_arrow(false)
            .width_request(200)
            .css_classes(["bilinux-osd-popover"])
            .build();
        popover.set_offset(0, -6);
        popover.connect_unmap(crate::controls::release_popover_focus);
        // Do not disable can-focus on the MenuButton: the popover focus host
        // is a descendant; `gate_menu_button` keeps the toggle non-focusable.
        let button = gtk4::MenuButton::builder()
            .label(title)
            .direction(gtk4::ArrowType::Up)
            .focusable(false)
            .has_frame(false)
            .popover(&popover)
            .css_classes(["bilinux-osd-val"])
            .build();
        crate::osd_more::gate_menu_button(&button);
        let this = Rc::new(Self {
            button,
            popover: popover.clone(),
            list,
            rows: RefCell::new(Vec::new()),
            title: title.to_owned(),
            selected: Cell::new(None),
            syncing: Cell::new(false),
            collapsed: Cell::new(false),
            on_select,
            button_text: RefCell::new(None),
            value_text: RefCell::new(None),
        });
        this.set_options(options, selected);
        let on_hold: Rc<dyn Fn(bool)> = Rc::new(on_hold);
        {
            let weak = Rc::downgrade(&this);
            let hold = Rc::clone(&on_hold);
            popover.connect_show(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.button.add_css_class("bilinux-osd-open");
                    hold(true);
                }
            });
        }
        let weak = Rc::downgrade(&this);
        popover.connect_closed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.button.remove_css_class("bilinux-osd-open");
                on_hold(false);
            }
        });
        this
    }

    pub fn set_options(self: &Rc<Self>, options: Vec<MenuOption>, selected: Option<u32>) {
        if self
            .rows
            .borrow()
            .iter()
            .map(|(o, _, _)| o)
            .eq(options.iter())
        {
            self.set_selected(selected);
            return;
        }
        for (_, row, _) in self.rows.borrow_mut().drain(..) {
            self.list.remove(&row);
        }
        let mut first: Option<gtk4::ToggleButton> = None;
        let mut rows = Vec::with_capacity(options.len());
        for option in options {
            let (row, check) = option_row(&option, selected);
            if option.disabled_reason.is_none() {
                if let Some(first) = &first {
                    row.set_group(Some(first));
                } else {
                    first = Some(row.clone());
                }
                let weak = Rc::downgrade(self);
                let id = option.id;
                row.connect_toggled(move |row| {
                    if let Some(this) = weak.upgrade()
                        && !this.syncing.get()
                        && row.is_active()
                    {
                        this.select(id);
                    }
                });
            }
            self.list.append(&row);
            rows.push((option, row, check));
        }
        *self.rows.borrow_mut() = rows;
        self.set_collapsed(self.collapsed.get());
        self.set_selected(selected);
    }

    pub fn set_selected(&self, id: Option<u32>) {
        self.syncing.set(true);
        for (option, row, check) in self.rows.borrow().iter() {
            let active = Some(option.id) == id;
            if row.is_active() != active {
                row.set_active(active);
            }
            let icon = active.then_some(crate::icons::CHECK);
            if check.icon_name().as_deref() != icon {
                check.set_icon_name(icon);
            }
        }
        self.syncing.set(false);
        self.apply_selected(id);
    }

    fn apply_selected(&self, id: Option<u32>) {
        self.selected.set(id);
        let label = self
            .rows
            .borrow()
            .iter()
            .find(|(o, _, _)| Some(o.id) == id)
            .map(|(o, _, _)| match self.button_text.borrow().as_ref() {
                Some(f) => f(o.id, &o.label),
                None => o.label.clone(),
            })
            .unwrap_or_else(|| self.title.clone());
        if self.button.label().as_deref() != Some(label.as_str()) {
            self.button.set_label(&label);
        }
    }

    /// Both popovers enter here; disabled rows never invoke a business callback.
    pub fn select(&self, id: u32) -> bool {
        let snapshot = self.snapshot();
        if !snapshot.sensitive || !selectable(&snapshot.options, id) {
            return false;
        }
        self.popdown();
        if self.selected.get() != Some(id) {
            self.set_selected(Some(id));
            (self.on_select)(id);
        }
        true
    }

    pub fn snapshot(&self) -> MenuSnapshot {
        let selected = self.selected.get();
        let rows = self.rows.borrow();
        let value = rows
            .iter()
            .find(|(o, _, _)| Some(o.id) == selected)
            .map(|(o, _, _)| match self.value_text.borrow().as_ref() {
                Some(f) => f(o.id, &o.label),
                None => o.label.clone(),
            })
            .unwrap_or_else(|| {
                self.button
                    .label()
                    .map(|s| s.to_string())
                    .unwrap_or_default()
            });
        MenuSnapshot {
            title: self.title.clone(),
            value,
            options: rows.iter().map(|(o, _, _)| o.clone()).collect(),
            selected,
            sensitive: self.button.is_sensitive(),
            tooltip: self.button.tooltip_text().map(|s| s.to_string()),
        }
    }

    pub fn set_collapsed(&self, collapsed: bool) {
        self.collapsed.set(collapsed);
        if collapsed {
            self.popdown();
        }
        let visible = !collapsed && !self.rows.borrow().is_empty();
        if self.button.get_visible() != visible {
            self.button.set_visible(visible);
        }
    }

    pub fn set_button_text(&self, f: impl Fn(u32, &str) -> String + 'static) {
        *self.button_text.borrow_mut() = Some(Box::new(f));
        self.apply_selected(self.selected.get());
    }

    /// Formats the right-hand value shown on a More menu row without altering
    /// the subpage's full option labels.
    pub fn set_value_text(&self, f: impl Fn(u32, &str) -> String + 'static) {
        *self.value_text.borrow_mut() = Some(Box::new(f));
    }

    pub fn popdown(&self) {
        self.popover.popdown();
    }
    pub fn is_open(&self) -> bool {
        self.popover.is_visible()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osd_selection_excludes_disabled_and_unknown_ids() {
        let options = vec![
            MenuOption::enabled(32, "480P"),
            MenuOption {
                id: 120,
                label: "4K".into(),
                disabled_reason: Some("需要大会员".into()),
            },
        ];
        assert!(selectable(&options, 32));
        assert!(!selectable(&options, 120));
        assert!(!selectable(&options, 80));
    }

    #[test]
    #[ignore = "needs Xvfb + GDK_BACKEND=x11"]
    fn osd_menu_widget_checks() {
        gtk4::test_synced(|| {
            gtk4::init().expect("display");
            let picked = Rc::new(Cell::new(0));
            let count = Rc::clone(&picked);
            let holds = Rc::new(Cell::new(0i32));
            let held = Rc::clone(&holds);
            let menu = QualityMenu::new(
                "画质",
                vec![
                    MenuOption::enabled(32, "480P"),
                    MenuOption {
                        id: 120,
                        label: "4K".into(),
                        disabled_reason: Some("需要大会员".into()),
                    },
                ],
                Some(32),
                Rc::new(move |_| count.set(count.get() + 1)),
                move |hold| held.set(held.get() + if hold { 1 } else { -1 }),
            );
            let window = gtk4::Window::builder().child(&menu.button).build();
            crate::app_window::reset_stale_focus_chain(&window);
            window.present();
            while gtk4::glib::MainContext::default().iteration(false) {}
            assert_eq!(menu.button.direction(), gtk4::ArrowType::Up);
            assert!(!menu.popover.has_arrow());
            let rows = menu.rows.borrow();
            assert_eq!(rows[0].2.icon_name().as_deref(), Some(crate::icons::CHECK));
            assert!(!rows[1].1.is_sensitive());
            assert!(rows[1].1.has_css_class("bilinux-osd-item-dis"));
            assert!(rows[1].2.icon_name().is_none());
            drop(rows);
            assert!(!menu.select(120));
            assert_eq!(picked.get(), 0);
            menu.button.popup();
            while gtk4::glib::MainContext::default().iteration(false) {}
            assert!(menu.button.has_css_class("bilinux-osd-open"));
            assert_eq!(holds.get(), 1);
            menu.popdown();
            while gtk4::glib::MainContext::default().iteration(false) {}
            assert!(!menu.button.has_css_class("bilinux-osd-open"));
            assert_eq!(holds.get(), 0);
            window.destroy();
        });
    }
}
