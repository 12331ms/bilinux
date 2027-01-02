//! Recycled, borderless system notification row with rich-text inline links
//! (`ReplyText`) and drag-selection copy. Unread markers belong to immutable
//! [`SysMsgObject`] items.

use std::cell::{OnceCell, RefCell};

use bili_api::SysMsgItem;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib};

use crate::link_open::LinkFn;
use crate::theme;
use crate::widgets::reply_text::ReplyText;

glib::wrapper! {
    pub struct SysMsgObject(ObjectSubclass<imp::SysMsgObjectImp>);
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct SysMsgObjectImp {
        pub item: OnceCell<(SysMsgItem, bool)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SysMsgObjectImp {
        type ParentType = glib::Object;
        type Type = super::SysMsgObject;
        const NAME: &'static str = "BilinuxSysMsgObject";
    }

    impl ObjectImpl for SysMsgObjectImp {}
}

impl SysMsgObject {
    pub fn new(item: SysMsgItem) -> Self {
        Self::create(item, false)
    }

    fn create(item: SysMsgItem, unread: bool) -> Self {
        let this: Self = glib::Object::new();
        this.imp()
            .item
            .set((item, unread))
            .expect("new sys msg object");
        this
    }

    /// Return a distinct object; never mutate a row already in the list.
    pub fn with_unread(&self, unread: bool) -> Self {
        Self::create(self.item().clone(), unread)
    }

    pub fn item(&self) -> &SysMsgItem {
        &self.data().0
    }

    pub fn unread(&self) -> bool {
        self.data().1
    }

    fn data(&self) -> &(SysMsgItem, bool) {
        self.imp().item.get().expect("sys msg set in constructor")
    }
}

mod row_imp {
    use super::*;

    pub struct SysMsgRow {
        pub(super) dot: gtk4::Box,
        pub(super) title: gtk4::Label,
        pub(super) body: ReplyText,
        pub(super) time: gtk4::Label,
        pub(super) popover: gtk4::PopoverMenu,
        pub(super) copy_selection_action: gio::SimpleAction,
        pub(super) copy_body_action: gio::SimpleAction,
        pub(super) full_text: RefCell<String>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SysMsgRow {
        type ParentType = gtk4::Box;
        type Type = super::SysMsgRow;
        const NAME: &'static str = "BilinuxSysMsgRow";

        fn new() -> Self {
            let dot = gtk4::Box::builder()
                .width_request(6)
                .height_request(6)
                .halign(gtk4::Align::Start)
                .valign(gtk4::Align::Start)
                .margin_top(7)
                .margin_start(4)
                .css_classes([theme::MSG_UNREAD_DOT])
                .visible(false)
                .build();
            let title = gtk4::Label::builder()
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .xalign(0.0)
                .css_classes([theme::MSG_SYS_TITLE])
                .build();
            let body = ReplyText::new();
            body.add_css_class(theme::MSG_CONTENT);
            body.set_line_height(Some(22));
            body.set_max_lines(None);
            body.set_cursor_from_name(Some("text"));
            let time = gtk4::Label::builder()
                .xalign(0.0)
                .css_classes(["caption", "dim-label"])
                .build();

            let menu = gio::Menu::new();
            let copy_sel_item =
                gio::MenuItem::new(Some("复制选中"), Some("sys-msg.copy-selection"));
            copy_sel_item.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
            menu.append_item(&copy_sel_item);
            let copy_body_item = gio::MenuItem::new(Some("复制正文"), Some("sys-msg.copy-body"));
            copy_body_item
                .set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
            menu.append_item(&copy_body_item);
            let popover = gtk4::PopoverMenu::from_model(Some(&menu));
            popover.set_has_arrow(false);
            popover.set_halign(gtk4::Align::Start);

            let copy_selection_action = gio::SimpleAction::new("copy-selection", None);
            let copy_body_action = gio::SimpleAction::new("copy-body", None);

            Self {
                dot,
                title,
                body,
                time,
                popover,
                copy_selection_action,
                copy_body_action,
                full_text: RefCell::new(String::new()),
            }
        }
    }

    impl ObjectImpl for SysMsgRow {
        fn constructed(&self) {
            self.parent_constructed();
            theme::install();
            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Horizontal);
            obj.add_css_class(theme::MSG_ROW);

            let slot = gtk4::Box::builder()
                .width_request(20)
                .valign(gtk4::Align::Start)
                .build();
            slot.append(&self.dot);

            let lines = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .hexpand(true)
                .valign(gtk4::Align::Center)
                .build();
            lines.append(&self.title);
            lines.append(&self.body);
            lines.append(&self.time);

            obj.append(&slot);
            obj.append(&lines);

            self.popover.set_parent(obj.upcast_ref::<gtk4::Widget>());

            let group = gio::SimpleActionGroup::new();
            {
                let weak_body = self.body.downgrade();
                self.copy_selection_action.connect_activate(move |_, _| {
                    if let Some(body) = weak_body.upgrade() {
                        body.copy_selection();
                    }
                });
            }
            {
                let weak_row = obj.downgrade();
                self.copy_body_action.connect_activate(move |_, _| {
                    if let Some(row) = weak_row.upgrade() {
                        let text = row.imp().full_text.borrow().clone();
                        if !text.is_empty() {
                            row.clipboard().set_text(&text);
                        }
                    }
                });
            }
            group.add_action(&self.copy_selection_action);
            group.add_action(&self.copy_body_action);
            obj.insert_action_group("sys-msg", Some(&group));

            let right = gtk4::GestureClick::new();
            right.set_button(gdk::BUTTON_SECONDARY);
            {
                let weak_row = obj.downgrade();
                right.connect_pressed(move |gesture, _, x, y| {
                    let Some(row) = weak_row.upgrade() else {
                        gesture.set_state(gtk4::EventSequenceState::Denied);
                        return;
                    };
                    if row.popup_menu(x, y) {
                        gesture.set_state(gtk4::EventSequenceState::Claimed);
                    } else {
                        gesture.set_state(gtk4::EventSequenceState::Denied);
                    }
                });
            }
            obj.add_controller(right);
        }

        fn dispose(&self) {
            self.obj().unbind();
            if self.popover.parent().is_some() {
                self.popover.unparent();
            }
        }
    }

    impl WidgetImpl for SysMsgRow {
        fn unmap(&self) {
            self.popover.popdown();
            self.parent_unmap();
        }
    }
    impl BoxImpl for SysMsgRow {}
}

glib::wrapper! {
    pub struct SysMsgRow(ObjectSubclass<row_imp::SysMsgRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl SysMsgRow {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub(crate) fn popup_menu(&self, x: f64, y: f64) -> bool {
        let imp = self.imp();
        let has_sel = imp.body.has_selection();
        let has_body = !imp.full_text.borrow().is_empty();
        if !has_sel && !has_body {
            return false;
        }
        imp.copy_selection_action.set_enabled(has_sel);
        imp.copy_body_action.set_enabled(has_body);
        imp.popover
            .set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        imp.popover.popup();
        imp.popover.present();
        true
    }

    pub fn bind(&self, obj: &SysMsgObject, on_link: Option<LinkFn>) {
        let imp = self.imp();
        imp.popover.popdown();
        imp.body.clear_selection();
        let item = obj.item();
        let title = item.title.trim();
        super::set_label_if_changed(&imp.title, title);
        imp.title.set_visible(!title.is_empty());

        let has_body = !item.spans.is_empty() || !item.text.trim().is_empty();
        imp.body.set_on_link(on_link);
        imp.body.set_spans(&item.spans, &item.text);
        imp.body.set_visible(has_body);

        let time_at = item.time_at.trim();
        super::set_label_if_changed(&imp.time, time_at);
        imp.time.set_visible(!time_at.is_empty());

        imp.dot.set_visible(obj.unread());
        let copy_text = if !item.text.trim().is_empty() {
            item.text.clone()
        } else {
            title.to_owned()
        };
        *imp.full_text.borrow_mut() = copy_text;

        let accessible = match (title.is_empty(), item.text.trim().is_empty()) {
            (false, false) => format!("{title} {}", item.text.trim()),
            (false, true) => title.to_owned(),
            (true, false) => item.text.trim().to_owned(),
            (true, true) => "系统通知".to_owned(),
        };
        self.update_property(&[gtk4::accessible::Property::Label(&accessible)]);
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        imp.popover.popdown();
        imp.body.set_on_link(None);
        imp.body.clear();
        imp.full_text.borrow_mut().clear();
        imp.dot.set_visible(false);
        super::set_label_if_changed(&imp.title, "");
        super::set_label_if_changed(&imp.time, "");
    }

    #[cfg(test)]
    pub(crate) fn unread_visible(&self) -> bool {
        self.imp().dot.is_visible()
    }

    #[cfg(test)]
    pub(crate) fn title_text(&self) -> String {
        self.imp().title.label().to_string()
    }

    #[cfg(test)]
    pub(crate) fn time_text(&self) -> String {
        self.imp().time.label().to_string()
    }

    #[cfg(test)]
    pub(crate) fn body(&self) -> &ReplyText {
        &self.imp().body
    }
}

impl Default for SysMsgRow {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sys_msg_object_unread_is_immutable() {
        let item = SysMsgItem {
            id: 1,
            cursor: 100,
            title: "系统通知".into(),
            text: "正文".into(),
            spans: vec![],
            time_at: "2026-12-22 10:00:00".into(),
        };
        let original = SysMsgObject::new(item);
        let marked = original.with_unread(true);
        assert_ne!(original, marked);
        assert!(!original.unread());
        assert!(marked.unread());
        assert_eq!(original.item(), marked.item());
    }
}
