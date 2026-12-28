//! Event-driven More popover; choices are snapshots, owners are weak.

use crate::chapters_menu::{ChapterSlot, ChaptersMenu, clear_chapter_slots};
use crate::controls::Controls;
use crate::danmaku_send::DanmakuSender;
use crate::quality_menu::{QualityMenu, option_row};
use gtk4::{glib, prelude::*};
use std::cell::RefCell;
use std::rc::{Rc, Weak};

pub(crate) enum MoreEntry {
    Choice(Weak<QualityMenu>),
    Style(Weak<DanmakuSender>),
    Fit(glib::WeakRef<gtk4::ToggleButton>),
    Chapters(Weak<ChaptersMenu>),
}

pub(crate) struct MoreMenu {
    pub button: gtk4::MenuButton,
    popover: gtk4::Popover,
    stack: gtk4::Stack,
    controls: Weak<Controls>,
    borrowed_style: RefCell<Option<Weak<DanmakuSender>>>,
    chapter_slots: RefCell<Vec<ChapterSlot>>,
}

/// Gate only the internal toggle, not the popover's focusable descendants.
pub(crate) fn gate_menu_button(button: &gtk4::MenuButton) {
    let mut child = button.first_child();
    while let Some(w) = child {
        if !w.is::<gtk4::Popover>() {
            w.set_focusable(false);
            w.set_focus_on_click(false);
        }
        child = w.next_sibling();
    }
}

pub(crate) fn icon_button(icon: &str, tooltip: &str) -> gtk4::Button {
    gtk4::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .width_request(32)
        .height_request(32)
        .can_focus(false)
        .focusable(false)
        .focus_on_click(false)
        .css_classes(["bilinux-osd-icon"])
        .build()
}

pub(crate) fn icon_menu_button(
    icon: &str,
    tooltip: &str,
    popover: &gtk4::Popover,
) -> gtk4::MenuButton {
    let button = gtk4::MenuButton::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .width_request(32)
        .height_request(32)
        .focusable(false)
        .has_frame(false)
        .direction(gtk4::ArrowType::Up)
        .popover(popover)
        .css_classes(["bilinux-osd-icon"])
        .build();
    gate_menu_button(&button);
    button
}

impl MoreMenu {
    pub fn new(controls: &Rc<Controls>) -> Rc<Self> {
        // Focusable container (buttons stay non-focusable) avoids GTK 4.24
        // `gtk_popover_show` calling `gtk_widget_is_ancestor(NULL, popover)`.
        let stack = gtk4::Stack::builder()
            .hhomogeneous(false)
            .vhomogeneous(false)
            .focusable(true)
            .transition_type(gtk4::StackTransitionType::SlideLeftRight)
            .transition_duration(200)
            .build();
        let popover = gtk4::Popover::builder()
            .child(&stack)
            .focusable(false)
            .has_arrow(false)
            .width_request(200)
            .autohide(true)
            .css_classes(["bilinux-osd-popover"])
            .build();
        popover.set_offset(0, -6);
        popover.connect_unmap(crate::controls::release_popover_focus);
        let button = icon_menu_button(crate::icons::MORE_VERT, "更多", &popover);
        button.set_visible(false);
        let this = Rc::new(Self {
            button,
            popover: popover.clone(),
            stack,
            controls: Rc::downgrade(controls),
            borrowed_style: RefCell::new(None),
            chapter_slots: RefCell::new(Vec::new()),
        });
        let weak = Rc::downgrade(&this);
        this.stack.connect_transition_running_notify(move |stack| {
            if !stack.is_transition_running()
                && stack.visible_child_name().as_deref() == Some("main")
                && let Some(this) = weak.upgrade()
            {
                this.cleanup_detail();
            }
        });
        let weak = Rc::downgrade(&this);
        popover.connect_show(move |_| {
            if let Some(this) = weak.upgrade() {
                this.populate();
                this.button.add_css_class("bilinux-osd-open");
                if let Some(controls) = this.controls.upgrade() {
                    controls.hold_osd(true);
                }
            }
        });
        let weak = Rc::downgrade(&this);
        popover.connect_closed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.stack
                    .set_visible_child_full("main", gtk4::StackTransitionType::None);
                this.cleanup_detail();
                this.button.remove_css_class("bilinux-osd-open");
                if let Some(controls) = this.controls.upgrade() {
                    controls.hold_osd(false);
                }
            }
        });
        this
    }

    fn populate(self: &Rc<Self>) {
        self.cleanup_detail();
        while let Some(child) = self.stack.first_child() {
            self.stack.remove(&child);
        }
        let main = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        self.stack.add_named(&main, Some("main"));
        let Some(controls) = self.controls.upgrade() else {
            return;
        };
        for entry in controls.more_entries() {
            let (title, value, sensitive, tooltip) = match &entry {
                MoreEntry::Choice(menu) => {
                    let Some(menu) = menu.upgrade() else { continue };
                    let s = menu.snapshot();
                    (s.title, s.value, s.sensitive, s.tooltip)
                }
                MoreEntry::Style(sender) => {
                    let Some(sender) = sender.upgrade() else {
                        continue;
                    };
                    (
                        "弹幕样式".into(),
                        sender.style_text(),
                        sender.can_send(),
                        None,
                    )
                }
                MoreEntry::Chapters(menu) => {
                    let Some(menu) = menu.upgrade() else {
                        continue;
                    };
                    (
                        "视频章节".into(),
                        menu.summary_text(),
                        menu.has_chapters(),
                        None,
                    )
                }
                MoreEntry::Fit(fit) => {
                    let Some(fit) = fit.upgrade() else { continue };
                    let row = nav_row("贴紧视频", "", false);
                    let check = gtk4::Image::builder()
                        .pixel_size(16)
                        .width_request(16)
                        .build();
                    if fit.is_active() {
                        check.set_icon_name(Some(crate::icons::CHECK));
                    }
                    row.child()
                        .and_downcast::<gtk4::Box>()
                        .expect("row box")
                        .append(&check);
                    let weak_fit = fit.downgrade();
                    let weak_check = check.downgrade();
                    row.connect_clicked(move |_| {
                        if let Some(fit) = weak_fit.upgrade() {
                            fit.set_active(!fit.is_active());
                            if let Some(check) = weak_check.upgrade() {
                                check.set_icon_name(fit.is_active().then_some(crate::icons::CHECK));
                            }
                        }
                    });
                    main.append(&row);
                    continue;
                }
            };
            let row = nav_row(&title, &value, true);
            row.set_sensitive(sensitive);
            if !sensitive {
                row.add_css_class("bilinux-osd-item-dis");
                row.set_tooltip_text(tooltip.as_deref());
            }
            let weak = Rc::downgrade(self);
            row.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.open_page(&entry);
                }
            });
            main.append(&row);
        }
        self.stack
            .set_visible_child_full("main", gtk4::StackTransitionType::None);
    }

    fn open_page(self: &Rc<Self>, entry: &MoreEntry) {
        self.cleanup_detail();
        let title = match entry {
            MoreEntry::Choice(menu) => {
                let Some(owner) = menu.upgrade() else { return };
                owner.snapshot().title
            }
            MoreEntry::Style(sender) => {
                if sender.upgrade().is_none() {
                    return;
                }
                "弹幕样式".into()
            }
            MoreEntry::Chapters(menu) => {
                if menu.upgrade().is_none() {
                    return;
                }
                "视频章节".into()
            }
            MoreEntry::Fit(_) => return,
        };
        let page = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let (header, back) = subpage_header(&title);
        let weak = Rc::downgrade(self);
        back.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.stack.set_visible_child_name("main");
                if !this.stack.is_transition_running() {
                    this.cleanup_detail();
                }
            }
        });
        page.append(&header);
        let sep = gtk4::Separator::new(gtk4::Orientation::Horizontal);
        sep.add_css_class("bilinux-osd-hsep");
        page.append(&sep);
        match entry {
            MoreEntry::Choice(menu) => {
                let Some(owner) = menu.upgrade() else { return };
                let s = owner.snapshot();
                for option in s.options {
                    let (row, _) = option_row(&option, s.selected);
                    let menu = menu.clone();
                    let weak = Rc::downgrade(self);
                    row.connect_clicked(move |_| {
                        if let Some(menu) = menu.upgrade()
                            && menu.select(option.id)
                            && let Some(this) = weak.upgrade()
                        {
                            this.popdown();
                        }
                    });
                    page.append(&row);
                }
            }
            MoreEntry::Style(sender) => {
                let Some(owner) = sender.upgrade() else {
                    return;
                };
                self.popover.add_css_class("bilinux-dm-style-popover");
                page.append(&owner.borrow_style_content());
                *self.borrowed_style.borrow_mut() = Some(sender.clone());
            }
            MoreEntry::Chapters(menu) => {
                let Some(owner) = menu.upgrade() else {
                    return;
                };
                self.popover.add_css_class("bilinux-osd-chapters-popover");
                let list = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
                let scroll = gtk4::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk4::PolicyType::Never)
                    .vscrollbar_policy(gtk4::PolicyType::Automatic)
                    .propagate_natural_height(true)
                    .max_content_height(340)
                    .width_request(300)
                    .child(&list)
                    .build();
                let weak_self = Rc::downgrade(self);
                let weak_menu = Rc::downgrade(&owner);
                let on_picked: Rc<dyn Fn(f64)> = Rc::new(move |from_s| {
                    if let Some(this) = weak_self.upgrade() {
                        this.popdown();
                    }
                    if let Some(menu) = weak_menu.upgrade() {
                        menu.seek_to(from_s);
                    }
                });
                let mut slots = self.chapter_slots.borrow_mut();
                owner.populate_into(&list, on_picked, &mut slots);
                drop(slots);
                page.append(&scroll);
            }
            MoreEntry::Fit(_) => return,
        }
        self.stack.add_named(&page, Some("detail"));
        self.stack.set_visible_child_name("detail");
    }

    fn cleanup_detail(&self) {
        self.restore_style();
        if let Some(old) = self.stack.child_by_name("detail") {
            self.stack.remove(&old);
        }
    }

    fn restore_style(&self) {
        self.popover.remove_css_class("bilinux-dm-style-popover");
        self.popover
            .remove_css_class("bilinux-osd-chapters-popover");
        clear_chapter_slots(&mut self.chapter_slots.borrow_mut());
        let borrowed = self.borrowed_style.borrow_mut().take();
        if let Some(sender) = borrowed.and_then(|s| s.upgrade()) {
            sender.restore_style_content();
        }
    }

    pub fn popdown(&self) {
        self.popover.popdown();
    }
    pub fn is_open(&self) -> bool {
        self.popover.is_visible()
    }
    pub fn teardown(&self) {
        self.popdown();
        self.cleanup_detail();
        self.button.set_popover(None::<&gtk4::Popover>);
        self.popover.set_child(None::<&gtk4::Widget>);
    }

    #[cfg(test)]
    pub(crate) fn test_open_style(self: &Rc<Self>, sender: &Rc<DanmakuSender>) {
        self.button.popup();
        self.open_page(&MoreEntry::Style(Rc::downgrade(sender)));
        assert_eq!(
            self.stack.transition_type(),
            gtk4::StackTransitionType::SlideLeftRight
        );
        assert_eq!(self.stack.transition_duration(), 200);
        assert_eq!(self.stack.visible_child_name().as_deref(), Some("detail"));
    }

    #[cfg(test)]
    pub(crate) fn test_is_main(&self) -> bool {
        self.stack.visible_child_name().as_deref() == Some("main")
    }

    #[cfg(test)]
    pub(crate) fn test_main_row_state(&self, title: &str) -> Option<(bool, Option<String>)> {
        let main = self.stack.child_by_name("main")?;
        let mut child = main.first_child();
        while let Some(w) = child {
            if let Some(btn) = w.downcast_ref::<gtk4::Button>()
                && let Some(row_box) = btn.child().and_downcast::<gtk4::Box>()
                && let Some(label) = row_box.first_child().and_downcast::<gtk4::Label>()
                && label.label().as_str() == title
            {
                return Some((
                    btn.is_sensitive(),
                    btn.tooltip_text().map(|s| s.to_string()),
                ));
            }
            child = w.next_sibling();
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn test_choice_page(self: &Rc<Self>, menu: &Rc<QualityMenu>) {
        self.button.popup();
        self.open_page(&MoreEntry::Choice(Rc::downgrade(menu)));
        let page = self
            .stack
            .child_by_name("detail")
            .and_downcast::<gtk4::Box>()
            .expect("detail");
        let snap = menu.snapshot();
        let header = page
            .first_child()
            .and_downcast::<gtk4::Box>()
            .expect("header");
        let header_title = header
            .first_child()
            .expect("back")
            .next_sibling()
            .and_downcast::<gtk4::Label>()
            .expect("title");
        assert_eq!(header_title.label().as_str(), snap.title);
        let sep = header.next_sibling().expect("separator");
        assert!(sep.is::<gtk4::Separator>());
        let mut child = sep.next_sibling();
        for option in snap.options {
            let row = child
                .clone()
                .and_downcast::<gtk4::ToggleButton>()
                .expect("option row");
            assert_eq!(row.is_sensitive(), option.disabled_reason.is_none());
            let check = row
                .child()
                .and_downcast::<gtk4::Box>()
                .expect("row")
                .last_child()
                .and_downcast::<gtk4::Image>()
                .expect("check slot");
            assert_eq!(check.width_request(), 16);
            assert_eq!(
                check.icon_name().as_deref(),
                (menu.snapshot().selected == Some(option.id)).then_some(crate::icons::CHECK)
            );
            if option.disabled_reason.is_some() {
                row.emit_clicked();
                assert!(self.is_open(), "disabled row does not select or close");
            }
            child = row.next_sibling();
        }
        self.popdown();
        assert!(self.test_is_main());
    }
}

fn subpage_header(title: &str) -> (gtk4::Box, gtk4::Button) {
    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    let back = icon_button(crate::icons::CHEVRON_LEFT, "返回");
    let label = gtk4::Label::builder()
        .label(title)
        .hexpand(true)
        .focusable(false)
        .css_classes(["bilinux-osd-subpage-title"])
        .build();
    let spacer = gtk4::Box::builder()
        .width_request(32)
        .height_request(32)
        .focusable(false)
        .build();
    header.append(&back);
    header.append(&label);
    header.append(&spacer);
    (header, back)
}

fn nav_row(title: &str, value: &str, arrow: bool) -> gtk4::Button {
    let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    content.append(
        &gtk4::Label::builder()
            .label(title)
            .xalign(0.0)
            .hexpand(true)
            .build(),
    );
    if !value.is_empty() {
        content.append(
            &gtk4::Label::builder()
                .label(value)
                .css_classes(["bilinux-osd-dim"])
                .build(),
        );
    }
    if arrow {
        content.append(&gtk4::Image::from_icon_name(crate::icons::CHEVRON_RIGHT));
    }
    gtk4::Button::builder()
        .child(&content)
        .height_request(36)
        .can_focus(false)
        .focusable(false)
        .focus_on_click(false)
        .css_classes(["bilinux-osd-item"])
        .build()
}
