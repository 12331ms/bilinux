//! Recycled sidebar row for the private-message (whisper) session list.
//!
//! Row state belongs to immutable [`WhisperSessionObject`] items so GTK
//! `ListView` rebinds cleanly on `gio::ListStore::splice` updates.

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use bili_api::{WhisperSession, whisper_msg_preview};
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::icons;
use crate::theme;
use crate::whisper_model::{SessionProfile, format_session_time};
use crate::widgets::bili_badge::OfficialBadge;
use crate::widgets::unread_badge;

const AVATAR_SIZE: i32 = 40;

/// Sidebar session management action triggered from the row context/trailing menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhisperSessionAction {
    SetTop(bool),
    SetDnd(bool),
    Remove,
}

pub type SessionActionFn = Rc<dyn Fn(u64, WhisperSessionAction)>;

#[derive(Debug, Clone)]
struct SessionRowData {
    session: WhisperSession,
    profile: SessionProfile,
    selected: bool,
}

glib::wrapper! {
    /// Immutable list-store item for one whisper sidebar session.
    pub struct WhisperSessionObject(ObjectSubclass<obj_imp::WhisperSessionObjectImp>);
}

mod obj_imp {
    use super::*;

    #[derive(Default)]
    pub struct WhisperSessionObjectImp {
        pub(super) data: OnceCell<SessionRowData>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WhisperSessionObjectImp {
        type ParentType = glib::Object;
        type Type = super::WhisperSessionObject;
        const NAME: &'static str = "BilinuxWhisperSessionObject";
    }

    impl ObjectImpl for WhisperSessionObjectImp {}
}

impl WhisperSessionObject {
    pub fn new(session: WhisperSession, profile: SessionProfile, selected: bool) -> Self {
        let this: Self = glib::Object::new();
        this.imp()
            .data
            .set(SessionRowData {
                session,
                profile,
                selected,
            })
            .expect("new whisper session object");
        this
    }

    /// Return a distinct object with updated selection highlight.
    pub fn with_selected(&self, selected: bool) -> Self {
        let d = self.data();
        Self::new(d.session.clone(), d.profile.clone(), selected)
    }

    /// Return a distinct object with refreshed profile metadata.
    pub fn with_profile(&self, profile: SessionProfile) -> Self {
        let d = self.data();
        Self::new(d.session.clone(), profile, d.selected)
    }

    /// Return a distinct object with both unread counters zeroed after `update_ack`.
    pub fn with_cleared_unread(&self, ack_seqno: u64) -> Self {
        let d = self.data();
        let mut session = d.session.clone();
        session.ack_seqno = session.ack_seqno.max(ack_seqno);
        session.unread_count = 0;
        session.biz_msg_unread_count = 0;
        Self::new(session, d.profile.clone(), d.selected)
    }

    pub fn session(&self) -> &WhisperSession {
        &self.data().session
    }

    pub fn profile(&self) -> &SessionProfile {
        &self.data().profile
    }

    pub fn talker_id(&self) -> u64 {
        self.data().session.talker_id
    }

    pub fn selected(&self) -> bool {
        self.data().selected
    }

    fn data(&self) -> &SessionRowData {
        self.imp()
            .data
            .get()
            .expect("whisper session set in constructor")
    }
}

mod row_imp {
    use super::*;

    pub struct WhisperSessionRow {
        pub(super) avatar: adw::Avatar,
        pub(super) name: gtk4::Label,
        pub(super) verified_icon: OfficialBadge,
        pub(super) pin_tag: gtk4::Label,
        pub(super) dnd_icon: gtk4::Image,
        pub(super) time: gtk4::Label,
        pub(super) preview: gtk4::Label,
        pub(super) unread_badge: gtk4::Label,
        pub(super) biz_dot: gtk4::Box,
        pub(super) menu_btn: gtk4::Button,
        pub(super) action_menu: gio::Menu,
        pub(super) popover: gtk4::PopoverMenu,
        pub(super) bound_session: RefCell<Option<WhisperSession>>,
        pub(super) on_action: RefCell<Option<SessionActionFn>>,
        pub(super) avatar_url: RefCell<Option<String>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WhisperSessionRow {
        type ParentType = gtk4::Box;
        type Type = super::WhisperSessionRow;
        const NAME: &'static str = "BilinuxWhisperSessionRow";

        fn new() -> Self {
            let avatar = adw::Avatar::new(AVATAR_SIZE, None, true);
            avatar.set_valign(gtk4::Align::Center);

            let name = gtk4::Label::builder()
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .single_line_mode(true)
                .xalign(0.0)
                .css_classes([theme::WHISPER_SESSION_NAME])
                .build();
            let verified_icon = OfficialBadge::inline(15);
            let pin_tag = gtk4::Label::builder()
                .label("置顶")
                .valign(gtk4::Align::Center)
                .css_classes([theme::WHISPER_PIN_TAG])
                .visible(false)
                .build();
            let dnd_icon = gtk4::Image::builder()
                .icon_name(icons::VOLUME_OFF)
                .pixel_size(12)
                .valign(gtk4::Align::Center)
                .css_classes(["dim-label"])
                .visible(false)
                .build();
            let time = gtk4::Label::builder()
                .halign(gtk4::Align::End)
                .hexpand(true)
                .single_line_mode(true)
                .css_classes([theme::WHISPER_SESSION_TIME, "dim-label"])
                .build();
            let preview = gtk4::Label::builder()
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .single_line_mode(true)
                .xalign(0.0)
                .hexpand(true)
                .css_classes([theme::WHISPER_SESSION_PREVIEW, "dim-label"])
                .build();
            let unread_badge = unread_badge::new(theme::WHISPER_UNREAD_BADGE);
            let biz_dot = gtk4::Box::builder()
                .width_request(8)
                .height_request(8)
                .valign(gtk4::Align::Center)
                .css_classes([theme::WHISPER_BIZ_DOT])
                .visible(false)
                .build();
            let menu_btn = gtk4::Button::builder()
                .icon_name(icons::MORE_VERT)
                .tooltip_text("会话操作")
                .valign(gtk4::Align::Center)
                .focus_on_click(false)
                .css_classes(["flat", theme::WHISPER_SESSION_MENU_BTN])
                .build();
            let action_menu = gio::Menu::new();
            let popover = gtk4::PopoverMenu::from_model(Some(&action_menu));
            popover.set_has_arrow(false);
            popover.set_halign(gtk4::Align::Start);

            Self {
                avatar,
                name,
                verified_icon,
                pin_tag,
                dnd_icon,
                time,
                preview,
                unread_badge,
                biz_dot,
                menu_btn,
                action_menu,
                popover,
                bound_session: RefCell::new(None),
                on_action: RefCell::new(None),
                avatar_url: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for WhisperSessionRow {
        fn constructed(&self) {
            self.parent_constructed();
            theme::install();
            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Horizontal);
            obj.set_spacing(10);
            obj.add_css_class(theme::WHISPER_SESSION_ROW);

            let top = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(4)
                .build();
            top.append(&self.name);
            top.append(&self.verified_icon);
            top.append(&self.pin_tag);
            top.append(&self.dnd_icon);
            top.append(&self.time);

            let bottom = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(6)
                .build();
            bottom.append(&self.preview);
            bottom.append(&self.unread_badge);
            bottom.append(&self.biz_dot);

            let body = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(2)
                .hexpand(true)
                .valign(gtk4::Align::Center)
                .build();
            body.append(&top);
            body.append(&bottom);

            obj.append(&self.avatar);
            obj.append(&body);
            obj.append(&self.menu_btn);
            self.popover.set_parent(&*obj);
            obj.hook_action_menu();
        }

        fn dispose(&self) {
            self.obj().unbind();
            self.popover.unparent();
        }
    }

    impl WidgetImpl for WhisperSessionRow {
        fn unmap(&self) {
            self.popover.popdown();
            self.parent_unmap();
        }
    }
    impl BoxImpl for WhisperSessionRow {}
}

glib::wrapper! {
    /// Recycled sidebar session row widget.
    pub struct WhisperSessionRow(ObjectSubclass<row_imp::WhisperSessionRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl WhisperSessionRow {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn bind(
        &self,
        obj: &WhisperSessionObject,
        cache: &Rc<CoverCache>,
        on_action: Option<SessionActionFn>,
    ) {
        let imp = self.imp();
        imp.popover.popdown();
        imp.action_menu.remove_all();
        imp.avatar_url.take();
        imp.avatar.set_custom_image(None::<&gdk::Paintable>);
        let session = obj.session();
        let profile = obj.profile();
        *imp.bound_session.borrow_mut() = Some(session.clone());
        *imp.on_action.borrow_mut() = on_action;

        if obj.selected() {
            self.add_css_class(theme::WHISPER_SESSION_SELECTED);
        } else {
            self.remove_css_class(theme::WHISPER_SESSION_SELECTED);
        }
        super::set_label_if_changed(&imp.name, &profile.name);
        imp.verified_icon.set_profile(profile);
        imp.pin_tag.set_visible(session.top_ts > 0);
        imp.dnd_icon.set_visible(session.is_dnd);
        super::set_label_if_changed(
            &imp.time,
            &format_session_time(session.session_ts, unix_now()),
        );

        let preview_text = session
            .last_msg
            .as_ref()
            .map(|msg| whisper_msg_preview(&msg.body))
            .unwrap_or_default();
        super::set_label_if_changed(&imp.preview, &preview_text);

        unread_badge::update(&imp.unread_badge, session.unread_count);
        imp.biz_dot
            .set_visible(session.unread_count == 0 && session.biz_msg_unread_count > 0);

        imp.avatar.set_text(Some(profile.name.as_str()));
        if !profile.avatar_url.is_empty() {
            let url = crate::cover_cache::avatar_url(&profile.avatar_url);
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

        let accessible = if session.unread_count > 0 {
            format!(
                "{}，{} 条未读，{preview_text}",
                profile.name, session.unread_count
            )
        } else {
            format!("{}，{preview_text}", profile.name)
        };
        self.update_property(&[gtk4::accessible::Property::Label(&accessible)]);
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        imp.popover.popdown();
        imp.action_menu.remove_all();
        *imp.bound_session.borrow_mut() = None;
        *imp.on_action.borrow_mut() = None;
        self.remove_css_class(theme::WHISPER_SESSION_SELECTED);
        *imp.avatar_url.borrow_mut() = None;
        imp.avatar.set_custom_image(None::<&gdk::Paintable>);
        imp.avatar.set_text(None);
        super::set_label_if_changed(&imp.name, "");
        imp.verified_icon.set_kind(None);
        imp.pin_tag.set_visible(false);
        imp.dnd_icon.set_visible(false);
        super::set_label_if_changed(&imp.time, "");
        super::set_label_if_changed(&imp.preview, "");
        unread_badge::update(&imp.unread_badge, 0);
        imp.biz_dot.set_visible(false);
    }

    fn hook_action_menu(&self) {
        let group = gio::SimpleActionGroup::new();

        let toggle_top = gio::SimpleAction::new("toggle-top", None);
        {
            let weak = self.downgrade();
            toggle_top.connect_activate(move |_, _| {
                let Some(row) = weak.upgrade() else {
                    return;
                };
                let target = row
                    .imp()
                    .bound_session
                    .borrow()
                    .as_ref()
                    .map(|s| (s.talker_id, s.top_ts == 0));
                let handler = row.imp().on_action.borrow().clone();
                if let (Some((talker_id, pinned)), Some(cb)) = (target, handler) {
                    cb(talker_id, WhisperSessionAction::SetTop(pinned));
                }
            });
        }
        group.add_action(&toggle_top);

        let toggle_dnd = gio::SimpleAction::new("toggle-dnd", None);
        {
            let weak = self.downgrade();
            toggle_dnd.connect_activate(move |_, _| {
                let Some(row) = weak.upgrade() else {
                    return;
                };
                let target = row
                    .imp()
                    .bound_session
                    .borrow()
                    .as_ref()
                    .filter(|s| s.system_msg_type == 0)
                    .map(|s| (s.talker_id, !s.is_dnd));
                let handler = row.imp().on_action.borrow().clone();
                if let (Some((talker_id, dnd)), Some(cb)) = (target, handler) {
                    cb(talker_id, WhisperSessionAction::SetDnd(dnd));
                }
            });
        }
        group.add_action(&toggle_dnd);

        let remove = gio::SimpleAction::new("remove", None);
        {
            let weak = self.downgrade();
            remove.connect_activate(move |_, _| {
                let Some(row) = weak.upgrade() else {
                    return;
                };
                let talker_id = row
                    .imp()
                    .bound_session
                    .borrow()
                    .as_ref()
                    .map(|s| s.talker_id);
                let handler = row.imp().on_action.borrow().clone();
                if let (Some(talker_id), Some(cb)) = (talker_id, handler) {
                    cb(talker_id, WhisperSessionAction::Remove);
                }
            });
        }
        group.add_action(&remove);
        self.insert_action_group("whisper-session", Some(&group));

        {
            let weak = self.downgrade();
            self.imp().menu_btn.connect_clicked(move |btn| {
                let Some(row) = weak.upgrade() else {
                    return;
                };
                if let Some(bounds) = btn.compute_bounds(&row) {
                    row.popup_menu_rect(&gdk::Rectangle::new(
                        bounds.x().round() as i32,
                        bounds.y().round() as i32,
                        bounds.width().round().max(1.0) as i32,
                        bounds.height().round().max(1.0) as i32,
                    ));
                } else {
                    row.popup_menu_rect(&gdk::Rectangle::new(row.width(), row.height() / 2, 1, 1));
                }
            });
        }

        let right = gtk4::GestureClick::new();
        right.set_button(gdk::BUTTON_SECONDARY);
        {
            let weak = self.downgrade();
            right.connect_pressed(move |gesture, _, x, y| {
                if let Some(row) = weak.upgrade()
                    && row.popup_menu_rect(&gdk::Rectangle::new(x as i32, y as i32, 1, 1))
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                }
            });
        }
        self.add_controller(right);
    }

    fn rebuild_action_menu(&self) -> bool {
        let imp = self.imp();
        imp.action_menu.remove_all();
        let session = imp.bound_session.borrow().clone();
        let Some(session) = session else {
            return false;
        };

        let main_sec = gio::Menu::new();
        let top_label = if session.top_ts > 0 {
            "取消置顶"
        } else {
            "置顶会话"
        };
        main_sec.append(Some(top_label), Some("whisper-session.toggle-top"));
        if session.system_msg_type == 0 {
            let dnd_label = if session.is_dnd {
                "取消免打扰"
            } else {
                "消息免打扰"
            };
            main_sec.append(Some(dnd_label), Some("whisper-session.toggle-dnd"));
        }
        imp.action_menu.append_section(None, &main_sec);

        let remove_sec = gio::Menu::new();
        remove_sec.append(Some("移除会话"), Some("whisper-session.remove"));
        imp.action_menu.append_section(None, &remove_sec);
        true
    }

    pub(super) fn popup_menu_rect(&self, rect: &gdk::Rectangle) -> bool {
        if !self.rebuild_action_menu() {
            return false;
        }
        let popover = &self.imp().popover;
        popover.set_pointing_to(Some(rect));
        popover.popup();
        popover.present();
        true
    }

    #[cfg(test)]
    pub(crate) fn action_menu_labels(&self) -> Vec<String> {
        if !self.rebuild_action_menu() {
            return Vec::new();
        }
        collect_menu_labels(self.imp().action_menu.upcast_ref())
    }

    #[cfg(test)]
    pub(crate) fn name_text(&self) -> String {
        self.imp().name.label().to_string()
    }

    #[cfg(test)]
    pub(crate) fn unread_badge_text(&self) -> Option<String> {
        let b = &self.imp().unread_badge;
        b.is_visible().then(|| b.label().to_string())
    }

    #[cfg(test)]
    pub(crate) fn biz_dot_visible(&self) -> bool {
        self.imp().biz_dot.is_visible()
    }
}

impl Default for WhisperSessionRow {
    fn default() -> Self {
        Self::new()
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
fn collect_menu_labels(menu: &gio::MenuModel) -> Vec<String> {
    let mut out = Vec::new();
    for i in 0..menu.n_items() {
        if let Some(label) = menu
            .item_attribute_value(i, "label", Some(glib::VariantTy::STRING))
            .and_then(|v| v.str().map(str::to_owned))
        {
            out.push(label);
        }
        if let Some(sub) = menu.item_link(i, "section") {
            out.extend(collect_menu_labels(&sub));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_session() -> WhisperSession {
        WhisperSession {
            talker_id: 42,
            session_type: 1,
            top_ts: 100,
            is_follow: true,
            is_dnd: true,
            session_ts: 1_700_000_000_000_000,
            ack_seqno: 1,
            max_seqno: 5,
            unread_count: 3,
            biz_msg_unread_count: 1,
            system_msg_type: 0,
            account_info: None,
            last_msg: None,
            live_status: 0,
        }
    }

    fn sample_profile(name: &str) -> SessionProfile {
        SessionProfile {
            name: name.to_owned(),
            avatar_url: String::new(),
            is_official: false,
            official_type: -1,
            official_title: String::new(),
            vip_nickname_color: String::new(),
            can_open_space: true,
        }
    }

    #[test]
    fn session_object_updates_return_distinct_immutable_instances() {
        let orig = WhisperSessionObject::new(sample_session(), sample_profile("甲"), false);
        let sel = orig.with_selected(true);
        assert_ne!(orig, sel);
        assert!(!orig.selected());
        assert!(sel.selected());

        let renamed = sel.with_profile(sample_profile("乙"));
        assert_ne!(sel, renamed);
        assert_eq!(sel.profile().name, "甲");
        assert_eq!(renamed.profile().name, "乙");
        assert!(renamed.selected());

        let cleared = renamed.with_cleared_unread(2);
        assert_ne!(renamed, cleared);
        assert_eq!(renamed.session().unread_count, 3);
        assert_eq!(cleared.session().unread_count, 0);
        assert_eq!(cleared.session().biz_msg_unread_count, 0);
    }
}
