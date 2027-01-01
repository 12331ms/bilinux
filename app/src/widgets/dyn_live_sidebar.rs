//! Left-side "直播中" followed-UP sidebar card on the dynamics destination
//! (`pages/dyn_home.rs`).
//!
//! Displays a fixed-width rounded card (`240px`) with a `"直播中 N"` header
//! and a vertically scrolling list of currently live followed UPs sourced from
//! `portal`'s `live_users` block. Short lists hug their content height
//! (`valign = Start`, `propagate_natural_height = true`); long lists cap at
//! the viewport height and scroll internally without moving with the feed.
//!
//! Interactions per row:
//! - Left click / Enter / Space: emits `room-activated (room_id: u64)`.
//! - Middle click: opens the room in a background player tab via
//!   [`TabOpenHooks::open_background`].
//! - Secondary click (Capture) / `Menu` / `Shift+F10`: opens a shared
//!   arrowless `PopoverMenu` with background-tab / conditional replace-active
//!   actions and `"前往 TA 的空间"` (`space-activated (mid: i64, name)`).
//!
//! Ownership rule: all closures hold weak references (`WeakRef` /
//! `TabOpenHooks`), never strong widget cycles; `dispose()` pops down and
//! unparents the popover cleanly.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use bili_api::{DynLiveUser, DynLiveUsers};
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::tab_open::TabOpenHooks;
use crate::theme;

/// Card width (px).
pub const CARD_WIDTH: i32 = 240;
const AVATAR_SIZE: i32 = 40;
const DEFAULT_SUBTITLE: &str = "正在直播";

/// Subtitle shown under the streamer's name: trimmed live room title, or
/// `"正在直播"` when blank.
pub fn row_subtitle(title: &str) -> &str {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        DEFAULT_SUBTITLE
    } else {
        trimmed
    }
}

/// Tooltip for a streamer row: full name plus full title when present.
pub fn row_tooltip(uname: &str, title: &str) -> String {
    let name = uname.trim();
    let title = title.trim();
    if title.is_empty() {
        name.to_owned()
    } else {
        format!("{name}\n{title}")
    }
}

fn populate_menu_model(menu: &gio::Menu, has_tab_open: bool, can_replace: bool, has_space: bool) {
    menu.remove_all();
    if has_tab_open {
        crate::tab_open::append_tab_menu_section(menu, "dyn-live", can_replace);
    }
    if has_space {
        let space_section = gio::Menu::new();
        space_section.append(Some("前往 TA 的空间"), Some("dyn-live.open-space"));
        menu.append_section(None, &space_section);
    }
}

mod imp {
    use super::*;

    pub struct DynLiveSidebar {
        pub(super) wrapper: OnceCell<gtk4::Box>,
        pub(super) card: OnceCell<gtk4::Box>,
        pub(super) count_label: OnceCell<gtk4::Label>,
        pub(super) scrolled: OnceCell<gtk4::ScrolledWindow>,
        pub(super) list: OnceCell<gtk4::Box>,
        pub(super) rows: RefCell<Vec<gtk4::Button>>,
        pub(super) users: RefCell<Vec<DynLiveUser>>,
        pub(super) count: Cell<u32>,
        pub(super) tab_open: RefCell<Option<TabOpenHooks>>,
        pub(super) menu_model: gio::Menu,
        pub(super) menu_target: RefCell<Option<DynLiveUser>>,
        pub(super) popover: RefCell<Option<gtk4::PopoverMenu>>,
    }

    impl Default for DynLiveSidebar {
        fn default() -> Self {
            Self {
                wrapper: OnceCell::new(),
                card: OnceCell::new(),
                count_label: OnceCell::new(),
                scrolled: OnceCell::new(),
                list: OnceCell::new(),
                rows: RefCell::new(Vec::new()),
                users: RefCell::new(Vec::new()),
                count: Cell::new(0),
                tab_open: RefCell::new(None),
                menu_model: gio::Menu::new(),
                menu_target: RefCell::new(None),
                popover: RefCell::new(None),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DynLiveSidebar {
        type ParentType = gtk4::Widget;
        type Type = super::DynLiveSidebar;
        const NAME: &'static str = "BilinuxDynLiveSidebar";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }
    }

    impl ObjectImpl for DynLiveSidebar {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("room-activated")
                        .param_types([u64::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("space-activated")
                        .param_types([i64::static_type(), String::static_type()])
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_hexpand(false);
            obj.set_vexpand(true);

            let title = gtk4::Label::builder()
                .label("直播中")
                .xalign(0.0)
                .css_classes([theme::DYN_LIVE_TITLE])
                .build();
            let count_label = gtk4::Label::builder()
                .label("0")
                .xalign(0.0)
                .css_classes([theme::DYN_LIVE_COUNT])
                .build();
            let head = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(6)
                .css_classes([theme::DYN_LIVE_HEAD])
                .build();
            head.append(&title);
            head.append(&count_label);

            let list = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(2)
                .build();
            let scrolled = gtk4::ScrolledWindow::builder()
                .hscrollbar_policy(gtk4::PolicyType::Never)
                .vscrollbar_policy(gtk4::PolicyType::Automatic)
                .overlay_scrolling(true)
                .propagate_natural_height(true)
                .min_content_height(0)
                .vexpand(false)
                .child(&list)
                .build();
            crate::widgets::smooth_scroll::install(&scrolled);

            let card = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(0)
                .width_request(CARD_WIDTH)
                .valign(gtk4::Align::Start)
                .hexpand(false)
                .vexpand(false)
                .css_classes([theme::DYN_LIVE_CARD])
                .build();
            card.append(&head);
            card.append(&scrolled);

            let wrapper = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(0)
                .margin_start(16)
                .margin_top(12)
                .margin_bottom(12)
                .hexpand(false)
                .vexpand(true)
                .css_classes([theme::DYN_LIVE_SIDEBAR])
                .build();
            wrapper.append(&card);
            wrapper.set_parent(&*obj);

            let group = gio::SimpleActionGroup::new();
            {
                let action = gio::SimpleAction::new("open-bg", None);
                let weak = obj.downgrade();
                action.connect_activate(move |_, _| {
                    let Some(sidebar) = weak.upgrade() else {
                        return;
                    };
                    let user = sidebar.imp().menu_target.borrow().clone();
                    let hooks = sidebar.imp().tab_open.borrow().clone();
                    if let (Some(user), Some(hooks)) = (user, hooks)
                        && let Some(spec) = crate::tab_open::spec_from_dyn_live_user(&user)
                    {
                        hooks.open_background(spec);
                    }
                });
                group.add_action(&action);
            }
            {
                let action = gio::SimpleAction::new("replace-active", None);
                let weak = obj.downgrade();
                action.connect_activate(move |_, _| {
                    let Some(sidebar) = weak.upgrade() else {
                        return;
                    };
                    let user = sidebar.imp().menu_target.borrow().clone();
                    let hooks = sidebar.imp().tab_open.borrow().clone();
                    if let (Some(user), Some(hooks)) = (user, hooks)
                        && let Some(spec) = crate::tab_open::spec_from_dyn_live_user(&user)
                    {
                        hooks.replace_active(spec);
                    }
                });
                group.add_action(&action);
            }
            {
                let action = gio::SimpleAction::new("open-space", None);
                let weak = obj.downgrade();
                action.connect_activate(move |_, _| {
                    let Some(sidebar) = weak.upgrade() else {
                        return;
                    };
                    let user = sidebar.imp().menu_target.borrow().clone();
                    if let Some(user) = user
                        && let Ok(mid) = i64::try_from(user.mid)
                        && mid > 0
                    {
                        sidebar.emit_by_name::<()>("space-activated", &[&mid, &user.uname]);
                    }
                });
                group.add_action(&action);
            }
            obj.insert_action_group("dyn-live", Some(&group));

            let _ = self.wrapper.set(wrapper);
            let _ = self.card.set(card);
            let _ = self.count_label.set(count_label);
            let _ = self.scrolled.set(scrolled);
            let _ = self.list.set(list);
        }

        fn dispose(&self) {
            if let Some(popover) = self.popover.borrow_mut().take() {
                popover.popdown();
                if popover.parent().is_some() {
                    popover.unparent();
                }
            }
            *self.menu_target.borrow_mut() = None;
            let old_rows = std::mem::take(&mut *self.rows.borrow_mut());
            if let Some(list) = self.list.get() {
                for row in old_rows {
                    list.remove(&row);
                }
            }
            self.users.borrow_mut().clear();
            if let Some(wrapper) = self.wrapper.get()
                && wrapper.parent().is_some()
            {
                wrapper.unparent();
            }
        }
    }

    impl WidgetImpl for DynLiveSidebar {}
}

glib::wrapper! {
    pub struct DynLiveSidebar(ObjectSubclass<imp::DynLiveSidebar>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl DynLiveSidebar {
    pub fn new(tab_open: Option<TabOpenHooks>) -> Self {
        crate::theme::install();
        let this: Self = glib::Object::new();
        this.set_tab_open(tab_open);
        this
    }

    pub fn set_tab_open(&self, tab_open: Option<TabOpenHooks>) {
        *self.imp().tab_open.borrow_mut() = tab_open;
    }

    pub fn connect_room_activated<F: Fn(&Self, u64) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("room-activated", false, move |values| {
            let sidebar = values[0].get::<DynLiveSidebar>().expect("sidebar arg");
            let room_id = values[1].get::<u64>().expect("room_id arg");
            f(&sidebar, room_id);
            None
        })
    }

    pub fn connect_space_activated<F: Fn(&Self, i64, &str) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("space-activated", false, move |values| {
            let sidebar = values[0].get::<DynLiveSidebar>().expect("sidebar arg");
            let mid = values[1].get::<i64>().expect("mid arg");
            let name = values[2].get::<&str>().expect("name arg");
            f(&sidebar, mid, name);
            None
        })
    }

    /// Replace the live streamers shown in the sidebar.
    pub fn set_items(&self, users: &DynLiveUsers, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let popover = imp.popover.borrow().clone();
        if let Some(popover) = popover {
            popover.popdown();
        }
        *imp.menu_target.borrow_mut() = None;

        let list = imp.list.get().expect("built in constructed");
        let old_rows = std::mem::take(&mut *imp.rows.borrow_mut());
        for row in old_rows {
            list.remove(&row);
        }
        imp.users.borrow_mut().clear();

        let len = u32::try_from(users.items.len()).unwrap_or(u32::MAX);
        let count = users.count.max(len);
        imp.count.set(count);
        if let Some(label) = imp.count_label.get() {
            label.set_label(&count.to_string());
        }

        let mut rows = Vec::with_capacity(users.items.len());
        for user in &users.items {
            let row = self.build_row(user, cache);
            list.append(&row);
            rows.push(row);
        }
        *imp.rows.borrow_mut() = rows;
        *imp.users.borrow_mut() = users.items.clone();

        if users.items.is_empty()
            && let Some(scrolled) = imp.scrolled.get()
        {
            scrolled.vadjustment().set_value(0.0);
        }
    }

    /// Number of live rows currently displayed.
    pub fn len(&self) -> usize {
        self.imp().rows.borrow().len()
    }

    /// Whether there are no live rows to display.
    pub fn is_empty(&self) -> bool {
        self.imp().rows.borrow().is_empty()
    }

    /// Displayed live count (from `live_users.count`, floored to `items.len()`).
    pub fn count(&self) -> u32 {
        self.imp().count.get()
    }

    fn has_tab_open(&self) -> bool {
        self.imp().tab_open.borrow().is_some()
    }

    fn build_row(&self, user: &DynLiveUser, cache: &Rc<CoverCache>) -> gtk4::Button {
        let avatar = adw::Avatar::new(AVATAR_SIZE, Some(&user.uname), true);
        let ring = gtk4::Box::builder()
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .css_classes([theme::LIVE_RING])
            .build();
        ring.append(&avatar);

        let name = gtk4::Label::builder()
            .label(&user.uname)
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .css_classes([theme::DYN_LIVE_NAME])
            .build();
        let sub = gtk4::Label::builder()
            .label(row_subtitle(&user.title))
            .xalign(0.0)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .single_line_mode(true)
            .css_classes([theme::DYN_LIVE_SUB])
            .build();
        let text_col = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(2)
            .valign(gtk4::Align::Center)
            .hexpand(true)
            .build();
        text_col.append(&name);
        text_col.append(&sub);

        let content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(10)
            .build();
        content.append(&ring);
        content.append(&text_col);

        let tooltip = row_tooltip(&user.uname, &user.title);
        let button = gtk4::Button::builder()
            .child(&content)
            .css_classes(["flat", theme::DYN_LIVE_ROW])
            .tooltip_text(&tooltip)
            .build();

        // Left click / Enter / Space: open live room.
        {
            let room_id = user.room_id;
            let weak = self.downgrade();
            button.connect_clicked(move |_| {
                if let Some(sidebar) = weak.upgrade() {
                    sidebar.emit_by_name::<()>("room-activated", &[&room_id]);
                }
            });
        }

        // Middle click (Capture): background player tab.
        {
            let weak = self.downgrade();
            let user_mid = user.clone();
            crate::tab_open::install_middle_click(
                &button,
                {
                    let weak = weak.clone();
                    move || weak.upgrade().is_some_and(|s| s.has_tab_open())
                },
                move || {
                    let Some(sidebar) = weak.upgrade() else {
                        return;
                    };
                    let hooks = sidebar.imp().tab_open.borrow().clone();
                    if let (Some(hooks), Some(spec)) =
                        (hooks, crate::tab_open::spec_from_dyn_live_user(&user_mid))
                    {
                        hooks.open_background(spec);
                    }
                },
            );
        }

        // Secondary click (Capture): shared arrowless context menu.
        {
            let secondary = gtk4::GestureClick::builder()
                .button(gdk::BUTTON_SECONDARY)
                .propagation_phase(gtk4::PropagationPhase::Capture)
                .build();
            let weak = self.downgrade();
            let btn_weak = button.downgrade();
            let user_menu = user.clone();
            secondary.connect_pressed(move |gesture, _, x, y| {
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if let (Some(sidebar), Some(row)) = (weak.upgrade(), btn_weak.upgrade()) {
                    sidebar.open_menu_for_row(&user_menu, &row, Some((x, y)));
                }
            });
            button.add_controller(secondary);
        }

        // Keyboard Menu / Shift+F10: open context menu at row center.
        {
            let keys = gtk4::EventControllerKey::new();
            let weak = self.downgrade();
            let btn_weak = button.downgrade();
            let user_menu = user.clone();
            keys.connect_key_pressed(move |_, key, _, mods| {
                if !crate::pages::home::is_menu_key(key, mods) {
                    return glib::Propagation::Proceed;
                }
                if let (Some(sidebar), Some(row)) = (weak.upgrade(), btn_weak.upgrade()) {
                    sidebar.open_menu_for_row(&user_menu, &row, None);
                }
                glib::Propagation::Stop
            });
            button.add_controller(keys);
        }

        if !user.face.is_empty() {
            let url = crate::cover_cache::avatar_url(&user.face);
            let weak = avatar.downgrade();
            cache.request_once(&url, move |texture| {
                if let (Some(avatar), Some(texture)) = (weak.upgrade(), texture) {
                    crate::cover_cache::set_avatar_image(&avatar, texture);
                }
            });
        }

        button
    }

    fn open_menu_for_row(&self, user: &DynLiveUser, row: &gtk4::Button, point: Option<(f64, f64)>) {
        let imp = self.imp();
        *imp.menu_target.borrow_mut() = Some(user.clone());
        let hooks = imp.tab_open.borrow().clone();
        let (has_tab_open, can_replace) = hooks
            .as_ref()
            .map_or((false, false), |h| (true, h.can_replace_active()));
        let has_space = i64::try_from(user.mid).is_ok_and(|m| m > 0);
        populate_menu_model(&imp.menu_model, has_tab_open, can_replace, has_space);
        if imp.menu_model.n_items() == 0 {
            *imp.menu_target.borrow_mut() = None;
            return;
        }

        let popover = if let Some(popover) = imp.popover.borrow().clone() {
            popover
        } else {
            let popover = gtk4::PopoverMenu::from_model(Some(&imp.menu_model));
            popover.set_has_arrow(false);
            popover.set_halign(gtk4::Align::Start);
            popover.set_parent(self);
            *imp.popover.borrow_mut() = Some(popover.clone());
            popover
        };
        let (rx, ry) =
            point.unwrap_or_else(|| (f64::from(row.width()) / 2.0, f64::from(row.height()) / 2.0));
        let (x, y) = row
            .compute_point(self, &gtk4::graphene::Point::new(rx as f32, ry as f32))
            .map(|p| (p.x().round() as i32, p.y().round() as i32))
            .unwrap_or((self.width() / 2, self.height() / 2));
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x, y, 1, 1)));
        popover.popup();
    }

    #[cfg(test)]
    pub(crate) fn test_rows(&self) -> Vec<gtk4::Button> {
        self.imp().rows.borrow().clone()
    }

    #[cfg(test)]
    pub(crate) fn test_card(&self) -> gtk4::Box {
        self.imp().card.get().expect("card").clone()
    }

    #[cfg(test)]
    pub(crate) fn test_scrolled(&self) -> gtk4::ScrolledWindow {
        self.imp().scrolled.get().expect("scrolled").clone()
    }

    #[cfg(test)]
    pub(crate) fn test_count_label(&self) -> String {
        self.imp()
            .count_label
            .get()
            .map_or_else(String::new, |l| l.label().to_string())
    }

    #[cfg(test)]
    pub(crate) fn test_open_menu_for_index(&self, index: usize) {
        let user = self.imp().users.borrow()[index].clone();
        let row = self.imp().rows.borrow()[index].clone();
        self.open_menu_for_row(&user, &row, None);
    }

    #[cfg(test)]
    pub(crate) fn test_menu_labels(&self) -> Vec<String> {
        let model = &self.imp().menu_model;
        let mut out = Vec::new();
        for i in 0..model.n_items() {
            if let Some(section) = model.item_link(i, gio::MENU_LINK_SECTION) {
                for j in 0..section.n_items() {
                    if let Some(label) = section
                        .item_attribute_value(j, gio::MENU_ATTRIBUTE_LABEL, None)
                        .and_then(|v| v.get::<String>())
                    {
                        out.push(label);
                    }
                }
            }
        }
        out
    }

    #[cfg(test)]
    pub(crate) fn test_popover_weak(&self) -> Option<glib::WeakRef<gtk4::PopoverMenu>> {
        self.imp().popover.borrow().as_ref().map(|p| p.downgrade())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_subtitle_and_tooltip_handle_blank_title() {
        assert_eq!(row_subtitle("  今晚打游戏  "), "今晚打游戏");
        assert_eq!(row_subtitle(""), "正在直播");
        assert_eq!(row_subtitle("   "), "正在直播");
        assert_eq!(row_tooltip(" 主播甲 ", "  标题  "), "主播甲\n标题");
        assert_eq!(row_tooltip("主播乙", "  "), "主播乙");
    }

    #[test]
    fn populate_menu_model_respects_replace_and_space_flags() {
        let labels = |menu: &gio::Menu| {
            let mut out = Vec::new();
            for i in 0..menu.n_items() {
                if let Some(section) = menu.item_link(i, gio::MENU_LINK_SECTION) {
                    for j in 0..section.n_items() {
                        if let Some(label) = section
                            .item_attribute_value(j, gio::MENU_ATTRIBUTE_LABEL, None)
                            .and_then(|v| v.get::<String>())
                        {
                            out.push(label);
                        }
                    }
                }
            }
            out
        };
        let menu = gio::Menu::new();
        populate_menu_model(&menu, true, true, true);
        assert_eq!(
            labels(&menu),
            vec![
                crate::tab_open::LABEL_OPEN_BG,
                crate::tab_open::LABEL_REPLACE_ACTIVE,
                "前往 TA 的空间"
            ]
        );
        populate_menu_model(&menu, true, false, true);
        assert_eq!(
            labels(&menu),
            vec![crate::tab_open::LABEL_OPEN_BG, "前往 TA 的空间"]
        );
        populate_menu_model(&menu, true, true, false);
        assert_eq!(
            labels(&menu),
            vec![
                crate::tab_open::LABEL_OPEN_BG,
                crate::tab_open::LABEL_REPLACE_ACTIVE
            ]
        );
        populate_menu_model(&menu, false, false, true);
        assert_eq!(labels(&menu), vec!["前往 TA 的空间"]);
        populate_menu_model(&menu, false, false, false);
        assert!(labels(&menu).is_empty());
    }

    fn sample_user(i: u64, title: &str) -> DynLiveUser {
        DynLiveUser {
            mid: 1000 + i,
            uname: format!("主播{i}"),
            face: String::new(),
            room_id: 50000 + i,
            title: title.to_owned(),
        }
    }

    fn collect_labels(widget: &gtk4::Widget, out: &mut Vec<String>) {
        if widget.is::<adw::Avatar>() {
            return;
        }
        if let Some(label) = widget.downcast_ref::<gtk4::Label>() {
            out.push(label.label().to_string());
        }
        let mut child = widget.first_child();
        while let Some(c) = child {
            collect_labels(&c, out);
            child = c.next_sibling();
        }
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 1440x900x24' cargo test -p bilinux dyn_live_sidebar_widget_checks -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn dyn_live_sidebar_widget_checks() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::time::{Duration, Instant};

        use crate::app_coordinator::AppCoordinator;
        use crate::player_tabs::TabKey;

        let criticals_or_warnings = Arc::new(AtomicU32::new(0));
        {
            let count = Arc::clone(&criticals_or_warnings);
            glib::log_set_writer_func(move |level, fields| {
                if matches!(level, glib::LogLevel::Critical | glib::LogLevel::Warning) {
                    let msg = fields
                        .iter()
                        .find(|f| f.key() == "MESSAGE")
                        .and_then(|f| f.value_str())
                        .unwrap_or("");
                    if !msg.contains("gdk_frame_timings_submitted")
                        && !msg.contains("No IM module matching")
                    {
                        count.fetch_add(1, Ordering::Relaxed);
                    }
                }
                glib::log_writer_default(level, fields)
            });
        }

        adw::init().expect("display");
        crate::theme::install();

        let app = adw::Application::builder()
            .application_id("io.github._12331ms.Bilinux.DynLiveSidebarTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).expect("register app");
        let sentinel = gtk4::Window::builder().application(&app).build();
        let coord = AppCoordinator::new(
            &app,
            Duration::from_secs(60),
            "no".to_owned(),
            crate::VideoPath::Offload,
        )
        .expect("coordinator");
        let toasts = adw::ToastOverlay::new();
        let hooks = TabOpenHooks::for_main(&coord, &toasts);
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);

        let sidebar = DynLiveSidebar::new(Some(hooks.clone()));
        assert!(sidebar.is_empty());
        assert_eq!(sidebar.count(), 0);
        assert_eq!(sidebar.test_count_label(), "0");

        let holder = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        holder.append(&sidebar);
        toasts.set_child(Some(&holder));
        let win = adw::ApplicationWindow::builder()
            .application(&app)
            .decorated(false)
            .default_width(600)
            .default_height(520)
            .content(&toasts)
            .build();
        win.present();

        let pump = |ms: u64| {
            let ctx = glib::MainContext::default();
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        pump(100);

        // Short list (3 rows): hugs content height, no internal scroll overflow, fallback subtitle works.
        let short_users = DynLiveUsers {
            count: 5,
            items: vec![
                sample_user(1, "今晚打游戏"),
                sample_user(2, "   "),
                DynLiveUser {
                    mid: 0,
                    uname: "无空间主播".into(),
                    face: String::new(),
                    room_id: 50003,
                    title: "聊会儿".into(),
                },
            ],
        };
        sidebar.set_items(&short_users, &cache);
        pump(100);

        assert!(!sidebar.is_empty());
        assert_eq!(sidebar.count(), 5);
        assert_eq!(sidebar.test_count_label(), "5");
        assert_eq!(sidebar.test_rows().len(), 3);

        let mut row0_labels = Vec::new();
        collect_labels(sidebar.test_rows()[0].upcast_ref(), &mut row0_labels);
        assert_eq!(row0_labels, vec!["主播1", "今晚打游戏"]);
        assert_eq!(
            sidebar.test_rows()[0].tooltip_text().as_deref(),
            Some("主播1\n今晚打游戏")
        );

        let mut row1_labels = Vec::new();
        collect_labels(sidebar.test_rows()[1].upcast_ref(), &mut row1_labels);
        assert_eq!(row1_labels, vec!["主播2", "正在直播"]);
        assert_eq!(
            sidebar.test_rows()[1].tooltip_text().as_deref(),
            Some("主播2")
        );

        let card_short_h = sidebar.test_card().height();
        assert!(
            card_short_h > 0 && card_short_h < 360,
            "short list card should hug content height, got {card_short_h} in 520px window"
        );
        let vadj = sidebar.test_scrolled().vadjustment();
        assert!(
            vadj.upper() <= vadj.page_size() + 1.0,
            "short list should not overflow scroll: upper={} page={}",
            vadj.upper(),
            vadj.page_size()
        );

        // Long list (30 rows): caps at window height, scrolls internally, and
        // produces 0 idle paints over 1.2s once settled.
        let long_users = DynLiveUsers {
            count: 30,
            items: (1..=30).map(|i| sample_user(i, "直播间标题")).collect(),
        };
        sidebar.set_items(&long_users, &cache);
        pump(250);
        let card_long_h = sidebar.test_card().height();
        assert!(
            card_long_h <= 520 && card_long_h > card_short_h,
            "long list card should cap within window height: short={card_short_h} long={card_long_h}"
        );
        let vadj = sidebar.test_scrolled().vadjustment();
        assert!(
            vadj.upper() > vadj.page_size() + 100.0,
            "long list must scroll internally: upper={} page={}",
            vadj.upper(),
            vadj.page_size()
        );
        let paints = Rc::new(Cell::new(0u32));
        if let Some(fc) = win.frame_clock() {
            let paints = Rc::clone(&paints);
            fc.connect_after_paint(move |_| paints.set(paints.get() + 1));
        }
        pump(1200);
        assert_eq!(
            paints.get(),
            0,
            "idle DynLiveSidebar must produce 0 paints over 1.2s"
        );

        // Restore short_users for left-click, context menu, and middle-click checks.
        sidebar.set_items(&short_users, &cache);
        pump(100);

        // Left click emits room-activated(u64).
        let activated = Rc::new(RefCell::new(Vec::<u64>::new()));
        {
            let activated = Rc::clone(&activated);
            sidebar.connect_room_activated(move |_, room_id| activated.borrow_mut().push(room_id));
        }
        let spaces = Rc::new(RefCell::new(Vec::<(i64, String)>::new()));
        {
            let spaces = Rc::clone(&spaces);
            sidebar.connect_space_activated(move |_, mid, name| {
                spaces.borrow_mut().push((mid, name.to_owned()));
            });
        }
        sidebar.test_rows()[0].emit_clicked();
        assert_eq!(*activated.borrow(), vec![50001]);

        // Context menu without active player tab: open-bg + open-space (no replace-active).
        sidebar.test_open_menu_for_index(0);
        pump(40);
        assert_eq!(
            sidebar.test_menu_labels(),
            vec![crate::tab_open::LABEL_OPEN_BG, "前往 TA 的空间"]
        );
        // Trigger open-bg and open-space via action group.
        sidebar
            .activate_action("dyn-live.open-bg", None)
            .expect("open-bg");
        assert_eq!(
            coord.pending_background_keys(),
            vec![TabKey::Live { room_id: 50001 }]
        );
        sidebar
            .activate_action("dyn-live.open-space", None)
            .expect("open-space");
        assert_eq!(*spaces.borrow(), vec![(1001, "主播1".to_owned())]);

        // Row with mid == 0 omits "前往 TA 的空间".
        sidebar.test_open_menu_for_index(2);
        pump(40);
        assert_eq!(
            sidebar.test_menu_labels(),
            vec![crate::tab_open::LABEL_OPEN_BG]
        );
        if let Some(p) = sidebar.imp().popover.borrow().as_ref() {
            assert!(!p.has_arrow(), "popover must be arrowless");
            p.popdown();
        }
        pump(60);

        // Real middle-click via xdotool when available (row 1 -> room 50002).
        if std::process::Command::new("xdotool")
            .arg("--version")
            .output()
            .is_ok()
        {
            let row1 = sidebar.test_rows()[1].clone();
            if let Some(pt) = row1.compute_point(
                &win,
                &gtk4::graphene::Point::new(row1.width() as f32 / 2.0, row1.height() as f32 / 2.0),
            ) {
                let _ = std::process::Command::new("xdotool")
                    .args([
                        "mousemove",
                        &(pt.x().round() as i32).to_string(),
                        &(pt.y().round() as i32).to_string(),
                    ])
                    .status();
                let _ = std::process::Command::new("xdotool")
                    .args(["mousedown", "2"])
                    .status();
                let _ = std::process::Command::new("xdotool")
                    .args(["mouseup", "2"])
                    .status();
                pump(80);
                assert!(
                    coord
                        .pending_background_keys()
                        .contains(&TabKey::Live { room_id: 50002 }),
                    "middle click must queue background live tab"
                );
            }
        }

        // Zero strong cycles on drop / dispose.
        let weak_sidebar = sidebar.downgrade();
        let weak_popover = sidebar.test_popover_weak().expect("popover materialized");
        holder.remove(&sidebar);
        drop(sidebar);
        win.close();
        pump(100);
        assert!(
            weak_sidebar.upgrade().is_none(),
            "DynLiveSidebar must drop cleanly with zero cycles"
        );
        assert!(
            weak_popover.upgrade().is_none(),
            "DynLiveSidebar PopoverMenu must drop cleanly"
        );
        sentinel.destroy();
        drop(coord);
        pump(40);
        assert_eq!(
            criticals_or_warnings.load(Ordering::Relaxed),
            0,
            "DynLiveSidebar must emit zero GTK warnings/criticals"
        );
    }
}
