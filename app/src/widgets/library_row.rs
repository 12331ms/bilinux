//! Shared 106 px library list row: optional leading checkbox, 160×90 rounded
//! cover overlay with duration pill and an optional bottom-left type badge,
//! two-line title + two caption lines (the first with an optional leading
//! icon), and a 32×32 flat trailing icon button or a caller-supplied
//! trailing control. No card background, no separators, and no CSS animation
//! (zero paints at rest).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib};

use crate::cover_cache::CoverCache;
use crate::feed_model::{cover_size, format_duration};
use crate::player_tabs::TabSpec;
use crate::tab_open::TabOpenHooks;
use crate::theme;
use crate::widgets::cover_picture::CoverPicture;

const COVER_W: i32 = 160;
const COVER_H: i32 = COVER_W * 9 / 16;
/// Caption line 1 leading icon, logical px.
const SUB_ICON_SIZE: i32 = 12;

mod imp {
    use super::*;

    pub struct LibraryRow {
        pub(super) check: gtk4::CheckButton,
        pub(super) cover_overlay: gtk4::Overlay,
        pub(super) cover: CoverPicture,
        pub(super) duration_badge: gtk4::Label,
        pub(super) type_badge: gtk4::Box,
        pub(super) type_badge_icon: gtk4::Image,
        pub(super) type_badge_label: gtk4::Label,
        pub(super) progress_bar: gtk4::ProgressBar,
        pub(super) title: gtk4::Label,
        /// Caption line 1: `sub1_icon` + `sub1`. Shown and hidden as a
        /// whole, so a hidden line takes no spacing in the text column.
        pub(super) sub1_line: gtk4::Box,
        pub(super) sub1_icon: gtk4::Image,
        pub(super) sub1: gtk4::Label,
        pub(super) sub2: gtk4::Label,
        pub(super) action_btn: gtk4::Button,
        /// Caller-supplied trailing control; replaces `action_btn`.
        pub(super) custom_tail: RefCell<Option<gtk4::Widget>>,
        pub(super) request_url: RefCell<Option<String>>,
        pub(super) action_allowed: Cell<bool>,
        pub(super) bound_tab: RefCell<Option<TabSpec>>,
        pub(super) tab_disabled: Cell<bool>,
        pub(super) tab_open: RefCell<Option<TabOpenHooks>>,
        pub(super) menu_model: gio::Menu,
        pub(super) popover: RefCell<Option<gtk4::PopoverMenu>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LibraryRow {
        type ParentType = gtk4::Box;
        type Type = super::LibraryRow;
        const NAME: &'static str = "BilinuxLibraryRow";

        fn new() -> Self {
            let check = gtk4::CheckButton::builder()
                .valign(gtk4::Align::Center)
                .visible(false)
                .can_target(false)
                .can_focus(false)
                .build();

            let cover = CoverPicture::new();
            cover.set_fixed_size(COVER_W, COVER_H);
            cover.set_radius(10.0);
            cover.set_hexpand(false);
            cover.set_vexpand(false);
            cover.add_css_class("bilinux-cover");

            let duration_badge = gtk4::Label::builder()
                .css_classes(["bilinux-duration"])
                .halign(gtk4::Align::End)
                .valign(gtk4::Align::End)
                .margin_end(6)
                .margin_bottom(6)
                .visible(false)
                .build();

            let type_badge_icon = gtk4::Image::builder().pixel_size(12).visible(false).build();
            let type_badge_label = gtk4::Label::new(None);
            let type_badge = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(3)
                .css_classes(["bilinux-duration", theme::LIBRARY_TYPE_BADGE])
                .halign(gtk4::Align::Start)
                .valign(gtk4::Align::End)
                .margin_start(6)
                .margin_bottom(6)
                .visible(false)
                .build();
            type_badge.append(&type_badge_icon);
            type_badge.append(&type_badge_label);

            let progress_bar = gtk4::ProgressBar::builder()
                .css_classes([theme::LIBRARY_PROGRESS])
                .valign(gtk4::Align::End)
                .hexpand(true)
                .can_target(false)
                .can_focus(false)
                .visible(false)
                .build();

            let cover_overlay = gtk4::Overlay::new();
            cover_overlay.set_size_request(COVER_W, COVER_H);
            cover_overlay.set_hexpand(false);
            cover_overlay.set_vexpand(false);
            cover_overlay.set_valign(gtk4::Align::Center);
            cover_overlay.set_child(Some(&cover));
            cover_overlay.add_css_class(theme::LIBRARY_COVER_WRAP);
            cover_overlay.set_overflow(gtk4::Overflow::Hidden);
            cover_overlay.add_overlay(&duration_badge);
            cover_overlay.add_overlay(&type_badge);
            cover_overlay.add_overlay(&progress_bar);

            let title = gtk4::Label::builder()
                .wrap(true)
                .lines(2)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .hexpand(true)
                .css_classes([theme::LIBRARY_TITLE])
                .build();
            let sub1_icon = gtk4::Image::builder()
                .pixel_size(SUB_ICON_SIZE)
                .valign(gtk4::Align::Center)
                .css_classes(["dim-label"])
                .visible(false)
                .build();
            let sub1 = gtk4::Label::builder()
                .single_line_mode(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .hexpand(true)
                .css_classes(["caption", "dim-label"])
                .build();
            let sub1_line = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(4)
                .visible(false)
                .build();
            sub1_line.append(&sub1_icon);
            sub1_line.append(&sub1);
            let sub2 = gtk4::Label::builder()
                .single_line_mode(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .hexpand(true)
                .css_classes(["caption", "dim-label"])
                .visible(false)
                .build();

            let action_btn = gtk4::Button::builder()
                .css_classes(["flat", theme::LIBRARY_ACTION])
                .valign(gtk4::Align::Center)
                .visible(false)
                .build();

            Self {
                check,
                cover_overlay,
                cover,
                duration_badge,
                type_badge,
                type_badge_icon,
                type_badge_label,
                progress_bar,
                title,
                sub1_line,
                sub1_icon,
                sub1,
                sub2,
                action_btn,
                custom_tail: RefCell::new(None),
                request_url: RefCell::new(None),
                action_allowed: Cell::new(false),
                bound_tab: RefCell::new(None),
                tab_disabled: Cell::new(false),
                tab_open: RefCell::new(None),
                menu_model: gio::Menu::new(),
                popover: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for LibraryRow {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("action-clicked")
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            theme::install();
            crate::pages::home::install_css();

            let text_box = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .margin_top(2)
                .valign(gtk4::Align::Start)
                .hexpand(true)
                .build();
            text_box.append(&self.title);
            text_box.append(&self.sub1_line);
            text_box.append(&self.sub2);

            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Horizontal);
            obj.set_spacing(12);
            obj.add_css_class(theme::LIBRARY_ROW);
            obj.append(&self.check);
            obj.append(&self.cover_overlay);
            obj.append(&text_box);
            obj.append(&self.action_btn);

            let weak = obj.downgrade();
            self.action_btn.connect_clicked(move |_| {
                if let Some(row) = weak.upgrade() {
                    row.emit_by_name::<()>("action-clicked", &[]);
                }
            });
        }

        fn dispose(&self) {
            if let Some(popover) = self.popover.borrow_mut().take() {
                popover.popdown();
                if popover.parent().is_some() {
                    popover.unparent();
                }
            }
        }
    }

    impl WidgetImpl for LibraryRow {}
    impl BoxImpl for LibraryRow {}
}

glib::wrapper! {
    pub struct LibraryRow(ObjectSubclass<imp::LibraryRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl LibraryRow {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn connect_action_clicked<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("action-clicked", false, move |values| {
            let row = values[0].get::<LibraryRow>().expect("library row arg");
            f(&row);
            None
        })
    }

    pub fn set_cover(&self, raw_cover: &str, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        if raw_cover.is_empty() {
            imp.cover.set_texture(None);
            *imp.request_url.borrow_mut() = None;
            return;
        }
        let scale = crate::cover_cache::widget_scale(self);
        let (rw, rh) = cover_size(COVER_W, scale);
        let url = bili_api::cover_url(raw_cover, rw, rh);
        if imp.request_url.borrow().as_deref() == Some(&url) {
            return;
        }
        imp.cover.set_texture(None);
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
                    row.imp().cover.set_texture(Some(texture));
                }
            },
        );
    }

    pub fn set_duration(&self, secs: i64) {
        let badge = &self.imp().duration_badge;
        if secs > 0 {
            let clamped = u32::try_from(secs).unwrap_or(u32::MAX);
            super::set_label_if_changed(badge, &format_duration(clamped));
            badge.set_visible(true);
        } else {
            super::set_label_if_changed(badge, "");
            badge.set_visible(false);
        }
    }

    pub fn set_texts(&self, title: &str, sub1: Option<&str>, sub2: &str) {
        let imp = self.imp();
        super::set_label_if_changed(&imp.title, title);
        match sub1.filter(|s| !s.is_empty()) {
            Some(s) => {
                super::set_label_if_changed(&imp.sub1, s);
                imp.sub1_line.set_visible(true);
            }
            None => {
                super::set_label_if_changed(&imp.sub1, "");
                imp.sub1_line.set_visible(false);
            }
        }
        if sub2.is_empty() {
            super::set_label_if_changed(&imp.sub2, "");
            imp.sub2.set_visible(false);
        } else {
            super::set_label_if_changed(&imp.sub2, sub2);
            imp.sub2.set_visible(true);
        }
    }

    /// Symbolic icon in front of caption line 1 (the private-folder lock);
    /// `None` hides it. It belongs to the line, so it is hidden whenever
    /// [`Self::set_texts`] hides line 1.
    pub fn set_sub1_icon(&self, icon_name: Option<&str>) {
        let icon = &self.imp().sub1_icon;
        icon.set_icon_name(icon_name);
        icon.set_visible(icon_name.is_some());
    }

    /// Text badge at the cover's bottom-left (「收藏夹」/「合集」); `None`
    /// hides it. `accent` gives it the accent fill, like the 「合集」 tag
    /// of `CollectionCard`.
    pub fn set_type_badge(&self, text: Option<&str>, accent: bool) {
        self.set_type_badge_with_icon(None, text, accent);
    }

    pub fn set_type_badge_with_icon(
        &self,
        icon_name: Option<&str>,
        text: Option<&str>,
        accent: bool,
    ) {
        let badge = &self.imp().type_badge;
        let text = text.filter(|t| !t.is_empty());
        let imp = self.imp();
        super::set_label_if_changed(&imp.type_badge_label, text.unwrap_or(""));
        imp.type_badge_icon.set_icon_name(icon_name);
        imp.type_badge_icon
            .set_visible(icon_name.is_some() && text.is_some());
        badge.set_visible(text.is_some());
        if accent && text.is_some() {
            badge.add_css_class(theme::DYN_BADGE_LIVE);
        } else {
            badge.remove_css_class(theme::DYN_BADGE_LIVE);
        }
    }

    pub fn set_progress(&self, fraction: Option<f64>) {
        let progress = &self.imp().progress_bar;
        if let Some(fraction) = fraction.filter(|value| value.is_finite()) {
            progress.set_fraction(fraction.clamp(0.0, 1.0));
            progress.set_visible(true);
        } else {
            progress.set_fraction(0.0);
            progress.set_visible(false);
        }
    }

    pub fn set_invalid(&self, invalid: bool) {
        if invalid {
            self.add_css_class(theme::LIBRARY_ROW_INVALID);
        } else {
            self.remove_css_class(theme::LIBRARY_ROW_INVALID);
        }
    }

    pub fn set_check_mode(&self, selecting: bool, checked: bool) {
        let imp = self.imp();
        imp.check.set_visible(selecting);
        imp.check.set_active(selecting && checked);
        if selecting && checked {
            self.add_css_class(theme::LIBRARY_ROW_SELECTED);
        } else {
            self.remove_css_class(theme::LIBRARY_ROW_SELECTED);
        }
    }

    /// The built-in trailing icon button. It stays hidden while a custom
    /// tail is attached: a row has one trailing control.
    pub fn set_action(&self, visible: bool, icon_name: &str, tooltip: &str, sensitive: bool) {
        let imp = self.imp();
        let visible = visible && imp.custom_tail.borrow().is_none();
        imp.action_allowed.set(visible);
        imp.action_btn.set_icon_name(icon_name);
        imp.action_btn
            .set_tooltip_text((!tooltip.is_empty()).then_some(tooltip));
        imp.action_btn.set_visible(visible);
        imp.action_btn.set_sensitive(visible && sensitive);
    }

    pub fn set_action_busy(&self, busy: bool) {
        let imp = self.imp();
        imp.action_btn
            .set_sensitive(imp.action_allowed.get() && !busy);
    }

    /// Put `tail` in the trailing slot instead of the built-in icon button
    /// (a row's overflow `MenuButton`); `None` takes it out again. The
    /// list factory attaches it once at setup: [`Self::unbind`] leaves it
    /// in place, so it travels with the recycled row.
    pub fn set_custom_tail(&self, tail: Option<&gtk4::Widget>) {
        let imp = self.imp();
        let old = imp.custom_tail.take();
        if let Some(old) = old {
            self.remove(&old);
        }
        let Some(tail) = tail else {
            return;
        };
        tail.set_valign(gtk4::Align::Center);
        self.append(tail);
        imp.action_allowed.set(false);
        imp.action_btn.set_visible(false);
        *imp.custom_tail.borrow_mut() = Some(tail.clone());
    }

    /// The control attached with [`Self::set_custom_tail`].
    pub fn custom_tail(&self) -> Option<gtk4::Widget> {
        self.imp().custom_tail.borrow().clone()
    }

    /// Enable right-click tab-open menu and middle-click background open on
    /// this row (idempotent; attached once in `SignalListItemFactory::setup`).
    pub fn set_tab_open(&self, hooks: TabOpenHooks) {
        let imp = self.imp();
        if imp.tab_open.borrow().is_some() {
            return;
        }
        *imp.tab_open.borrow_mut() = Some(hooks.clone());

        let group = gio::SimpleActionGroup::new();
        {
            let action = gio::SimpleAction::new("open-bg", None);
            let weak = self.downgrade();
            let hooks = hooks.clone();
            action.connect_activate(move |_, _| {
                if let Some(row) = weak.upgrade()
                    && !row.imp().tab_disabled.get()
                    && let Some(spec) = row.imp().bound_tab.borrow().clone()
                {
                    hooks.open_background(spec);
                }
            });
            group.add_action(&action);
        }
        {
            let action = gio::SimpleAction::new("replace-active", None);
            let weak = self.downgrade();
            let hooks = hooks.clone();
            action.connect_activate(move |_, _| {
                if let Some(row) = weak.upgrade()
                    && !row.imp().tab_disabled.get()
                    && let Some(spec) = row.imp().bound_tab.borrow().clone()
                {
                    hooks.replace_active(spec);
                }
            });
            group.add_action(&action);
        }
        self.insert_action_group("lib-row", Some(&group));

        let click = gtk4::GestureClick::new();
        click.set_button(gdk::BUTTON_SECONDARY);
        click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let weak = self.downgrade();
            click.connect_pressed(move |gesture, _, x, y| {
                let Some(row) = weak.upgrade() else {
                    return;
                };
                if row.imp().tab_disabled.get()
                    || row.imp().bound_tab.borrow().is_none()
                    || row.point_in_tail(x, y)
                {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                    return;
                }
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                row.popup_tab_menu(Some((x, y)));
            });
        }
        self.add_controller(click);

        let weak_guard = self.downgrade();
        let weak_fire = self.downgrade();
        crate::tab_open::install_middle_click_at(
            self,
            move |x, y| {
                weak_guard.upgrade().is_some_and(|row| {
                    !row.imp().tab_disabled.get()
                        && row.imp().bound_tab.borrow().is_some()
                        && !row.point_in_tail(x, y)
                })
            },
            move || {
                if let Some(row) = weak_fire.upgrade()
                    && !row.imp().tab_disabled.get()
                    && let Some(spec) = row.imp().bound_tab.borrow().clone()
                {
                    hooks.open_background(spec);
                }
            },
        );
    }

    pub fn set_bound_tab(&self, spec: Option<TabSpec>) {
        let imp = self.imp();
        if let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
        *imp.bound_tab.borrow_mut() = spec;
    }

    pub fn set_tab_disabled(&self, disabled: bool) {
        let imp = self.imp();
        imp.tab_disabled.set(disabled);
        if disabled && let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
    }

    pub fn popup_tab_menu(&self, at: Option<(f64, f64)>) {
        let imp = self.imp();
        if imp.tab_disabled.get() || imp.bound_tab.borrow().is_none() {
            return;
        }
        let Some(hooks) = imp.tab_open.borrow().clone() else {
            return;
        };
        imp.menu_model.remove_all();
        crate::tab_open::append_tab_menu_section(
            &imp.menu_model,
            "lib-row",
            hooks.can_replace_active(),
        );
        let popover = imp
            .popover
            .borrow_mut()
            .get_or_insert_with(|| {
                let popover = gtk4::PopoverMenu::from_model(Some(&imp.menu_model));
                popover.set_has_arrow(false);
                popover.set_halign(gtk4::Align::Start);
                popover.set_parent(self);
                popover
            })
            .clone();
        let (x, y) = at.unwrap_or((
            f64::from(self.width()) / 2.0,
            f64::from(self.height()) / 2.0,
        ));
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.popup();
    }

    fn point_in_tail(&self, x: f64, y: f64) -> bool {
        let Some(picked) = self.pick(x, y, gtk4::PickFlags::DEFAULT) else {
            return false;
        };
        let imp = self.imp();
        if imp.action_btn.is_visible()
            && (picked == *imp.action_btn.upcast_ref::<gtk4::Widget>()
                || picked.is_ancestor(&imp.action_btn))
        {
            return true;
        }
        if let Some(tail) = imp.custom_tail.borrow().as_ref()
            && tail.is_visible()
            && (picked == *tail || picked.is_ancestor(tail))
        {
            return true;
        }
        false
    }

    #[cfg(test)]
    pub(crate) fn test_parts(&self) -> (gtk4::CheckButton, gtk4::Label, gtk4::Button) {
        let imp = self.imp();
        (imp.check.clone(), imp.title.clone(), imp.action_btn.clone())
    }

    #[cfg(test)]
    pub(crate) fn test_progress_bar(&self) -> gtk4::ProgressBar {
        self.imp().progress_bar.clone()
    }

    #[cfg(test)]
    pub(crate) fn test_cover_overlay(&self) -> gtk4::Overlay {
        self.imp().cover_overlay.clone()
    }

    /// Caption line 1 (the box holding the icon and the label), its icon
    /// and label, caption line 2, and the cover's type badge.
    #[cfg(test)]
    pub(crate) fn test_captions(&self) -> TestCaptions {
        let imp = self.imp();
        TestCaptions {
            sub1: imp.sub1.clone(),
            sub2: imp.sub2.clone(),
            type_badge: imp.type_badge_label.clone(),
            type_badge_icon: imp.type_badge_icon.clone(),
        }
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        *imp.request_url.borrow_mut() = None;
        imp.action_allowed.set(false);
        imp.cover.set_texture(None);
        super::set_label_if_changed(&imp.duration_badge, "");
        imp.duration_badge.set_visible(false);
        super::set_label_if_changed(&imp.type_badge_label, "");
        imp.type_badge_icon.set_icon_name(None);
        imp.type_badge_icon.set_visible(false);
        imp.type_badge.set_visible(false);
        imp.type_badge.remove_css_class(theme::DYN_BADGE_LIVE);
        imp.progress_bar.set_fraction(0.0);
        imp.progress_bar.set_visible(false);
        super::set_label_if_changed(&imp.title, "");
        super::set_label_if_changed(&imp.sub1, "");
        imp.sub1_line.set_visible(false);
        imp.sub1_icon.set_icon_name(None);
        imp.sub1_icon.set_visible(false);
        super::set_label_if_changed(&imp.sub2, "");
        imp.sub2.set_visible(false);
        imp.check.set_active(false);
        imp.check.set_visible(false);
        imp.action_btn.set_visible(false);
        imp.action_btn.set_sensitive(true);
        self.remove_css_class(theme::LIBRARY_ROW_SELECTED);
        self.remove_css_class(theme::LIBRARY_ROW_INVALID);
        *imp.bound_tab.borrow_mut() = None;
        imp.tab_disabled.set(false);
        if let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
    }
}

impl Default for LibraryRow {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
pub(crate) struct TestCaptions {
    pub sub1: gtk4::Label,
    pub sub2: gtk4::Label,
    pub type_badge: gtk4::Label,
    pub type_badge_icon: gtk4::Image,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    use libadwaita as adw;

    use crate::VideoPath;
    use crate::app_coordinator::AppCoordinator;
    use crate::player_tabs::{TabKey, TabMeta, TabTarget};

    fn sample_spec(bvid: &str) -> TabSpec {
        TabSpec {
            key: TabKey::Archive {
                bvid: bvid.to_owned(),
                aid: 0,
            },
            target: TabTarget::Archive {
                bvid: bvid.to_owned(),
                aid: 0,
                cid: None,
            },
            meta: TabMeta {
                title: "测试视频".into(),
                subtitle: "UP".into(),
                cover_url: String::new(),
                is_live: false,
            },
        }
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn library_row_tab_open_widget_checks() {
        let criticals = Arc::new(AtomicU32::new(0));
        {
            let criticals = Arc::clone(&criticals);
            glib::log_set_writer_func(move |level, fields| {
                if level == glib::LogLevel::Critical {
                    criticals.fetch_add(1, Ordering::Relaxed);
                }
                glib::log_writer_default(level, fields)
            });
        }

        adw::init().expect("display");
        crate::theme::install();
        let app = adw::Application::builder()
            .application_id("io.github._12331ms.Bilinux.LibraryRowTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).expect("register app");
        let sentinel = gtk4::Window::builder().application(&app).build();
        let coord = AppCoordinator::new(
            &app,
            Duration::from_secs(60),
            "no".to_owned(),
            VideoPath::Offload,
        )
        .expect("coordinator");
        let toasts = adw::ToastOverlay::new();
        let hooks = TabOpenHooks::for_main(&coord, &toasts);

        let row = LibraryRow::new();
        row.set_texts("测试标题", Some("作者"), "刚刚");
        row.set_action(true, crate::icons::STAR_FILL, "取消收藏", true);
        row.set_tab_open(hooks);
        row.set_bound_tab(Some(sample_spec("BV1GJ411x7h7")));

        let weak_row = row.downgrade();
        let holder = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        holder.append(&row);
        toasts.set_child(Some(&holder));
        let win = adw::ApplicationWindow::builder()
            .application(&app)
            .decorated(false)
            .default_width(640)
            .default_height(200)
            .content(&toasts)
            .build();
        win.present();

        let pump = |ms: u64| {
            let ctx = glib::MainContext::default();
            let end = std::time::Instant::now() + Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        pump(100);

        // Trailing action button is excluded from row right-click and middle-click.
        let (_, _, action_btn) = row.test_parts();
        let btn_pt = action_btn
            .compute_point(
                &row,
                &gtk4::graphene::Point::new(
                    action_btn.width() as f32 / 2.0,
                    action_btn.height() as f32 / 2.0,
                ),
            )
            .expect("action button point");
        assert!(row.point_in_tail(f64::from(btn_pt.x()), f64::from(btn_pt.y())));
        assert!(!row.point_in_tail(24.0, f64::from(row.height()) / 2.0));

        if std::process::Command::new("xdotool")
            .arg("--version")
            .output()
            .is_ok()
            && let Some(btn_win_pt) = action_btn.compute_point(
                &win,
                &gtk4::graphene::Point::new(
                    action_btn.width() as f32 / 2.0,
                    action_btn.height() as f32 / 2.0,
                ),
            )
        {
            let _ = std::process::Command::new("xdotool")
                .args([
                    "mousemove",
                    &(btn_win_pt.x().round() as i32).to_string(),
                    &(btn_win_pt.y().round() as i32).to_string(),
                ])
                .status();
            let _ = std::process::Command::new("xdotool")
                .args(["mousedown", "2"])
                .status();
            let _ = std::process::Command::new("xdotool")
                .args(["mouseup", "2"])
                .status();
            pump(60);
            assert!(
                coord.pending_background_keys().is_empty(),
                "middle-click on trailing action button must be ignored"
            );
        }

        // Popup menu builds 1 section with "在后台新标签页打开" (no active player tab).
        row.popup_tab_menu(Some((24.0, 24.0)));
        pump(40);
        let popover = row.imp().popover.borrow().clone().expect("popover created");
        let weak_popover = popover.downgrade();
        assert!(!popover.has_arrow());
        assert!(popover.is_visible());
        assert_eq!(row.imp().menu_model.n_items(), 1);
        let sec = row
            .imp()
            .menu_model
            .item_link(0, gio::MENU_LINK_SECTION)
            .expect("tab section");
        assert_eq!(sec.n_items(), 1);

        // Activating `lib-row.open-bg` queues background tab on AppCoordinator.
        row.activate_action("lib-row.open-bg", None)
            .expect("open-bg action");
        assert_eq!(
            coord.pending_background_keys(),
            vec![TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 0
            }]
        );

        // Batch mode (`set_tab_disabled(true)`) dismisses and blocks menu & action.
        row.set_tab_disabled(true);
        pump(30);
        assert!(!popover.is_visible());
        row.popup_tab_menu(Some((24.0, 24.0)));
        assert!(!popover.is_visible());
        row.set_bound_tab(Some(sample_spec("BV1xx411c7mD")));
        row.activate_action("lib-row.open-bg", None)
            .expect("open-bg action");
        assert_eq!(
            coord.pending_background_keys().len(),
            1,
            "disabled batch-mode row must ignore open-bg"
        );

        // Re-enabling works; unbind clears bound tab and dismisses popover.
        row.set_tab_disabled(false);
        row.popup_tab_menu(Some((24.0, 24.0)));
        pump(30);
        assert!(popover.is_visible());
        row.unbind();
        pump(30);
        assert!(!popover.is_visible());
        row.popup_tab_menu(Some((24.0, 24.0)));
        assert!(!popover.is_visible());

        // Zero Rc/GObject cycles on destroy.
        drop(popover);
        holder.remove(&row);
        drop(row);
        win.close();
        pump(80);
        assert!(
            weak_row.upgrade().is_none(),
            "LibraryRow must drop cleanly with zero cycles"
        );
        assert!(
            weak_popover.upgrade().is_none(),
            "LibraryRow PopoverMenu must drop cleanly"
        );

        sentinel.destroy();
        drop(coord);
        pump(40);
        assert_eq!(criticals.load(Ordering::Relaxed), 0);
    }
}
