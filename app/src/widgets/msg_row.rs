//! Recycled, borderless message row with independently clickable senders.
//! Unread markers belong to immutable list objects; child gestures claim
//! presses without activating the surrounding ListView row.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

use bili_api::{MsgItem, MsgKind};
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::msg_model::{
    action_text, like_more_count, like_names, like_shown_users, like_verb, subject_text,
};
use crate::reply_model::relative_time;
use crate::theme;
use crate::widgets::cover_picture::CoverPicture;
use crate::widgets::like_detail_popover::LikeDetailPopover;

const AVATAR: i32 = 40;
const SUBJECT: i32 = 56;

glib::wrapper! {
    pub struct MsgObject(ObjectSubclass<imp::MsgObjectImp>);
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct MsgObjectImp {
        pub item: OnceCell<(MsgKind, MsgItem, bool)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MsgObjectImp {
        type ParentType = glib::Object;
        type Type = super::MsgObject;
        const NAME: &'static str = "BilinuxMsgObject";
    }

    impl ObjectImpl for MsgObjectImp {}
}

impl MsgObject {
    pub fn new(kind: MsgKind, item: MsgItem) -> Self {
        Self::create(kind, item, false)
    }

    fn create(kind: MsgKind, item: MsgItem, unread: bool) -> Self {
        let this: Self = glib::Object::new();
        this.imp()
            .item
            .set((kind, item, unread))
            .expect("new message object");
        this
    }

    /// Return a distinct object, never mutate a row already in the list.
    pub fn with_unread(&self, unread: bool) -> Self {
        Self::create(self.kind(), self.item().clone(), unread)
    }

    pub fn kind(&self) -> MsgKind {
        self.data().0
    }

    pub fn item(&self) -> &MsgItem {
        &self.data().1
    }

    pub fn unread(&self) -> bool {
        self.data().2
    }

    fn data(&self) -> &(MsgKind, MsgItem, bool) {
        self.imp().item.get().expect("message set in constructor")
    }
}

mod row_imp {
    use super::*;

    pub struct MsgRow {
        pub(super) dot: gtk4::Box,
        pub(super) avatar: adw::Avatar,
        pub(super) avatar_wrap: gtk4::Box,
        pub(super) names: [gtk4::Label; 2],
        pub(super) name_sep: gtk4::Label,
        pub(super) likers_btn: gtk4::Box,
        pub(super) likers_label: gtk4::Label,
        pub(super) action: gtk4::Label,
        pub(super) time: gtk4::Label,
        pub(super) content: gtk4::Label,
        pub(super) cover: CoverPicture,
        pub(super) summary_col: gtk4::Box,
        pub(super) summary_box: gtk4::Box,
        pub(super) summary: gtk4::Label,
        pub(super) owners: RefCell<[(i64, String); 2]>,
        pub(super) card: Cell<Option<(u64, u32)>>,
        pub(super) detail: RefCell<Option<Weak<LikeDetailPopover>>>,
        pub(super) avatar_url: RefCell<Option<String>>,
        pub(super) cover_url: RefCell<Option<String>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MsgRow {
        type ParentType = gtk4::Box;
        type Type = super::MsgRow;
        const NAME: &'static str = "BilinuxMsgRow";

        fn new() -> Self {
            let dot = gtk4::Box::builder()
                .width_request(6)
                .height_request(6)
                .halign(gtk4::Align::Start)
                .valign(gtk4::Align::Start)
                .margin_top(17)
                .margin_start(4)
                .css_classes([theme::MSG_UNREAD_DOT])
                .visible(false)
                .build();
            let avatar = adw::Avatar::new(AVATAR, None, true);
            let avatar_wrap = gtk4::Box::builder()
                .valign(gtk4::Align::Start)
                .margin_end(12)
                .css_classes([theme::MSG_AVATAR])
                .build();
            let names = std::array::from_fn(|_| {
                gtk4::Label::builder()
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .css_classes([theme::MSG_NAME])
                    .build()
            });
            let name_sep = gtk4::Label::builder()
                .label("、")
                .css_classes([theme::MSG_NAME])
                .can_target(false)
                .build();
            let likers_btn = gtk4::Box::builder()
                .spacing(2)
                .margin_start(4)
                .hexpand(false)
                .vexpand(false)
                .halign(gtk4::Align::Start)
                .valign(gtk4::Align::Center)
                .focusable(false)
                .css_classes([theme::MSG_LIKERS_BTN])
                .build();
            let likers_label = gtk4::Label::new(None);
            let action = gtk4::Label::builder()
                .xalign(0.0)
                .hexpand(true)
                .margin_start(6)
                .css_classes(["dim-label"])
                .build();
            let time = gtk4::Label::builder()
                .xalign(0.0)
                .css_classes(["caption", "dim-label"])
                .build();
            let content = gtk4::Label::builder()
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .lines(4)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .css_classes([theme::MSG_CONTENT])
                .build();
            let cover = CoverPicture::new();
            cover.set_fixed_size(SUBJECT, SUBJECT);
            cover.set_radius(10.0);
            cover.set_halign(gtk4::Align::End);
            cover.set_valign(gtk4::Align::Start);
            let summary_col = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .width_request(200)
                .margin_start(16)
                .valign(gtk4::Align::Start)
                .build();
            let summary_box = gtk4::Box::builder()
                .hexpand(true)
                .css_classes([theme::MSG_SUMMARY_TEXT])
                .build();
            let summary = gtk4::Label::builder()
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .lines(3)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .max_width_chars(1)
                .hexpand(true)
                .xalign(0.0)
                .css_classes(["caption", "dim-label"])
                .build();
            Self {
                dot,
                avatar,
                avatar_wrap,
                names,
                name_sep,
                likers_btn,
                likers_label,
                action,
                time,
                content,
                cover,
                summary_col,
                summary_box,
                summary,
                owners: RefCell::new(Default::default()),
                card: Cell::new(None),
                detail: RefCell::new(None),
                avatar_url: RefCell::new(None),
                cover_url: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for MsgRow {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("owner-activated")
                        .param_types([i64::static_type(), String::static_type()])
                        .build(),
                    glib::subclass::Signal::builder("likers-activated")
                        .param_types([u64::static_type(), u32::static_type()])
                        .build(),
                ]
            })
        }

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
            self.avatar_wrap.append(&self.avatar);
            let arrow = gtk4::Image::builder()
                .icon_name(crate::icons::DROP_DOWN)
                .pixel_size(16)
                .css_classes(["dim-label"])
                .build();
            self.likers_btn.append(&self.likers_label);
            self.likers_btn.append(&arrow);
            let head = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
            head.append(&self.names[0]);
            head.append(&self.name_sep);
            head.append(&self.names[1]);
            head.append(&self.likers_btn);
            head.append(&self.action);
            let lines = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .hexpand(true)
                .valign(gtk4::Align::Center)
                .build();
            lines.append(&head);
            lines.append(&self.content);
            lines.append(&self.time);
            self.summary_box.append(&self.summary);
            self.summary_col.append(&self.cover);
            self.summary_col.append(&self.summary_box);
            obj.append(&slot);
            obj.append(&self.avatar_wrap);
            obj.append(&lines);
            obj.append(&self.summary_col);
            obj.hook_owner(self.avatar_wrap.upcast_ref(), 0);
            for (i, name) in self.names.iter().enumerate() {
                obj.hook_owner(name.upcast_ref(), i);
            }
            obj.hook_likers();
        }

        fn dispose(&self) {
            self.obj().unbind();
        }
    }

    impl WidgetImpl for MsgRow {}
    impl BoxImpl for MsgRow {}
}

glib::wrapper! {
    pub struct MsgRow(ObjectSubclass<row_imp::MsgRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl MsgRow {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn connect_owner_activated<F: Fn(i64, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("owner-activated", false, move |values| {
            f(
                values[1].get().expect("mid"),
                values[2].get().expect("name"),
            );
            None
        })
    }

    pub fn connect_likers_activated<F: Fn(u64, u32) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("likers-activated", false, move |values| {
            f(
                values[1].get().expect("card id"),
                values[2].get().expect("total"),
            );
            None
        })
    }

    pub fn likers_anchor(&self) -> &gtk4::Widget {
        self.imp().likers_btn.upcast_ref()
    }

    pub(super) fn set_detail(&self, detail: Option<Weak<LikeDetailPopover>>) {
        *self.imp().detail.borrow_mut() = detail;
    }

    fn hook_owner(&self, widget: &gtk4::Widget, index: usize) {
        widget.set_cursor_from_name(Some("pointer"));
        let click = gtk4::GestureClick::new();
        click.set_button(1);
        let weak = self.downgrade();
        click.connect_pressed(move |gesture, _, _, _| {
            if let Some(row) = weak.upgrade() {
                let valid = {
                    let owners = row.imp().owners.borrow();
                    owners[index].0 > 0 && !owners[index].1.trim().is_empty()
                };
                if valid {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                }
            }
        });
        let weak = self.downgrade();
        click.connect_released(move |_, _, _, _| {
            if let Some(row) = weak.upgrade() {
                row.activate_owner(index);
            }
        });
        widget.add_controller(click);
    }

    fn activate_owner(&self, index: usize) {
        let (mid, name) = self.imp().owners.borrow()[index].clone();
        if mid > 0 && !name.trim().is_empty() {
            self.emit_by_name::<()>("owner-activated", &[&mid, &name]);
        }
    }

    fn hook_likers(&self) {
        self.imp().likers_btn.set_cursor_from_name(Some("pointer"));
        let click = gtk4::GestureClick::new();
        click.set_button(1);
        let weak = self.downgrade();
        click.connect_pressed(move |gesture, _, _, _| {
            if let Some(row) = weak.upgrade()
                && row.imp().card.get().is_some()
            {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                row.imp()
                    .likers_btn
                    .add_css_class(theme::MSG_LIKERS_PRESSED);
            }
        });
        let weak = self.downgrade();
        click.connect_released(move |_, _, _, _| {
            if let Some(row) = weak.upgrade() {
                row.imp()
                    .likers_btn
                    .remove_css_class(theme::MSG_LIKERS_PRESSED);
                row.activate_likers();
            }
        });
        let weak = self.downgrade();
        click.connect_stopped(move |_| {
            if let Some(row) = weak.upgrade() {
                row.imp()
                    .likers_btn
                    .remove_css_class(theme::MSG_LIKERS_PRESSED);
            }
        });
        let weak = self.downgrade();
        click.connect_cancel(move |_, _| {
            if let Some(row) = weak.upgrade() {
                row.imp()
                    .likers_btn
                    .remove_css_class(theme::MSG_LIKERS_PRESSED);
            }
        });
        self.imp().likers_btn.add_controller(click);
    }

    fn activate_likers(&self) {
        if let Some((id, total)) = self.imp().card.get() {
            self.emit_by_name::<()>("likers-activated", &[&id, &total]);
        }
    }

    pub fn bind(&self, obj: &MsgObject, cache: &Rc<CoverCache>) {
        self.unbind();
        let imp = self.imp();
        let item = obj.item();
        let users = if obj.kind() == MsgKind::Like {
            like_shown_users(item)
        } else {
            item.users.first().into_iter().collect()
        };
        for (i, label) in imp.names.iter().enumerate() {
            let user = users.get(i).copied();
            imp.owners.borrow_mut()[i] =
                user.map_or(Default::default(), |u| (u.mid, u.name.clone()));
            super::set_label_if_changed(label, user.map_or("", |u| u.name.as_str()));
            label.set_visible(user.is_some_and(|u| !u.name.trim().is_empty()));
        }
        imp.name_sep
            .set_visible(imp.names.iter().all(|n| n.is_visible()));
        let total = (obj.kind() == MsgKind::Like)
            .then(|| like_more_count(item))
            .flatten();
        imp.card.set(total.map(|n| (item.id, n)));
        imp.likers_btn.set_visible(total.is_some());
        if let Some(n) = total {
            super::set_label_if_changed(&imp.likers_label, &format!("等 {n} 人"));
        }
        super::set_label_if_changed(
            &imp.action,
            &if obj.kind() == MsgKind::Like {
                like_verb(item)
            } else {
                action_text(obj.kind(), item)
            },
        );
        let sender = if obj.kind() == MsgKind::Like {
            like_names(item)
        } else {
            imp.names[0].label().to_string()
        };
        self.update_property(&[gtk4::accessible::Property::Label(&format!(
            "{sender}{}",
            imp.action.label()
        ))]);
        super::set_label_if_changed(&imp.time, &relative_time(item.time, unix_now()));
        super::set_label_if_changed(&imp.content, item.content.trim());
        imp.content
            .set_visible(obj.kind() != MsgKind::Like && !item.content.trim().is_empty());
        imp.dot.set_visible(obj.unread());
        let first = users.first().copied();
        imp.avatar.set_text(first.map(|u| u.name.as_str()));
        if let Some(face) = first.map(|u| u.face.as_str()).filter(|f| !f.is_empty()) {
            let url = crate::cover_cache::avatar_url(face);
            *imp.avatar_url.borrow_mut() = Some(url.clone());
            let alive_weak = self.downgrade();
            let alive_guard = url.clone();
            let weak = self.downgrade();
            let guard = url.clone();
            cache.request_while(
                &url,
                move || {
                    alive_weak.upgrade().is_some_and(|row| {
                        row.imp().avatar_url.borrow().as_deref() == Some(alive_guard.as_str())
                    })
                },
                move |texture| {
                    if let Some(row) = weak.upgrade()
                        && row.imp().avatar_url.borrow().as_deref() == Some(guard.as_str())
                        && let Some(texture) = texture
                    {
                        crate::cover_cache::set_avatar_image(&row.imp().avatar, texture);
                    }
                },
            );
        }
        let image = item.subject.image.as_str();
        let text = subject_text(item);
        imp.cover.set_visible(!image.is_empty());
        imp.summary_box
            .set_visible(image.is_empty() && !text.is_empty());
        imp.summary_col
            .set_visible(!image.is_empty() || !text.is_empty());
        super::set_label_if_changed(&imp.summary, if image.is_empty() { text } else { "" });
        if !image.is_empty() {
            let scale = crate::cover_cache::widget_scale(self);
            let px = if (f64::from(SUBJECT) * scale).ceil() as u32 <= 100 {
                160
            } else {
                240
            };
            let url = bili_api::cover_url(image, px, px);
            *imp.cover_url.borrow_mut() = Some(url.clone());
            let alive_weak = self.downgrade();
            let alive_guard = url.clone();
            let weak = self.downgrade();
            let guard = url.clone();
            cache.request_while(
                &url,
                move || {
                    alive_weak.upgrade().is_some_and(|row| {
                        row.imp().cover_url.borrow().as_deref() == Some(alive_guard.as_str())
                    })
                },
                move |texture| {
                    if let Some(row) = weak.upgrade()
                        && row.imp().cover_url.borrow().as_deref() == Some(guard.as_str())
                        && let Some(texture) = texture
                    {
                        row.imp().cover.set_texture(Some(texture));
                    }
                },
            );
        }
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        let detail = imp
            .detail
            .borrow_mut()
            .take()
            .and_then(|weak| weak.upgrade());
        if let Some(detail) = detail {
            detail.close();
        }
        self.remove_css_class(theme::MSG_ROW_POPOVER_OPEN);
        imp.likers_btn.remove_css_class(theme::MSG_LIKERS_PRESSED);
        *imp.owners.borrow_mut() = Default::default();
        imp.card.set(None);
        *imp.avatar_url.borrow_mut() = None;
        *imp.cover_url.borrow_mut() = None;
        imp.dot.set_visible(false);
        imp.avatar.set_custom_image(None::<&gdk::Texture>);
        imp.cover.set_texture(None);
    }

    #[cfg(test)]
    pub(crate) fn unread_visible(&self) -> bool {
        self.imp().dot.is_visible()
    }

    #[cfg(test)]
    pub(crate) fn activate_sender(&self, index: usize) {
        self.activate_owner(index);
    }
}

impl Default for MsgRow {
    fn default() -> Self {
        Self::new()
    }
}

pub(super) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msg_row_unread_objects_are_immutable() {
        let item = MsgItem {
            id: 1,
            time: 1,
            users: vec![],
            counts: 0,
            item_type: String::new(),
            business: String::new(),
            business_id: 0,
            to_my_reply: false,
            content: String::new(),
            subject: Default::default(),
            open: bili_api::MsgOpen::Unsupported,
        };
        let original = MsgObject::new(MsgKind::Reply, item);
        let marked = original.with_unread(true);
        assert_ne!(original, marked);
        assert!(!original.unread());
        assert!(marked.unread());
        assert_eq!(original.item(), marked.item());
    }
}
