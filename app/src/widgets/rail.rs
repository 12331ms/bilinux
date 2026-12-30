//! Persistent configurable destinations plus fixed account/settings controls.
//! Rebuilds only the rail tree, preserving selection, counts and avatar state.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::layout_config::{NavId, RailSide};
use crate::pages::account::LoginState;

/// Icon for a destination button (`active`: filled MD3 variant). Kept here so
/// `layout_config` stays GTK-free.
pub fn nav_icon_name(id: NavId, active: bool) -> &'static str {
    match (id, active) {
        (NavId::Home, false) => crate::icons::HOME,
        (NavId::Home, true) => crate::icons::HOME_FILL,
        (NavId::Dynamics, false) => crate::icons::DYNAMICS,
        (NavId::Dynamics, true) => crate::icons::DYNAMICS_FILL,
        (NavId::Mine, false) => crate::icons::PERSON,
        (NavId::Mine, true) => crate::icons::PERSON_FILL,
        (NavId::Search, false) => crate::icons::SEARCH,
        (NavId::Search, true) => crate::icons::SEARCH_FILL,
        (NavId::Messages, false) => crate::icons::MESSAGES,
        (NavId::Messages, true) => crate::icons::MESSAGES_FILL,
        (NavId::Settings, false) => crate::icons::SETTINGS,
        (NavId::Settings, true) => crate::icons::SETTINGS_FILL,
    }
}

/// Tooltip / caption for a destination button.
pub fn nav_label(id: NavId) -> &'static str {
    match id {
        NavId::Home => "首页",
        NavId::Dynamics => "动态",
        NavId::Mine => "我的",
        NavId::Search => "搜索",
        NavId::Messages => "消息",
        NavId::Settings => "设置",
    }
}

/// GTK packing helpers for [`RailSide`]. Lives here because `layout_config`
/// must not mention GTK types.
impl RailSide {
    /// How the rail stacks its own buttons.
    pub fn orientation(self) -> gtk4::Orientation {
        match self {
            Self::Left | Self::Right => gtk4::Orientation::Vertical,
            Self::Top | Self::Bottom => gtk4::Orientation::Horizontal,
        }
    }

    /// How the outer shell Box packs rail vs content. Perpendicular to
    /// [`Self::orientation`]: Left/Right sit beside the stack, Top/Bottom
    /// sit above/below it. Reusing [`Self::orientation`] here puts a Left
    /// rail on top of the window.
    pub fn shell_orientation(self) -> gtk4::Orientation {
        match self {
            Self::Left | Self::Right => gtk4::Orientation::Horizontal,
            Self::Top | Self::Bottom => gtk4::Orientation::Vertical,
        }
    }

    /// Whether the rail is packed before the content stack.
    pub fn rail_first(self) -> bool {
        matches!(self, Self::Left | Self::Top)
    }
}

type OnSelected = Rc<dyn Fn(NavId)>;

fn rail_items(destinations: &[NavId]) -> Vec<NavId> {
    let mut items = Vec::new();
    for id in destinations
        .iter()
        .copied()
        .filter(|id| id.is_configurable())
    {
        if !items.contains(&id) {
            items.push(id);
        }
    }
    items.extend(NavId::FIXED_TRAILING);
    items
}

fn badge_position(indicator_width: i32, width: i32, height: i32) -> gtk4::gdk::Rectangle {
    gtk4::gdk::Rectangle::new(
        (indicator_width / 2 + 2)
            .min(indicator_width - width)
            .max(0),
        0,
        width,
        height.max(18),
    )
}

mod imp {
    use super::*;

    pub struct RailButton {
        pub button: gtk4::ToggleButton,
        pub toggled: glib::SignalHandlerId,
        /// Destination / settings icon image (updated on selection change).
        pub icon: Option<gtk4::Image>,
        /// Count badge overlaid on the content ([`has_badge`] destinations).
        pub badge: Option<gtk4::Label>,
    }

    pub struct Rail {
        pub items: RefCell<Vec<NavId>>,
        pub buttons: RefCell<Vec<RailButton>>,
        pub selected: Cell<Option<NavId>>,
        /// Tracks explicit [`Rail::clear_selection`] so rebuilds (`set_items` /
        /// `set_side`) keep the rail unselected instead of falling back to the
        /// first item.
        pub selection_cleared: Cell<bool>,
        pub side: Cell<RailSide>,
        pub on_selected: RefCell<Option<OnSelected>>,
        pub on_reselected: RefCell<Option<OnSelected>>,
        pub just_toggled: Cell<bool>,
        pub mine_face_url: RefCell<Option<String>>,
        pub mine_avatar: glib::WeakRef<adw::Avatar>,
        pub mine_placeholder_icon: glib::WeakRef<gtk4::Image>,
        pub last_login: RefCell<LoginState>,
        pub mine_texture: RefCell<Option<gtk4::gdk::Texture>>,
        pub window_drag: Cell<bool>,
        /// Badge counts by destination; re-applied after a rebuild.
        pub badges: RefCell<Vec<(NavId, u32)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Rail {
        type ParentType = gtk4::Box;
        type Type = super::Rail;
        const NAME: &'static str = "BilinuxRail";

        fn new() -> Self {
            Self {
                items: RefCell::new(Vec::new()),
                buttons: RefCell::new(Vec::new()),
                selected: Cell::new(None),
                selection_cleared: Cell::new(false),
                side: Cell::new(RailSide::Left),
                on_selected: RefCell::new(None),
                on_reselected: RefCell::new(None),
                just_toggled: Cell::new(false),
                mine_face_url: RefCell::new(None),
                mine_avatar: glib::WeakRef::new(),
                mine_placeholder_icon: glib::WeakRef::new(),
                last_login: RefCell::new(LoginState::LoggedOut),
                mine_texture: RefCell::new(None),
                window_drag: Cell::new(true),
                badges: RefCell::new(Vec::new()),
            }
        }
    }

    impl ObjectImpl for Rail {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.add_css_class("bilinux-rail");
            obj.set_overflow(gtk4::Overflow::Visible);
        }

        fn dispose(&self) {
            self.obj().clear_buttons();
            self.on_selected.take();
            self.on_reselected.take();
        }
    }

    impl WidgetImpl for Rail {}
    impl BoxImpl for Rail {}
}

glib::wrapper! {
    pub struct Rail(ObjectSubclass<imp::Rail>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl Rail {
    pub fn new(items: &[NavId], side: RailSide) -> Self {
        Self::with_window_drag(items, side, true)
    }

    /// Same visual tree, without window handles or navigation interaction.
    pub fn new_preview(items: &[NavId], side: RailSide) -> Self {
        let this = Self::with_window_drag(items, side, false);
        this.set_can_target(false);
        this
    }

    fn with_window_drag(items: &[NavId], side: RailSide, window_drag: bool) -> Self {
        crate::theme::install();
        install_css();
        let this: Self = glib::Object::builder()
            .property("orientation", side.orientation())
            .build();
        this.imp().side.set(side);
        this.imp().window_drag.set(window_drag);
        this.apply_position(side);
        this.build_items(&rail_items(items));
        this
    }

    /// Rebuild buttons from `items`. Keeps the current selection when it is
    /// still present; otherwise selects the first item. Does not invoke
    /// [`Self::connect_selected`]. Returns whether the item list changed.
    pub fn set_items(&self, items: &[NavId]) -> bool {
        let items = rail_items(items);
        if *self.imp().items.borrow() == items {
            return false;
        }
        self.clear_buttons();
        self.build_items(&items);
        true
    }

    /// Change button-stack axis and expand/CSS for the new side.
    pub fn set_side(&self, side: RailSide) {
        if self.imp().side.get() == side {
            return;
        }
        self.imp().side.set(side);
        self.apply_position(side);
        let items = self.imp().items.borrow().clone();
        self.clear_buttons();
        self.build_items(&items);
    }

    fn apply_position(&self, position: RailSide) {
        self.set_orientation(position.orientation());
        self.remove_css_class("bilinux-rail-vertical");
        self.remove_css_class("bilinux-rail-horizontal");
        for side in ["left", "right", "top", "bottom"] {
            self.remove_css_class(&format!("bilinux-rail-{side}"));
        }
        self.add_css_class(&format!("bilinux-rail-{}", position.as_str()));
        self.set_homogeneous(false);
        self.set_halign(gtk4::Align::Fill);
        self.set_valign(gtk4::Align::Fill);
        self.set_size_request(-1, -1);
        match position {
            RailSide::Left | RailSide::Right => {
                self.add_css_class("bilinux-rail-vertical");
                self.set_hexpand(false);
                self.set_vexpand(true);
            }
            RailSide::Top | RailSide::Bottom => {
                self.add_css_class("bilinux-rail-horizontal");
                self.set_hexpand(true);
                self.set_vexpand(false);
                self.set_height_request(49);
            }
        }
    }

    fn clear_buttons(&self) {
        let buttons = self.imp().buttons.replace(Vec::new());
        for btn in buttons {
            btn.button.disconnect(btn.toggled);
        }
        while let Some(child) = self.first_child() {
            self.remove(&child);
        }
        self.imp().items.replace(Vec::new());
        self.imp().mine_avatar.set(None);
        self.imp().mine_placeholder_icon.set(None);
    }

    fn build_items(&self, items: &[NavId]) {
        let side = self.imp().side.get();
        let vertical = side.orientation() == gtk4::Orientation::Vertical;
        let main = gtk4::Box::new(side.orientation(), if vertical { 12 } else { 4 });
        main.set_overflow(gtk4::Overflow::Visible);
        if vertical {
            let reserve = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            reserve.set_height_request(47);
            if self.imp().window_drag.get() {
                let handle = gtk4::WindowHandle::new();
                handle.set_child(Some(&reserve));
                handle.set_hexpand(true);
                self.append(&handle);
            } else {
                self.append(&reserve);
            }
            main.set_margin_top(12);
            main.set_margin_bottom(12);
            main.set_vexpand(true);
            main.set_halign(gtk4::Align::Center);
        } else {
            main.set_margin_start(8);
            main.set_margin_end(8);
            main.set_hexpand(true);
            main.set_valign(gtk4::Align::Center);
        }
        let destinations = gtk4::Box::new(side.orientation(), if vertical { 12 } else { 4 });
        let trailing = gtk4::Box::new(side.orientation(), if vertical { 12 } else { 4 });
        destinations.set_overflow(gtk4::Overflow::Visible);
        trailing.set_overflow(gtk4::Overflow::Visible);
        destinations.set_hexpand(false);
        destinations.set_vexpand(false);
        trailing.set_hexpand(false);
        trailing.set_vexpand(false);
        if !vertical {
            destinations.set_valign(gtk4::Align::Center);
            trailing.set_valign(gtk4::Align::Center);
        }
        let spacer = gtk4::Box::new(side.orientation(), 0);
        spacer.set_vexpand(vertical);
        spacer.set_hexpand(!vertical);
        let top_controls = side == RailSide::Top && self.imp().window_drag.get();
        if top_controls {
            main.append(&window_controls(gtk4::PackType::Start));
        }
        main.append(&destinations);
        main.append(&spacer);
        main.append(&trailing);
        if top_controls {
            main.append(&window_controls(gtk4::PackType::End));
        }

        let selected = if self.imp().selection_cleared.get() {
            None
        } else {
            self.imp()
                .selected
                .get()
                .filter(|id| items.contains(id))
                .or_else(|| items.first().copied())
        };
        let mut buttons = Vec::new();
        let mut group: Option<gtk4::ToggleButton> = None;
        for dest in items {
            let (btn, icon, badge) = if *dest == NavId::Mine {
                (account_button(vertical), None, None)
            } else {
                let (btn, icon, badge) = dest_button(*dest, vertical, selected == Some(*dest));
                (btn, Some(icon), badge)
            };
            if let Some(badge) = &badge {
                super::unread_badge::update(badge, self.badge_count(*dest));
            }
            if let Some(leader) = &group {
                btn.set_group(Some(leader));
            } else {
                group = Some(btn.clone());
            }
            let dest = *dest;
            let toggled = {
                let rail = self.downgrade();
                btn.connect_toggled(move |btn| {
                    if !btn.is_active() {
                        return;
                    }
                    let Some(rail) = rail.upgrade() else {
                        return;
                    };
                    rail.on_toggled(dest);
                })
            };
            {
                let rail = self.downgrade();
                btn.connect_clicked(move |btn| {
                    let Some(rail) = rail.upgrade() else {
                        return;
                    };
                    if rail.imp().just_toggled.replace(false) {
                        return;
                    }
                    if btn.is_active()
                        && !rail.imp().selection_cleared.get()
                        && rail.imp().selected.get() == Some(dest)
                        && let Some(cb) = rail.imp().on_reselected.borrow().clone()
                    {
                        cb(dest);
                    }
                });
            }
            if dest.is_configurable() {
                destinations.append(&btn);
            } else {
                trailing.append(&btn);
            }
            buttons.push(imp::RailButton {
                button: btn,
                toggled,
                icon,
                badge,
            });
        }
        *self.imp().items.borrow_mut() = items.to_vec();
        *self.imp().buttons.borrow_mut() = buttons;
        // Mark selected before building account content and activating so the
        // toggled handler does not fire a user callback during construction
        // and the logged-out Mine icon starts in the right active state.
        self.imp().selected.set(selected);
        self.update_account_content();
        if let Some(first) = selected {
            let button = self
                .imp()
                .buttons
                .borrow()
                .get(
                    items
                        .iter()
                        .position(|id| *id == first)
                        .expect("selected item"),
                )
                .map(|b| b.button.clone());
            if let Some(button) = button {
                button.set_active(true);
            }
        }
        self.sync_icons();
        if side == RailSide::Top && self.imp().window_drag.get() {
            let handle = gtk4::WindowHandle::new();
            handle.set_hexpand(true);
            handle.set_child(Some(&main));
            self.append(&handle);
        } else {
            self.append(&main);
        }
    }

    fn sync_icons(&self) {
        let selected = self.imp().selected.get();
        let items = self.imp().items.borrow();
        let buttons = self.imp().buttons.borrow();
        for (dest, btn) in items.iter().zip(buttons.iter()) {
            if let Some(icon) = &btn.icon {
                let want = nav_icon_name(*dest, selected == Some(*dest));
                if icon.icon_name().as_deref() != Some(want) {
                    icon.set_icon_name(Some(want));
                }
            }
        }
        if let Some(icon) = self.imp().mine_placeholder_icon.upgrade() {
            let want = nav_icon_name(NavId::Mine, selected == Some(NavId::Mine));
            if icon.icon_name().as_deref() != Some(want) {
                icon.set_icon_name(Some(want));
            }
        }
    }

    fn on_toggled(&self, dest: NavId) {
        if self.imp().selected.get() == Some(dest) {
            return;
        }
        self.imp().just_toggled.set(true);
        self.imp().selection_cleared.set(false);
        self.imp().selected.set(Some(dest));
        self.sync_icons();
        if let Some(cb) = self.imp().on_selected.borrow().clone() {
            cb(dest);
        }
    }

    /// Programmatic select: does not invoke [`Self::connect_selected`].
    /// Unknown destinations are ignored.
    pub fn set_selected(&self, dest: NavId) {
        if self.imp().selected.get() == Some(dest) {
            return;
        }
        let button = {
            let buttons = self.imp().buttons.borrow();
            let items = self.imp().items.borrow();
            let Some(idx) = items.iter().position(|d| *d == dest) else {
                return;
            };
            buttons.get(idx).map(|b| b.button.clone())
        };
        // Set before `set_active` so the toggled handler treats this as
        // already selected and skips the user callback.
        self.imp().selection_cleared.set(false);
        self.imp().selected.set(Some(dest));
        if let Some(button) = button {
            button.set_active(true);
        }
        self.sync_icons();
    }

    /// Clear the active selection highlight without invoking
    /// [`Self::connect_selected`]. Rebuilds (`set_items` / `set_side`) keep the
    /// rail unselected until [`Self::set_selected`] or a user toggle picks a
    /// destination again.
    pub fn clear_selection(&self) {
        self.imp().selection_cleared.set(true);
        self.imp().selected.set(None);
        let buttons: Vec<gtk4::ToggleButton> = self
            .imp()
            .buttons
            .borrow()
            .iter()
            .map(|b| b.button.clone())
            .collect();
        for button in buttons {
            if button.is_active() {
                button.set_active(false);
            }
        }
        self.sync_icons();
    }

    #[cfg(test)]
    pub(crate) fn selected_for_test(&self) -> Option<NavId> {
        self.imp().selected.get()
    }

    #[cfg(test)]
    pub(crate) fn active_button_count_for_test(&self) -> usize {
        self.imp()
            .buttons
            .borrow()
            .iter()
            .filter(|b| b.button.is_active())
            .count()
    }

    #[cfg(test)]
    pub(crate) fn toggle_for_test(&self, dest: NavId) {
        let button = {
            let items = self.imp().items.borrow();
            let buttons = self.imp().buttons.borrow();
            let idx = items
                .iter()
                .position(|id| *id == dest)
                .expect("destination present in rail");
            buttons[idx].button.clone()
        };
        button.set_active(true);
    }

    /// Count badge on `dest`'s button (0 hides, above 99 reads `99+`). Only
    /// destinations with a badge slot ([`has_badge`]) show it; the count is
    /// kept and re-applied when [`Self::set_items`] rebuilds the buttons.
    /// An unchanged count touches no widget.
    pub fn set_badge(&self, dest: NavId, count: u32) {
        {
            let mut badges = self.imp().badges.borrow_mut();
            match badges.iter_mut().find(|(id, _)| *id == dest) {
                Some((_, cur)) if *cur == count => return,
                Some((_, cur)) => *cur = count,
                None if count == 0 => return,
                None => badges.push((dest, count)),
            }
        }
        let buttons = self.imp().buttons.borrow();
        let items = self.imp().items.borrow();
        if let Some(badge) = items
            .iter()
            .position(|d| *d == dest)
            .and_then(|idx| buttons.get(idx))
            .and_then(|btn| btn.badge.as_ref())
        {
            super::unread_badge::update(badge, count);
        }
    }

    fn badge_count(&self, dest: NavId) -> u32 {
        self.imp()
            .badges
            .borrow()
            .iter()
            .find(|(id, _)| *id == dest)
            .map_or(0, |(_, n)| *n)
    }

    pub fn connect_selected(&self, f: Rc<dyn Fn(NavId)>) {
        *self.imp().on_selected.borrow_mut() = Some(f);
    }

    /// Invoked when the user clicks the destination that is already active.
    pub fn connect_reselected(&self, f: Rc<dyn Fn(NavId)>) {
        *self.imp().on_reselected.borrow_mut() = Some(f);
    }

    /// Update the Mine button: logged-out uses the default avatar icon;
    /// logged-in uses an [`adw::Avatar`] (cover-cache face when present).
    pub fn set_login(&self, state: &LoginState, cache: &Rc<CoverCache>) {
        if *self.imp().last_login.borrow() == *state {
            return;
        }
        self.imp().last_login.replace(state.clone());
        let url = match state {
            LoginState::LoggedIn { face, .. } if !face.is_empty() => {
                Some(crate::cover_cache::avatar_url(face))
            }
            _ => None,
        };
        let changed_face = *self.imp().mine_face_url.borrow() != url;
        if changed_face || matches!(state, LoginState::LoggedOut) {
            self.imp().mine_texture.take();
        }
        self.imp().mine_face_url.replace(url.clone());
        self.update_account_content();
        let Some(url) = url else {
            return;
        };
        if !changed_face && self.imp().mine_texture.borrow().is_some() {
            return;
        }
        let rail = self.downgrade();
        let expected = url.clone();
        cache.request_once(&url, move |texture| {
            let Some(rail) = rail.upgrade() else {
                return;
            };
            if rail.imp().mine_face_url.borrow().as_deref() != Some(expected.as_str()) {
                return;
            }
            if let Some(texture) = texture {
                rail.imp().mine_texture.replace(Some(texture.clone()));
                if let Some(avatar) = rail.imp().mine_avatar.upgrade() {
                    crate::cover_cache::set_avatar_image(&avatar, texture);
                }
            }
        });
    }

    fn update_account_content(&self) {
        let buttons = self.imp().buttons.borrow();
        let items = self.imp().items.borrow();
        let Some(idx) = items.iter().position(|d| *d == NavId::Mine) else {
            return;
        };
        let Some(btn) = buttons.get(idx) else {
            return;
        };
        let vertical = self.imp().side.get().orientation() == gtk4::Orientation::Vertical;
        let size = if vertical { 36 } else { 28 };
        let ring = gtk4::Box::builder()
            .css_classes(["bilinux-rail-acct-ring"])
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .overflow(gtk4::Overflow::Visible)
            .build();
        self.imp().mine_avatar.set(None);
        self.imp().mine_placeholder_icon.set(None);
        match &*self.imp().last_login.borrow() {
            LoginState::LoggedIn { uname, .. } => {
                let avatar = adw::Avatar::new(size, Some(uname), true);
                if let Some(texture) = self.imp().mine_texture.borrow().as_ref() {
                    crate::cover_cache::set_avatar_image(&avatar, texture);
                }
                ring.append(&avatar);
                self.imp().mine_avatar.set(Some(&avatar));
            }
            LoginState::LoggedOut => {
                let active = self.imp().selected.get() == Some(NavId::Mine);
                let icon = dest_icon(NavId::Mine, active, if vertical { 20 } else { 16 }, true);
                let placeholder = gtk4::Box::builder()
                    .css_classes(["bilinux-rail-acct-out"])
                    .width_request(size)
                    .height_request(size)
                    .build();
                placeholder.append(&icon);
                self.imp().mine_placeholder_icon.set(Some(&icon));
                ring.append(&placeholder);
            }
        }
        btn.button.set_child(Some(&ring));
    }
}

fn dest_icon(dest: NavId, active: bool, pixel_size: i32, expand: bool) -> gtk4::Image {
    gtk4::Image::builder()
        .icon_name(nav_icon_name(dest, active))
        .pixel_size(pixel_size)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .hexpand(expand)
        .vexpand(expand)
        .build()
}

fn window_controls(side: gtk4::PackType) -> gtk4::WindowControls {
    let controls = gtk4::WindowControls::new(side);
    controls.set_valign(gtk4::Align::Center);
    crate::widgets::page_chrome::bind_decoration_layout(&controls);
    controls
        .bind_property("empty", &controls, "visible")
        .invert_boolean()
        .sync_create()
        .build();
    controls
}

/// Destinations with a count badge slot.
pub fn has_badge(dest: NavId) -> bool {
    matches!(dest, NavId::Dynamics | NavId::Messages)
}

/// The button, its icon image, plus its badge label for [`has_badge`]
/// destinations (content and badge in an `Overlay`; the badge starts hidden).
fn dest_button(
    dest: NavId,
    vertical: bool,
    active: bool,
) -> (gtk4::ToggleButton, gtk4::Image, Option<gtk4::Label>) {
    let btn = gtk4::ToggleButton::builder()
        .css_classes(["flat", "bilinux-rail-btn"])
        .tooltip_text(nav_label(dest))
        .overflow(gtk4::Overflow::Visible)
        .hexpand(false)
        .vexpand(false)
        .valign(gtk4::Align::Center)
        .build();
    let content = gtk4::Box::new(
        if vertical {
            gtk4::Orientation::Vertical
        } else {
            gtk4::Orientation::Horizontal
        },
        if vertical { 4 } else { 8 },
    );
    content.set_halign(gtk4::Align::Center);
    content.set_valign(gtk4::Align::Center);
    content.set_overflow(gtk4::Overflow::Visible);
    let caption = gtk4::Label::builder()
        .label(nav_label(dest))
        .css_classes(["bilinux-rail-cap"])
        .build();
    let badge = has_badge(dest).then(|| super::unread_badge::new(crate::theme::RAIL_BADGE));
    let icon = dest_icon(dest, active, if vertical { 24 } else { 18 }, vertical);
    if vertical {
        let indicator = gtk4::Box::builder()
            .css_classes(["bilinux-rail-indicator"])
            .halign(gtk4::Align::Center)
            .build();
        indicator.append(&icon);
        if let Some(badge) = &badge {
            let overlay = gtk4::Overlay::new();
            overlay.set_overflow(gtk4::Overflow::Visible);
            overlay.set_child(Some(&indicator));
            overlay.add_overlay(badge);
            overlay.set_clip_overlay(badge, false);
            overlay.set_measure_overlay(badge, false);
            overlay.connect_get_child_position(|overlay, child| {
                let (_, width, _, _) = child.measure(gtk4::Orientation::Horizontal, -1);
                let (_, height, _, _) = child.measure(gtk4::Orientation::Vertical, width);
                Some(badge_position(overlay.width(), width, height))
            });
            content.append(&overlay);
        } else {
            content.append(&indicator);
        }
        content.append(&caption);
    } else {
        content.append(&icon);
        content.append(&caption);
        if let Some(badge) = &badge {
            content.append(badge);
        }
    }
    btn.set_child(Some(&content));
    (btn, icon, badge)
}

fn account_button(vertical: bool) -> gtk4::ToggleButton {
    let (width, height) = if vertical { (64, 56) } else { (44, 44) };
    gtk4::ToggleButton::builder()
        .css_classes(["flat", "bilinux-rail-acct"])
        .tooltip_text(nav_label(NavId::Mine))
        .width_request(width)
        .height_request(height)
        .overflow(gtk4::Overflow::Visible)
        .hexpand(false)
        .vexpand(false)
        .build()
}

fn install_css() {
    use std::cell::Cell;
    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    INSTALLED.with(|installed| {
        if installed.get() {
            return;
        }
        let Some(display) = gtk4::gdk::Display::default() else {
            return;
        };
        let provider = crate::theme::new_provider("rail");
        provider.load_from_string(CSS);
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            crate::theme::APP_STYLE_PRIORITY,
        );
        installed.set(true);
    });
}

// Layout and state colors reference the shared semantic tokens only.
pub(crate) const CSS: &str = r"
.bilinux-rail {
  padding: 0;
  border: 0;
  box-shadow: none;
  background-color: var(--window-bg-color);
  color: var(--window-fg-color);
}
.bilinux-rail-vertical { min-width: 80px; }
.bilinux-rail-horizontal { min-height: 48px; }
.bilinux-rail-left { border-right: 1px solid var(--bilinux-line); }
.bilinux-rail-right { border-left: 1px solid var(--bilinux-line); }
.bilinux-rail-top { border-bottom: 1px solid var(--bilinux-line); }
.bilinux-rail-bottom { border-top: 1px solid var(--bilinux-line); }
.bilinux-shell-left > .bilinux-rail-left { border-right: 0; }
.bilinux-shell-right > .bilinux-rail-right { border-left: 0; }
button.bilinux-rail-btn,
button.bilinux-rail-acct {
  border: 0;
  outline: none;
  padding: 0;
  background: transparent;
  box-shadow: none;
  color: var(--window-fg-color);
}
.bilinux-rail-vertical button.bilinux-rail-btn,
.bilinux-rail-vertical button.bilinux-rail-acct {
  min-width: 64px;
  min-height: 56px;
}
.bilinux-rail-indicator {
  min-width: 56px;
  min-height: 32px;
  border-radius: var(--bilinux-radius-pill);
  background: transparent;
  transition: background-color 140ms ease-in;
}
.bilinux-rail-vertical .bilinux-rail-cap {
  font-size: 12px;
  font-weight: 500;
  line-height: 16px;
  min-height: 16px;
  color: var(--window-fg-color);
}
.bilinux-rail-vertical button.bilinux-rail-btn:checked .bilinux-rail-cap {
  font-weight: 600;
}
.bilinux-rail-horizontal button.bilinux-rail-btn {
  min-width: 0;
  min-height: 36px;
  padding: 0 14px;
  border-radius: var(--bilinux-radius-pill);
  transition: background-color 140ms ease-in;
}
.bilinux-rail-horizontal .bilinux-rail-cap {
  font-size: 14px;
  font-weight: 600;
  color: var(--window-fg-color);
}
.bilinux-rail-vertical button.bilinux-rail-btn:hover .bilinux-rail-indicator,
.bilinux-rail-horizontal button.bilinux-rail-btn:hover {
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}
.bilinux-rail-vertical button.bilinux-rail-btn:active .bilinux-rail-indicator,
.bilinux-rail-horizontal button.bilinux-rail-btn:active {
  background-color: var(--bilinux-fill-press);
  transition: none;
}
.bilinux-rail-vertical button.bilinux-rail-btn:checked .bilinux-rail-indicator,
.bilinux-rail-horizontal button.bilinux-rail-btn:checked {
  background-color: var(--bilinux-rail-active-bg);
}
.bilinux-rail-vertical button.bilinux-rail-btn:checked:hover .bilinux-rail-indicator,
.bilinux-rail-horizontal button.bilinux-rail-btn:checked:hover {
  background-image: image(var(--bilinux-fill-hover));
}
.bilinux-rail-vertical button.bilinux-rail-btn:checked:active .bilinux-rail-indicator,
.bilinux-rail-horizontal button.bilinux-rail-btn:checked:active {
  background-image: image(var(--bilinux-fill-press));
}
button.bilinux-rail-btn:checked image {
  color: var(--accent-color);
}
.bilinux-rail-vertical button.bilinux-rail-btn:focus:focus-visible .bilinux-rail-indicator {
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 0;
}
.bilinux-rail-horizontal button.bilinux-rail-btn:focus:focus-visible {
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}
.bilinux-rail-horizontal button.bilinux-rail-acct {
  min-width: 44px;
  min-height: 44px;
}
.bilinux-rail-acct-ring {
  padding: 2px;
  border: 2px solid transparent;
  border-radius: var(--bilinux-radius-pill);
  outline: 0 solid transparent;
  outline-offset: 2px;
  background-color: var(--window-bg-color);
  transition: border-color 140ms ease-in;
}
button.bilinux-rail-acct:hover .bilinux-rail-acct-ring {
  border-color: var(--bilinux-fill-press);
  transition: border-color 150ms ease-out;
}
button.bilinux-rail-acct:active .bilinux-rail-acct-ring {
  border-color: var(--bilinux-fill-strong);
  transition: none;
}
button.bilinux-rail-acct:checked .bilinux-rail-acct-ring,
button.bilinux-rail-acct:checked:hover .bilinux-rail-acct-ring,
button.bilinux-rail-acct:checked:active .bilinux-rail-acct-ring {
  border-color: var(--accent-color);
}
button.bilinux-rail-acct:focus:focus-visible .bilinux-rail-acct-ring {
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}
.bilinux-rail-acct-out {
  background-color: var(--bilinux-fill-select);
  border-radius: var(--bilinux-radius-pill);
}
button.bilinux-rail-acct:checked .bilinux-rail-acct-out {
  background-color: var(--bilinux-rail-active-bg);
}
button.bilinux-rail-acct:checked .bilinux-rail-acct-out image {
  color: var(--accent-color);
}
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_items_follow_only_configurable_destinations() {
        assert_eq!(rail_items(&[]), NavId::FIXED_TRAILING);
        assert_eq!(
            rail_items(&[
                NavId::Settings,
                NavId::Search,
                NavId::Mine,
                NavId::Search,
                NavId::Home
            ]),
            vec![NavId::Search, NavId::Home, NavId::Mine, NavId::Settings]
        );
        assert_eq!(rail_items(&NavId::CONFIGURABLE).len(), 6);
    }

    #[test]
    fn badge_geometry_overlaps_the_icon_inside_the_indicator() {
        for width in [18, 24, 32] {
            let rect = badge_position(56, width, 18);
            assert_eq!(rect.x(), 30.min(56 - width));
            assert!(rect.x() < 40 && rect.x() + rect.width() <= 56);
            assert_eq!(rect.y(), 0);
            assert_eq!(rect.height(), 18);
        }
        assert_eq!(badge_position(0, 18, 12).x(), 0);
        assert!(has_badge(NavId::Dynamics));
        assert!(has_badge(NavId::Messages));
        assert!(!has_badge(NavId::Mine));
    }

    fn descendants(widget: &impl IsA<gtk4::Widget>) -> Vec<gtk4::Widget> {
        let mut nodes = Vec::new();
        let mut child = widget.as_ref().first_child();
        while let Some(node) = child {
            nodes.extend(descendants(&node));
            child = node.next_sibling();
            nodes.push(node);
        }
        nodes
    }

    fn button(rail: &Rail, id: NavId) -> gtk4::ToggleButton {
        let index = rail
            .imp()
            .items
            .borrow()
            .iter()
            .position(|item| *item == id)
            .unwrap();
        rail.imp().buttons.borrow()[index].button.clone()
    }

    fn badge(rail: &Rail, id: NavId) -> gtk4::Label {
        let index = rail
            .imp()
            .items
            .borrow()
            .iter()
            .position(|item| *item == id)
            .unwrap();
        rail.imp().buttons.borrow()[index].badge.clone().unwrap()
    }

    fn pump_for(duration: std::time::Duration) {
        let context = glib::MainContext::default();
        let start = std::time::Instant::now();
        while start.elapsed() < duration {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    fn assert_active_icons(rail: &Rail, expected: Option<NavId>) {
        let vertical = rail.imp().side.get().orientation() == gtk4::Orientation::Vertical;
        let expected_dest_px = if vertical { 24 } else { 18 };
        let expected_mine_px = if vertical { 20 } else { 16 };
        let items = rail.imp().items.borrow();
        let buttons = rail.imp().buttons.borrow();
        for (dest, btn) in items.iter().zip(buttons.iter()) {
            if *dest == NavId::Mine {
                assert!(btn.icon.is_none());
            } else {
                let icon = btn.icon.as_ref().expect("destination button icon");
                assert_eq!(
                    icon.icon_name().as_deref(),
                    Some(nav_icon_name(*dest, expected == Some(*dest))),
                    "icon mismatch for {dest:?} (selected={expected:?})"
                );
                assert_eq!(icon.pixel_size(), expected_dest_px);
            }
        }
        if matches!(*rail.imp().last_login.borrow(), LoginState::LoggedOut) {
            let icon = rail
                .imp()
                .mine_placeholder_icon
                .upgrade()
                .expect("logged-out mine placeholder icon");
            assert_eq!(
                icon.icon_name().as_deref(),
                Some(nav_icon_name(NavId::Mine, expected == Some(NavId::Mine))),
                "logged-out mine icon mismatch (selected={expected:?})"
            );
            assert_eq!(icon.pixel_size(), expected_mine_px);
        } else {
            assert!(rail.imp().mine_placeholder_icon.upgrade().is_none());
        }
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn rail_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        let settings = gtk4::Settings::default().unwrap();
        settings.set_gtk_enable_animations(false);
        settings.set_gtk_decoration_layout(Some(":minimize,maximize,close"));
        crate::theme::apply_appearance(
            crate::appearance::UiStyle::Bilinux,
            crate::appearance::PaletteMode::Design,
        );
        let cache =
            CoverCache::new(bili_api::Client::new(bili_api::ClientConfig::default()).unwrap());
        let rail = Rail::new(&NavId::CONFIGURABLE, RailSide::Left);
        let selected = Rc::new(RefCell::new(Vec::new()));
        let events = Rc::clone(&selected);
        rail.connect_selected(Rc::new(move |id| events.borrow_mut().push(id)));
        assert_active_icons(&rail, Some(NavId::Home));
        rail.set_selected(NavId::Mine);
        assert_active_icons(&rail, Some(NavId::Mine));
        rail.set_selected(NavId::Messages);
        assert_active_icons(&rail, Some(NavId::Messages));
        rail.set_badge(NavId::Dynamics, 7);
        rail.set_badge(NavId::Messages, 100);
        assert!(rail.imp().mine_avatar.upgrade().is_none());
        assert!(
            descendants(&button(&rail, NavId::Mine))
                .iter()
                .any(|node| node.has_css_class("bilinux-rail-acct-out"))
        );

        let login = LoginState::LoggedIn {
            uname: "Fixture".into(),
            mid: 1000,
            face: String::new(),
        };
        rail.set_login(&login, &cache);
        let bytes = glib::Bytes::from_owned(vec![128u8; 4 * 4 * 4]);
        let texture: gtk4::gdk::Texture =
            gtk4::gdk::MemoryTexture::new(4, 4, gtk4::gdk::MemoryFormat::R8g8b8a8, &bytes, 16)
                .upcast();
        let assert_avatar_texture = |avatar: &adw::Avatar| {
            let image = avatar.custom_image().expect("cached avatar");
            assert!(!image.is::<gtk4::gdk::Texture>());
            let snap = gtk4::Snapshot::new();
            image.snapshot(&snap, 4.0, 4.0);
            let node = snap.to_node().expect("avatar image");
            let source = node
                .downcast_ref::<gtk4::gsk::TextureNode>()
                .expect("direct texture node");
            assert_eq!(source.texture(), texture);
        };
        // Simulate a completed cache request, then rebuild without a request.
        rail.imp().mine_texture.replace(Some(texture.clone()));
        rail.update_account_content();
        for side in [
            RailSide::Left,
            RailSide::Right,
            RailSide::Top,
            RailSide::Bottom,
        ] {
            rail.set_side(side);
            let vertical = side.orientation() == gtk4::Orientation::Vertical;
            let window = gtk4::Window::builder()
                .default_width(if vertical { 81 } else { 1000 })
                .default_height(if vertical { 600 } else { 49 })
                .child(&rail)
                .build();
            window.present();
            pump_for(std::time::Duration::from_millis(150));
            let edge = match side {
                RailSide::Left => "right",
                RailSide::Right => "left",
                RailSide::Top => "bottom",
                RailSide::Bottom => "top",
            };
            assert!(CSS.contains(&format!(
                ".bilinux-rail-{} {{ border-{edge}: 1px solid var(--bilinux-line); }}",
                side.as_str()
            )));
            assert_eq!(rail.orientation(), side.orientation());
            assert!(rail.has_css_class(&format!("bilinux-rail-{}", side.as_str())));
            assert_eq!(rail.imp().selected.get(), Some(NavId::Messages));
            assert_active_icons(&rail, Some(NavId::Messages));
            assert_eq!(*rail.imp().last_login.borrow(), login);
            assert_eq!(rail.imp().mine_texture.borrow().as_ref(), Some(&texture));
            assert!(button(&rail, NavId::Messages).is_active());
            assert_eq!(
                rail.imp()
                    .buttons
                    .borrow()
                    .iter()
                    .filter(|b| b.button.is_active())
                    .count(),
                1
            );
            assert_eq!(
                button(&rail, NavId::Mine).tooltip_text().as_deref(),
                Some("我的")
            );
            let avatar = rail.imp().mine_avatar.upgrade().unwrap();
            assert_eq!(avatar.size(), if vertical { 36 } else { 28 });
            assert_avatar_texture(&avatar);
            let mine = button(&rail, NavId::Mine);
            let ring = mine.child().unwrap();
            assert!(ring.has_css_class("bilinux-rail-acct-ring"));
            assert_eq!(
                (mine.width(), mine.height()),
                if vertical { (64, 56) } else { (44, 44) }
            );
            // Widget width/height are content sizes; bounds include CSS boxes.
            let ring_bounds = ring.compute_bounds(&mine).unwrap();
            assert_eq!(
                (ring_bounds.width(), ring_bounds.height()),
                if vertical { (44.0, 44.0) } else { (36.0, 36.0) }
            );

            let handles: Vec<_> = descendants(&rail)
                .into_iter()
                .filter_map(|node| node.downcast::<gtk4::WindowHandle>().ok())
                .collect();
            assert_eq!(handles.len(), usize::from(side != RailSide::Bottom));
            let controls: Vec<_> = descendants(&rail)
                .into_iter()
                .filter_map(|node| node.downcast::<gtk4::WindowControls>().ok())
                .collect();
            if side == RailSide::Top {
                assert_eq!(controls.len(), 2);
                let start = controls
                    .iter()
                    .find(|c| c.side() == gtk4::PackType::Start)
                    .unwrap();
                let end = controls
                    .iter()
                    .find(|c| c.side() == gtk4::PackType::End)
                    .unwrap();
                assert!(start.is_empty());
                assert!(!start.is_visible());
                assert!(!end.is_empty());
                assert!(end.is_visible());
                let settings_bounds = button(&rail, NavId::Settings)
                    .compute_bounds(&rail)
                    .unwrap();
                let end_bounds = end.compute_bounds(&rail).unwrap();
                assert!(settings_bounds.x() + settings_bounds.width() <= end_bounds.x());
                // An `icon`-only start side is stripped so the app icon never occupies
                // the top rail, while user window buttons on either side still appear.
                settings.set_gtk_decoration_layout(Some("icon:minimize,maximize,close"));
                pump_for(std::time::Duration::from_millis(40));
                assert_eq!(
                    start.decoration_layout().as_deref(),
                    Some(":minimize,maximize,close")
                );
                assert!(start.is_empty());
                assert!(!start.is_visible());
                assert!(!end.is_empty());
                assert!(end.is_visible());
                // Switching decoration layout to include a start control makes it visible.
                settings.set_gtk_decoration_layout(Some("close,icon:minimize,maximize"));
                pump_for(std::time::Duration::from_millis(40));
                assert_eq!(
                    start.decoration_layout().as_deref(),
                    Some("close:minimize,maximize")
                );
                assert!(!start.is_empty());
                assert!(start.is_visible());
                let start_bounds = start.compute_bounds(&rail).unwrap();
                let home_bounds = button(&rail, NavId::Home).compute_bounds(&rail).unwrap();
                assert!(start_bounds.x() + start_bounds.width() <= home_bounds.x());
                settings.set_gtk_decoration_layout(Some(":minimize,maximize,close"));
                pump_for(std::time::Duration::from_millis(40));
            } else {
                assert!(controls.is_empty());
            }
            if vertical {
                assert_eq!(rail.width(), 80);
                assert_eq!(rail.compute_bounds(&window).unwrap().width(), 81.0);
                assert_eq!(handles[0].height(), 47);
                let settings = button(&rail, NavId::Settings)
                    .compute_bounds(&rail)
                    .unwrap();
                assert_eq!(
                    settings.y() + settings.height(),
                    (rail.height() - 12) as f32
                );
            } else {
                assert_eq!(rail.height(), 48);
                assert_eq!(rail.compute_bounds(&window).unwrap().height(), 49.0);
                assert_eq!(button(&rail, NavId::Home).height(), 36);
                assert_eq!(button(&rail, NavId::Settings).height(), 36);
            }
            for id in [NavId::Dynamics, NavId::Messages] {
                let btn = button(&rail, id);
                let content = btn.child().unwrap().downcast::<gtk4::Box>().unwrap();
                assert_eq!(content.orientation(), side.orientation());
                let badge = badge(&rail, id);
                assert!(badge.is_visible());
                assert_eq!(
                    badge.has_css_class(crate::theme::UNREAD_WIDE),
                    id == NavId::Messages
                );
                assert_eq!(
                    badge.label(),
                    if id == NavId::Messages { "99+" } else { "7" }
                );
                let bounds = badge.compute_bounds(&btn).unwrap();
                assert_eq!(bounds.height(), 18.0);
                if id == NavId::Messages {
                    assert!(bounds.width() > bounds.height());
                } else {
                    assert!((bounds.width() - bounds.height()).abs() <= 1.0);
                }
                if vertical {
                    assert_eq!((btn.width(), btn.height()), (64, 56));
                    let overlay = content
                        .first_child()
                        .unwrap()
                        .downcast::<gtk4::Overlay>()
                        .unwrap();
                    let indicator = overlay.child().unwrap();
                    assert_eq!((indicator.width(), indicator.height()), (56, 32));
                    assert_eq!(overlay.overflow(), gtk4::Overflow::Visible);
                    assert_eq!(btn.overflow(), gtk4::Overflow::Visible);
                    let bounds = badge.compute_bounds(&overlay).unwrap();
                    let icon = indicator
                        .first_child()
                        .unwrap()
                        .compute_bounds(&overlay)
                        .unwrap();
                    assert_eq!(bounds.y(), 0.0);
                    assert!(bounds.x() <= icon.x() + icon.width());
                    assert!(bounds.x() + bounds.width() >= icon.x() + icon.width());
                    assert!(bounds.y() + bounds.height() > icon.y());
                    assert!(bounds.x() + bounds.width() <= indicator.width() as f32);
                    let rail_bounds = badge.compute_bounds(&rail).unwrap();
                    assert!(rail_bounds.x() >= 0.0);
                    assert!(rail_bounds.x() + rail_bounds.width() <= 80.0);
                } else {
                    assert_eq!(badge.parent(), Some(content.upcast()));
                }
            }
            let preview = Rail::new_preview(&NavId::CONFIGURABLE, side);
            assert!(!preview.can_target());
            assert_active_icons(&preview, Some(NavId::Home));
            assert!(
                !descendants(&preview).iter().any(
                    |node| node.is::<gtk4::WindowHandle>() || node.is::<gtk4::WindowControls>()
                )
            );
            window.set_child(None::<&gtk4::Widget>);
            window.destroy();
        }
        assert!(
            selected.borrow().is_empty(),
            "rebuilds and setters emit no navigation"
        );
        rail.set_badge(NavId::Messages, 1);
        assert!(!badge(&rail, NavId::Messages).has_css_class(crate::theme::UNREAD_WIDE));
        rail.set_badge(NavId::Messages, 0);
        assert!(!badge(&rail, NavId::Messages).is_visible());
        rail.set_selected(NavId::Mine);
        assert!(rail.set_items(&[NavId::Search, NavId::Dynamics]));
        assert!(button(&rail, NavId::Mine).is_active());
        assert_active_icons(&rail, Some(NavId::Mine));
        assert_eq!(badge(&rail, NavId::Dynamics).label(), "7");
        assert_avatar_texture(&rail.imp().mine_avatar.upgrade().unwrap());
        assert!(!rail.set_items(&[NavId::Search, NavId::Dynamics]));
        rail.set_selected(NavId::Dynamics);
        assert_active_icons(&rail, Some(NavId::Dynamics));
        assert!(rail.set_items(&[]));
        assert_eq!(rail.imp().items.borrow().as_slice(), &NavId::FIXED_TRAILING);
        assert_eq!(rail.imp().selected.get(), Some(NavId::Mine));
        assert_active_icons(&rail, Some(NavId::Mine));
        rail.set_selected(NavId::Home);
        assert_eq!(rail.imp().selected.get(), Some(NavId::Mine));
        assert!(selected.borrow().is_empty());
        button(&rail, NavId::Settings).set_active(true);
        assert_eq!(selected.borrow().as_slice(), &[NavId::Settings]);
        assert_active_icons(&rail, Some(NavId::Settings));
        rail.set_login(&LoginState::LoggedOut, &cache);
        assert!(rail.imp().mine_texture.borrow().is_none());
        assert!(rail.imp().mine_face_url.borrow().is_none());
        assert!(rail.imp().mine_avatar.upgrade().is_none());
        assert_active_icons(&rail, Some(NavId::Settings));
        rail.set_selected(NavId::Mine);
        for side in [RailSide::Left, RailSide::Top] {
            rail.set_side(side);
            assert_active_icons(&rail, Some(NavId::Mine));
            let placeholder = descendants(&button(&rail, NavId::Mine))
                .into_iter()
                .find(|node| node.has_css_class("bilinux-rail-acct-out"))
                .unwrap();
            let size = if side == RailSide::Left { 36 } else { 28 };
            assert_eq!(
                (placeholder.width_request(), placeholder.height_request()),
                (size, size)
            );
            assert!(
                !descendants(&button(&rail, NavId::Mine))
                    .iter()
                    .any(|node| node.is::<gtk4::Label>())
            );
        }

        // `clear_selection()` unchecks every button, un-fills every icon
        // without firing `connect_selected`, stays cleared across side/items
        // rebuilds, and re-selecting the previously selected button (Home)
        // afterward emits `connect_selected(NavId::Home)`.
        selected.borrow_mut().clear();
        assert!(rail.set_items(&NavId::CONFIGURABLE));
        rail.set_selected(NavId::Home);
        assert!(button(&rail, NavId::Home).is_active());
        assert_active_icons(&rail, Some(NavId::Home));
        rail.clear_selection();
        assert_eq!(rail.imp().selected.get(), None);
        assert_eq!(rail.active_button_count_for_test(), 0);
        assert_active_icons(&rail, None);
        assert!(
            selected.borrow().is_empty(),
            "clear_selection must not emit connect_selected"
        );
        rail.set_side(RailSide::Right);
        assert_eq!(rail.imp().selected.get(), None);
        assert_eq!(rail.active_button_count_for_test(), 0);
        assert_active_icons(&rail, None);
        assert!(rail.set_items(&[NavId::Home, NavId::Search]));
        assert_eq!(rail.imp().selected.get(), None);
        assert_eq!(rail.active_button_count_for_test(), 0);
        assert_active_icons(&rail, None);
        assert!(selected.borrow().is_empty());
        // Clicking the previously selected Home button must fire `connect_selected(NavId::Home)`.
        let reselected = Rc::new(RefCell::new(Vec::new()));
        {
            let reselected = Rc::clone(&reselected);
            rail.connect_reselected(Rc::new(move |id| reselected.borrow_mut().push(id)));
        }
        button(&rail, NavId::Home).set_active(true);
        assert_eq!(selected.borrow().as_slice(), &[NavId::Home]);
        assert_eq!(rail.imp().selected.get(), Some(NavId::Home));
        assert!(button(&rail, NavId::Home).is_active());
        assert_active_icons(&rail, Some(NavId::Home));
        assert!(reselected.borrow().is_empty());
        // Simulate real click after a toggle (clear just_toggled) and verify reselect.
        button(&rail, NavId::Home).emit_clicked();
        button(&rail, NavId::Home).emit_clicked();
        assert_eq!(reselected.borrow().as_slice(), &[NavId::Home]);
        rail.set_selected(NavId::Search);
        assert_eq!(reselected.borrow().as_slice(), &[NavId::Home]);
        button(&rail, NavId::Search).emit_clicked();
        assert_eq!(
            reselected.borrow().as_slice(),
            &[NavId::Home, NavId::Search]
        );
    }

    #[test]
    fn nav_ids_match_layout_config() {
        assert_eq!(NavId::Home.id(), "home");
        assert_eq!(NavId::Dynamics.id(), "dynamics");
        assert_eq!(NavId::Mine.id(), "mine");
        assert_eq!(NavId::Search.id(), "search");
        assert_eq!(NavId::Messages.id(), "messages");
        assert_eq!(NavId::Settings.id(), "settings");
        for (id, outline, fill) in [
            (NavId::Home, crate::icons::HOME, crate::icons::HOME_FILL),
            (
                NavId::Dynamics,
                crate::icons::DYNAMICS,
                crate::icons::DYNAMICS_FILL,
            ),
            (NavId::Mine, crate::icons::PERSON, crate::icons::PERSON_FILL),
            (
                NavId::Search,
                crate::icons::SEARCH,
                crate::icons::SEARCH_FILL,
            ),
            (
                NavId::Messages,
                crate::icons::MESSAGES,
                crate::icons::MESSAGES_FILL,
            ),
            (
                NavId::Settings,
                crate::icons::SETTINGS,
                crate::icons::SETTINGS_FILL,
            ),
        ] {
            assert_eq!(nav_icon_name(id, false), outline);
            assert_eq!(nav_icon_name(id, true), fill);
            assert_ne!(outline, fill);
        }
        assert_eq!(nav_label(NavId::Messages), "消息");
        assert_eq!(nav_label(NavId::Settings), "设置");
    }

    #[test]
    fn rail_side_orientation() {
        assert_eq!(RailSide::Left.orientation(), gtk4::Orientation::Vertical);
        assert_eq!(RailSide::Right.orientation(), gtk4::Orientation::Vertical);
        assert_eq!(RailSide::Top.orientation(), gtk4::Orientation::Horizontal);
        assert_eq!(
            RailSide::Bottom.orientation(),
            gtk4::Orientation::Horizontal
        );
        assert_eq!(
            RailSide::Left.shell_orientation(),
            gtk4::Orientation::Horizontal
        );
        assert_eq!(
            RailSide::Right.shell_orientation(),
            gtk4::Orientation::Horizontal
        );
        assert_eq!(
            RailSide::Top.shell_orientation(),
            gtk4::Orientation::Vertical
        );
        assert_eq!(
            RailSide::Bottom.shell_orientation(),
            gtk4::Orientation::Vertical
        );
        assert!(RailSide::Left.rail_first());
        assert!(RailSide::Top.rail_first());
        assert!(!RailSide::Right.rail_first());
        assert!(!RailSide::Bottom.rail_first());
        // Shell axis is perpendicular to the rail's own button axis.
        // Reusing orientation() for the outer Box packs a Left rail on top.
        for pos in [
            RailSide::Left,
            RailSide::Right,
            RailSide::Top,
            RailSide::Bottom,
        ] {
            assert_ne!(
                pos.orientation(),
                pos.shell_orientation(),
                "{pos:?}: shell_orientation must be perpendicular to orientation"
            );
        }
    }
}
