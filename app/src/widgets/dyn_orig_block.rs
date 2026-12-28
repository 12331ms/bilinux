//! A forward's original post (`.bilinux-dyn-forward` grey block), shared by
//! the dynamics card and the forward detail page:
//!
//! ```text
//! DynOrigBlock (Box, vertical, .bilinux-dyn-forward)
//! ├─ "@orig author" (accent) + time
//! ├─ nested ContentView (.bilinux-dyn-nested)
//! └─ unavailable notice (deleted / unsupported original)
//! ```
//!
//! Signals: the "@orig author" emits `owner-activated(mid, name)`, a picture
//! `pic-activated(index)`; both claim the press. Any other non-drag click on
//! an available original claims on release (so text drag-selection inside the
//! nested body runs first) and emits `orig-activated`; on an unavailable
//! original the block denies the press, so the click falls through (on the
//! card: the grid item opens the forward's detail).
//!
//! The card binds / unbinds the block on recycling; the detail page builds
//! one per successful load.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::DynForward;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib};

use crate::cover_cache::CoverCache;
use crate::feed_model::dyn_time_line;
use crate::player_tabs::TabSpec;
use crate::tab_open::TabOpenHooks;
use crate::widgets::dyn_content_view::ContentView;

/// Notice for a deleted / unsupported original without a server tip.
const UNAVAILABLE_TEXT: &str = "暂不支持显示此内容";

mod imp {
    use super::*;

    pub struct DynOrigBlock {
        pub(super) orig_row: gtk4::Box,
        pub(super) orig_name: gtk4::Label,
        pub(super) orig_time: gtk4::Label,
        pub(super) nested: ContentView,
        pub(super) unavailable: gtk4::Label,
        /// `(mid, name)` of the original's author; mid 0 while unbound or
        /// unavailable (the "@author" click is then inert).
        pub(super) orig_author: RefCell<(i64, String)>,
        /// The bound original can be opened (`DynForward::Orig`).
        pub(super) clickable: Cell<bool>,
        pub(super) bound_tab: RefCell<Option<TabSpec>>,
        pub(super) tab_open: RefCell<Option<TabOpenHooks>>,
        pub(super) menu_model: gio::Menu,
        pub(super) popover: RefCell<Option<gtk4::PopoverMenu>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DynOrigBlock {
        const NAME: &'static str = "BilinuxDynOrigBlock";
        type Type = super::DynOrigBlock;
        type ParentType = gtk4::Box;

        fn new() -> Self {
            Self {
                orig_row: gtk4::Box::builder()
                    .orientation(gtk4::Orientation::Horizontal)
                    .spacing(6)
                    .build(),
                orig_name: gtk4::Label::builder()
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .css_classes([crate::theme::DYN_ACCENT])
                    .build(),
                orig_time: gtk4::Label::builder()
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .xalign(0.0)
                    .css_classes(["bilinux-feed-caption", "dim-label"])
                    .build(),
                nested: ContentView::new_nested(),
                unavailable: gtk4::Label::builder()
                    .wrap(true)
                    .xalign(0.0)
                    .css_classes(["dim-label"])
                    .build(),
                orig_author: RefCell::new((0, String::new())),
                clickable: Cell::new(false),
                bound_tab: RefCell::new(None),
                tab_open: RefCell::new(None),
                menu_model: gio::Menu::new(),
                popover: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for DynOrigBlock {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("owner-activated")
                        .param_types([i64::static_type(), String::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("pic-activated")
                        .param_types([u32::static_type()])
                        .run_first()
                        .build(),
                    glib::subclass::Signal::builder("orig-activated")
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Vertical);
            obj.set_spacing(5);
            obj.add_css_class(crate::theme::DYN_FORWARD);

            self.orig_row.append(&self.orig_name);
            self.orig_row.append(&self.orig_time);
            self.nested.root.add_css_class(crate::theme::DYN_NESTED);
            obj.append(&self.orig_row);
            obj.append(&self.nested.root);
            obj.append(&self.unavailable);

            obj.hook_owner();
            let weak = obj.downgrade();
            self.nested.pics.connect_pic_activated(move |_, index| {
                if let Some(block) = weak.upgrade() {
                    block.emit_by_name::<()>("pic-activated", &[&index]);
                }
            });
            obj.hook_block();
            obj.unbind();
        }

        fn dispose(&self) {
            if let Some(popover) = self.popover.borrow_mut().take() {
                popover.popdown();
                if popover.parent().is_some() {
                    popover.unparent();
                }
            }
            self.nested.dispose();
        }
    }

    impl WidgetImpl for DynOrigBlock {}
    impl BoxImpl for DynOrigBlock {}
}

glib::wrapper! {
    pub struct DynOrigBlock(ObjectSubclass<imp::DynOrigBlock>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl DynOrigBlock {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Emitted when the "@orig author" is clicked.
    #[allow(clippy::type_complexity)] // glib connect_local callback: Fn(&Self, i64, &str)
    pub fn connect_owner_activated<F: Fn(&Self, i64, &str) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("owner-activated", false, move |values| {
            let block = values[0].get::<DynOrigBlock>().expect("block arg");
            let mid = values[1].get::<i64>().expect("mid arg");
            let name = values[2].get::<&str>().expect("name arg");
            f(&block, mid, name);
            None
        })
    }

    /// Emitted when one of the original's pictures is clicked.
    pub fn connect_pic_activated<F: Fn(&Self, u32) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("pic-activated", false, move |values| {
            let block = values[0].get::<DynOrigBlock>().expect("block arg");
            let index = values[1].get::<u32>().expect("index arg");
            f(&block, index);
            None
        })
    }

    /// Emitted when the rest of an available original is clicked.
    pub fn connect_orig_activated<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("orig-activated", false, move |values| {
            let block = values[0].get::<DynOrigBlock>().expect("block arg");
            f(&block);
            None
        })
    }

    /// Fill from `forward`; `now` / `offset` format the original's time
    /// (see `dyn_time_line`).
    pub fn bind(&self, forward: &DynForward, cache: &Rc<CoverCache>, now: i64, offset: i64) {
        let imp = self.imp();
        if let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
        *imp.bound_tab.borrow_mut() = crate::tab_open::spec_from_dyn_forward(forward);
        match forward {
            DynForward::Orig {
                author, content, ..
            } => {
                imp.orig_row.set_visible(true);
                imp.orig_name.set_label(&format!("@{}", author.name));
                let time = dyn_time_line(author, now, offset);
                imp.orig_time.set_visible(!time.is_empty());
                imp.orig_time.set_label(&time);
                *imp.orig_author.borrow_mut() = (author.mid, author.name.clone());
                imp.orig_name
                    .set_cursor_from_name((author.mid != 0).then_some("pointer"));
                imp.nested.bind(content, cache);
                imp.unavailable.set_visible(false);
                imp.clickable.set(true);
                self.add_css_class(crate::theme::DYN_FORWARD_CLICKABLE);
                self.set_cursor_from_name(Some("pointer"));
            }
            DynForward::Unavailable { tip } => {
                imp.orig_row.set_visible(false);
                *imp.orig_author.borrow_mut() = (0, String::new());
                imp.nested.unbind();
                imp.nested.root.set_visible(false);
                let tip = tip.trim();
                imp.unavailable.set_label(if tip.is_empty() {
                    UNAVAILABLE_TEXT
                } else {
                    tip
                });
                imp.unavailable.set_visible(true);
                imp.clickable.set(false);
                self.remove_css_class(crate::theme::DYN_FORWARD_CLICKABLE);
                self.set_cursor_from_name(None);
            }
        }
    }

    /// Empty everything; clicks are inert until the next `bind`.
    pub fn unbind(&self) {
        let imp = self.imp();
        *imp.bound_tab.borrow_mut() = None;
        if let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
        *imp.orig_author.borrow_mut() = (0, String::new());
        imp.clickable.set(false);
        self.remove_css_class(crate::theme::DYN_FORWARD_CLICKABLE);
        self.set_cursor_from_name(None);
        imp.orig_name.set_label("");
        imp.orig_time.set_label("");
        imp.nested.unbind();
    }

    /// Enable right-click tab-open menu (Bubble phase, yielding to `ContentView`
    /// text-selection "复制选中") and middle-click background open when the
    /// forwarded original is playable (video / PGC / live).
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
                if let Some(block) = weak.upgrade()
                    && let Some(spec) = block.imp().bound_tab.borrow().clone()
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
                if let Some(block) = weak.upgrade()
                    && let Some(spec) = block.imp().bound_tab.borrow().clone()
                {
                    hooks.replace_active(spec);
                }
            });
            group.add_action(&action);
        }
        self.insert_action_group("dyn-orig", Some(&group));

        // Bubble phase so `ContentView`'s "复制选中" on `nested.text` wins when
        // text is selected, and falls through here otherwise.
        let right = gtk4::GestureClick::new();
        right.set_button(gdk::BUTTON_SECONDARY);
        {
            let weak = self.downgrade();
            right.connect_pressed(move |gesture, _, x, y| {
                let Some(block) = weak.upgrade() else {
                    return;
                };
                if block.popup_tab_menu(Some((x, y))) {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                } else {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                }
            });
        }
        self.add_controller(right);

        let weak_guard = self.downgrade();
        let weak_fire = self.downgrade();
        crate::tab_open::install_middle_click(
            self,
            move || {
                weak_guard
                    .upgrade()
                    .is_some_and(|block| block.imp().bound_tab.borrow().is_some())
            },
            move || {
                if let Some(block) = weak_fire.upgrade()
                    && let Some(spec) = block.imp().bound_tab.borrow().clone()
                {
                    hooks.open_background(spec);
                }
            },
        );
    }

    pub fn popup_tab_menu(&self, at: Option<(f64, f64)>) -> bool {
        let imp = self.imp();
        if imp.bound_tab.borrow().is_none() {
            return false;
        }
        let Some(hooks) = imp.tab_open.borrow().clone() else {
            return false;
        };
        imp.menu_model.remove_all();
        crate::tab_open::append_tab_menu_section(
            &imp.menu_model,
            "dyn-orig",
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
        true
    }

    /// Handler for @ / link clicks in the original's body.
    pub fn set_on_link(&self, handler: Option<crate::link_open::LinkFn>) {
        self.imp().nested.set_on_link(handler);
    }

    /// Hover zoom of the original's video cover (0 = rest).
    pub fn set_zoom(&self, value: f64) {
        self.imp().nested.video.set_zoom(value);
    }

    pub fn set_narrow(&self, narrow: bool) {
        self.imp().nested.set_narrow(narrow);
    }

    pub(crate) fn dispose_popovers(&self) {
        let imp = self.imp();
        if let Some(popover) = imp.popover.borrow_mut().take() {
            popover.popdown();
            if popover.parent().is_some() {
                popover.unparent();
            }
        }
        imp.nested.dispose();
    }

    #[cfg(test)]
    pub(crate) fn test_popover_weak(&self) -> Option<glib::WeakRef<gtk4::PopoverMenu>> {
        self.imp().popover.borrow().as_ref().map(|p| p.downgrade())
    }

    #[cfg(test)]
    pub(crate) fn zoom(&self) -> f64 {
        self.imp().nested.video.zoom()
    }

    #[cfg(test)]
    pub(crate) fn is_clickable(&self) -> bool {
        self.imp().clickable.get()
    }

    #[cfg(test)]
    pub(crate) fn nested_text(&self) -> &crate::widgets::reply_text::ReplyText {
        &self.imp().nested.text
    }

    #[cfg(test)]
    pub(crate) fn nested_topic_btn(&self) -> &gtk4::Button {
        &self.imp().nested.topic_btn
    }

    /// The "@author" opens the original author's space. Claiming the press
    /// denies the click to the block and the grid item.
    fn hook_owner(&self) {
        let widget = &self.imp().orig_name;
        let click = gtk4::GestureClick::new();
        {
            let weak = self.downgrade();
            click.connect_pressed(move |gesture, _, _, _| {
                if let Some(block) = weak.upgrade()
                    && block.imp().orig_author.borrow().0 != 0
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                }
            });
        }
        {
            let weak = self.downgrade();
            click.connect_released(move |_, _, _, _| {
                let Some(block) = weak.upgrade() else {
                    return;
                };
                let (mid, name) = block.imp().orig_author.borrow().clone();
                if mid != 0 && !name.is_empty() {
                    block.emit_by_name::<()>("owner-activated", &[&mid, &name]);
                }
            });
        }
        widget.add_controller(click);
    }

    /// Non-drag clicks elsewhere on an available original open it. Children
    /// that claim their own presses ("@author", pictures) or drag gestures
    /// (`ReplyText` selection) see the event first; claiming on release lets
    /// drag selection cancel this click cleanly.
    fn hook_block(&self) {
        let click = gtk4::GestureClick::new();
        {
            let weak = self.downgrade();
            click.connect_pressed(move |gesture, _, _, _| {
                if weak.upgrade().is_none_or(|b| !b.imp().clickable.get()) {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                }
            });
        }
        {
            let weak = self.downgrade();
            click.connect_released(move |gesture, _, _, _| {
                if let Some(block) = weak.upgrade()
                    && block.imp().clickable.get()
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    block.emit_by_name::<()>("orig-activated", &[]);
                }
            });
        }
        self.add_controller(click);
    }
}

impl Default for DynOrigBlock {
    fn default() -> Self {
        Self::new()
    }
}
