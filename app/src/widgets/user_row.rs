//! Shared 72 px cardless user row for the followings and fans lists:
//! 48 px avatar, vertically centered text column (name + optional special
//! follow star, optional signature, optional custom group line), and an
//! optional trailing 32×32 `icons::MORE_VERT` menu (`设置分组…` / `取关`).

use std::cell::RefCell;
use std::rc::Rc;

use gtk4::gdk;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::theme;

const AVATAR_SIZE: i32 = 48;

mod imp {
    use super::*;

    pub struct UserRow {
        pub(super) avatar: adw::Avatar,
        pub(super) name: gtk4::Label,
        pub(super) star: gtk4::Image,
        pub(super) sign: gtk4::Label,
        pub(super) groups_row: gtk4::Box,
        pub(super) groups: gtk4::Label,
        pub(super) more: gtk4::MenuButton,
        pub(super) bound_mid: std::cell::Cell<Option<i64>>,
        pub(super) request_url: RefCell<Option<String>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for UserRow {
        type ParentType = gtk4::Box;
        type Type = super::UserRow;
        const NAME: &'static str = "BilinuxUserRow";

        fn new() -> Self {
            let avatar = adw::Avatar::new(AVATAR_SIZE, None, true);
            avatar.set_valign(gtk4::Align::Center);
            let name = gtk4::Label::builder()
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .single_line_mode(true)
                .css_classes([theme::USER_ROW_NAME])
                .build();
            let star = gtk4::Image::builder()
                .icon_name(crate::icons::STAR_FILL)
                .pixel_size(16)
                .tooltip_text("特别关注")
                .css_classes([theme::USER_ROW_STAR])
                .valign(gtk4::Align::Center)
                .visible(false)
                .build();
            let sign = gtk4::Label::builder()
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .css_classes(["caption", "dim-label"])
                .single_line_mode(true)
                .visible(false)
                .build();
            let group_icon = gtk4::Image::builder()
                .icon_name(crate::icons::LABEL)
                .pixel_size(12)
                .css_classes(["dim-label", theme::USER_ROW_GROUP_ICON])
                .valign(gtk4::Align::Center)
                .build();
            let groups = gtk4::Label::builder()
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .css_classes(["caption", "dim-label"])
                .single_line_mode(true)
                .build();
            let groups_row = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(4)
                .visible(false)
                .build();
            groups_row.append(&group_icon);
            groups_row.append(&groups);

            let more = gtk4::MenuButton::builder()
                .icon_name(crate::icons::MORE_VERT)
                .tooltip_text("更多操作")
                .css_classes(["flat", theme::LIBRARY_ACTION])
                .valign(gtk4::Align::Center)
                .can_focus(false)
                .visible(false)
                .build();
            Self {
                avatar,
                name,
                star,
                sign,
                groups_row,
                groups,
                more,
                bound_mid: std::cell::Cell::new(None),
                request_url: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for UserRow {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("unfollow")
                        .param_types([i64::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("set-groups")
                        .param_types([i64::static_type()])
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            let name_row = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(4)
                .build();
            name_row.append(&self.name);
            name_row.append(&self.star);

            let lines = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .valign(gtk4::Align::Center)
                .hexpand(true)
                .build();
            lines.append(&name_row);
            lines.append(&self.sign);
            lines.append(&self.groups_row);

            obj.set_orientation(gtk4::Orientation::Horizontal);
            obj.set_spacing(12);
            obj.add_css_class(theme::USER_ROW);
            obj.append(&self.avatar);
            obj.append(&lines);
            obj.append(&self.more);

            let items = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(2)
                .build();
            let set_groups_btn = menu_item_button("设置分组…");
            {
                let weak = obj.downgrade();
                set_groups_btn.connect_clicked(move |_| {
                    let Some(row) = weak.upgrade() else {
                        return;
                    };
                    row.imp().more.set_active(false);
                    if let Some(mid) = row.imp().bound_mid.get() {
                        row.emit_by_name::<()>("set-groups", &[&mid.to_value()]);
                    }
                });
            }
            let sep = gtk4::Separator::new(gtk4::Orientation::Horizontal);
            let unfollow_btn = menu_item_button("取关");
            {
                let weak = obj.downgrade();
                unfollow_btn.connect_clicked(move |_| {
                    let Some(row) = weak.upgrade() else {
                        return;
                    };
                    row.imp().more.set_active(false);
                    if let Some(mid) = row.imp().bound_mid.get() {
                        row.emit_by_name::<()>("unfollow", &[&mid.to_value()]);
                    }
                });
            }
            items.append(&set_groups_btn);
            items.append(&sep);
            items.append(&unfollow_btn);

            let popover = gtk4::Popover::builder().has_arrow(false).build();
            popover.set_child(Some(&items));
            {
                let weak = obj.downgrade();
                popover.connect_show(move |_| {
                    if let Some(row) = weak.upgrade() {
                        row.add_css_class(theme::USER_ROW_MENU_OPEN);
                    }
                });
            }
            {
                let weak = obj.downgrade();
                popover.connect_closed(move |_| {
                    if let Some(row) = weak.upgrade() {
                        row.remove_css_class(theme::USER_ROW_MENU_OPEN);
                    }
                });
            }
            self.more.set_popover(Some(&popover));
        }
    }

    impl WidgetImpl for UserRow {}
    impl BoxImpl for UserRow {}
}

fn menu_item_button(label: &str) -> gtk4::Button {
    gtk4::Button::builder()
        .child(&gtk4::Label::builder().label(label).xalign(0.0).build())
        .css_classes(["flat"])
        .hexpand(true)
        .build()
}

glib::wrapper! {
    pub struct UserRow(ObjectSubclass<imp::UserRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

/// Borrowed view data bound into [`UserRow`].
pub struct UserRowData<'a> {
    pub mid: i64,
    pub uname: &'a str,
    pub face: &'a str,
    pub sign: &'a str,
    pub special: bool,
    pub groups: &'a str,
    pub busy: bool,
}

impl UserRow {
    pub fn new(with_menu: bool) -> Self {
        let row: Self = glib::Object::new();
        row.imp().more.set_visible(with_menu);
        row
    }

    pub fn connect_set_groups<F: Fn(&Self, i64) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("set-groups", false, move |values| {
            let row = values[0].get::<UserRow>().expect("row arg");
            let mid = values[1].get::<i64>().expect("mid arg");
            f(&row, mid);
            None
        })
    }

    pub fn connect_unfollow<F: Fn(&Self, i64) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("unfollow", false, move |values| {
            let row = values[0].get::<UserRow>().expect("row arg");
            let mid = values[1].get::<i64>().expect("mid arg");
            f(&row, mid);
            None
        })
    }

    pub fn bound_mid(&self) -> Option<i64> {
        self.imp().bound_mid.get()
    }

    #[cfg(test)]
    pub fn groups_label_text(&self) -> String {
        self.imp().groups.text().into()
    }

    pub fn set_busy(&self, busy: bool) {
        self.imp().more.set_sensitive(!busy);
    }

    /// Update mutable metadata (special star, custom group line, menu busy state)
    /// in place without rebinding or clearing the loaded avatar.
    pub fn refresh_meta(&self, special: bool, groups: &str, busy: bool) {
        let imp = self.imp();
        imp.star.set_visible(special);
        imp.groups.set_label(groups);
        imp.groups_row.set_visible(!groups.is_empty());
        imp.more.set_sensitive(!busy);
    }

    pub fn bind(&self, data: UserRowData<'_>, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        imp.bound_mid.set(Some(data.mid));
        imp.name.set_label(data.uname);
        imp.star.set_visible(data.special);
        imp.sign.set_label(data.sign);
        imp.sign.set_visible(!data.sign.is_empty());
        imp.groups.set_label(data.groups);
        imp.groups_row.set_visible(!data.groups.is_empty());
        imp.more.set_sensitive(!data.busy);
        imp.avatar.set_text(Some(data.uname));
        imp.avatar.set_custom_image(None::<&gdk::Texture>);
        if data.face.is_empty() {
            *imp.request_url.borrow_mut() = None;
            return;
        }
        let url = crate::cover_cache::avatar_url(data.face);
        *imp.request_url.borrow_mut() = Some(url.clone());
        let alive_weak = self.downgrade();
        let alive_guard = url.clone();
        let weak = self.downgrade();
        let guard = url.clone();
        cache.request_while(
            &url,
            move || {
                alive_weak.upgrade().is_some_and(|row| {
                    row.imp().request_url.borrow().as_deref() == Some(alive_guard.as_str())
                })
            },
            move |texture| {
                if let Some(row) = weak.upgrade()
                    && row.imp().request_url.borrow().as_deref() == Some(guard.as_str())
                    && let Some(texture) = texture
                {
                    crate::cover_cache::set_avatar_image(&row.imp().avatar, texture);
                }
            },
        );
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        imp.bound_mid.set(None);
        *imp.request_url.borrow_mut() = None;
        imp.avatar.set_custom_image(None::<&gdk::Texture>);
        imp.name.set_label("");
        imp.star.set_visible(false);
        imp.sign.set_label("");
        imp.sign.set_visible(false);
        imp.groups.set_label("");
        imp.groups_row.set_visible(false);
        imp.more.set_active(false);
        imp.more.set_sensitive(true);
        self.remove_css_class(theme::USER_ROW_MENU_OPEN);
    }
}
