//! One dynamics-feed card (every kept entry kind: video, picture / text /
//! article, plain text, forward, live room / pgc / ugc season on the video
//! block, courses / music / medialist / common share on the compact strip),
//! laid out after PiliPlus:
//!
//! ```text
//! DynCard (Widget, BinLayout; shadowless flat hover highlight)
//! └─ surface (Box, .bilinux-feed-card .bilinux-dyn-card, margin 12)
//!    ├─ author row: Avatar 36 | name / "time · action" | 「置顶」
//!    ├─ top ContentView: title · ReplyText · DynVideoBlock · DynFeedPics ·
//!    │    DynCompactBlock
//!    ├─ DynOrigBlock (.bilinux-dyn-forward): "@orig author" + time,
//!    │    nested ContentView (.bilinux-dyn-nested) or an unavailable notice
//!    └─ DynActionRow: forward / like buttons, read-only comment count
//! ```
//!
//! Hover-only flat feedback via `card_motion::snapshot_flat_card` (subtle
//! tinted overlay and video-cover zoom; no drop shadow, no vertical lift, and
//! no press scale).
//!
//! Every block is built once per card; `bind` only fills and toggles
//! visibility, so recycled cards never rebuild widgets. The avatar / name
//! and the "@orig author" emit `owner-activated(mid, name)`; picture cells
//! emit `pic-activated(nested, index)`; the rest of an available forwarded
//! original emits `orig-activated`. All three claim the press so the grid
//! item does not also activate; every other click (including an
//! unavailable original) activates the item.
//!
//! The action row's buttons claim their own clicks too (see
//! `dyn_action_row`), and so do @ / links in either body (`set_on_link`).
//!
//! `DynObject` is the `gio::ListStore` item wrapping a
//! `bili_api::DynamicsEntry` and holding its shared [`DynState`]; the
//! dynamics grid factory (home page) binds cards from it.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use bili_api::DynBody;
#[cfg(test)]
use bili_api::{DynContent, DynLive, DynMedia, MediaKind};
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::dyn_interact::{DynActions, DynState, DynStateStore, RepostTarget};
use crate::feed_model::{FEED_CARD_MARGIN, FEED_CELL_WIDTH, dyn_time_line};
use crate::player_tabs::TabSpec;
use crate::tab_open::TabOpenHooks;
use crate::widgets::card_motion::{CardMotion, snapshot_flat_card};
use crate::widgets::dyn_action_row::DynActionRow;
use crate::widgets::dyn_content_view::ContentView;
use crate::widgets::dyn_orig_block::DynOrigBlock;
use crate::widgets::stats_row::local_now;

/// Avatar size (logical px).
const AVATAR_SIZE: i32 = 36;
/// Avatar download size (device px; square crop).
const AVATAR_PX: u32 = 96;
// gio list-store item wrapping a bili_api::DynamicsEntry (read-only) and
// owning the entry's shared like / forward state.
glib::wrapper! {
    pub struct DynObject(ObjectSubclass<imp::DynObjectImp>);
}

mod imp {
    use super::*;

    pub struct DynObjectImp {
        pub entry: OnceCell<bili_api::DynamicsEntry>,
        pub state: OnceCell<DynState>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DynObjectImp {
        type ParentType = glib::Object;
        type Type = super::DynObject;
        const NAME: &'static str = "BilinuxDynObject";

        fn new() -> Self {
            Self {
                entry: OnceCell::new(),
                state: OnceCell::new(),
            }
        }
    }

    impl ObjectImpl for DynObjectImp {}
}

impl DynObject {
    /// `store` hands out the state shared with every other open view of
    /// the same dynamic (refreshed from this entry's counts).
    pub(crate) fn new(entry: bili_api::DynamicsEntry, store: &DynStateStore) -> Self {
        let this: Self = glib::Object::new();
        let state = store.state(&entry.dyn_id, &entry.stat);
        this.imp().state.set(state).expect("dyn state set once");
        this.imp().entry.set(entry).expect("dyn entry set once");
        this
    }

    pub fn state(&self) -> &DynState {
        self.imp()
            .state
            .get()
            .expect("dyn state set in constructor")
    }

    pub fn entry(&self) -> &bili_api::DynamicsEntry {
        self.imp()
            .entry
            .get()
            .expect("dyn entry set in constructor")
    }
}

mod card_imp {
    use super::*;

    pub struct DynCard {
        /// The visible card; DynCard's only child.
        pub(super) surface: gtk4::Box,
        pub(super) avatar: adw::Avatar,
        pub(super) name: gtk4::Label,
        pub(super) time: gtk4::Label,
        pub(super) pinned: gtk4::Label,
        pub(super) top: ContentView,
        pub(super) forward: DynOrigBlock,
        pub(super) actions: DynActionRow,
        /// `(mid, name)` of the author; mid 0 while unbound (clicks are
        /// then inert).
        pub(super) author: RefCell<(i64, String)>,
        /// Avatar URL requested for this bind cycle (late-result guard).
        pub(super) avatar_url: RefCell<Option<String>>,
        /// `notify::dark` handler on the style manager (shadow set switch);
        /// disconnected in `dispose`.
        pub(super) dark_handler: RefCell<Option<glib::SignalHandlerId>>,
        /// Hover lift state and animation (no press).
        pub(super) motion: Rc<CardMotion>,
        pub(super) narrow: Cell<bool>,
        pub(super) bound_tab: RefCell<Option<TabSpec>>,
        pub(super) tab_open: RefCell<Option<TabOpenHooks>>,
        pub(super) menu_model: gio::Menu,
        pub(super) popover: RefCell<Option<gtk4::PopoverMenu>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for DynCard {
        type ParentType = gtk4::Widget;
        type Type = super::DynCard;
        const NAME: &'static str = "BilinuxDynCard";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }

        fn new() -> Self {
            let caption = |classes: &[&str]| {
                gtk4::Label::builder()
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .single_line_mode(true)
                    .xalign(0.0)
                    .css_classes(classes.to_vec())
                    .build()
            };
            Self {
                surface: gtk4::Box::new(gtk4::Orientation::Vertical, 0),
                avatar: adw::Avatar::new(AVATAR_SIZE, None, true),
                name: gtk4::Label::builder()
                    .ellipsize(gtk4::pango::EllipsizeMode::End)
                    .single_line_mode(true)
                    .xalign(0.0)
                    .halign(gtk4::Align::Start)
                    .css_classes([crate::theme::DYN_AUTHOR_NAME])
                    .build(),
                time: caption(&[crate::theme::DYN_AUTHOR_TIME, "dim-label"]),
                pinned: gtk4::Label::builder()
                    .label("置顶")
                    .valign(gtk4::Align::Center)
                    .css_classes(["caption", crate::theme::DYN_PINNED])
                    .build(),
                top: ContentView::new(),
                forward: DynOrigBlock::new(),
                actions: DynActionRow::new(),
                author: RefCell::new((0, String::new())),
                avatar_url: RefCell::new(None),
                dark_handler: RefCell::new(None),
                motion: CardMotion::new(),
                narrow: Cell::new(false),
                bound_tab: RefCell::new(None),
                tab_open: RefCell::new(None),
                menu_model: gio::Menu::new(),
                popover: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for DynCard {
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
                        .param_types([bool::static_type(), u32::static_type()])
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

            // Author row.
            self.avatar.set_valign(gtk4::Align::Center);
            let text_col = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(0)
                .valign(gtk4::Align::Center)
                .hexpand(true)
                .build();
            text_col.append(&self.name);
            text_col.append(&self.time);
            let author_row = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(10)
                .margin_top(0)
                .build();
            author_row.append(&self.avatar);
            author_row.append(&text_col);
            author_row.append(&self.pinned);

            // Content.
            self.top.root.set_margin_top(12);

            // Forward block.
            self.forward.set_margin_top(12);

            // Same surface / margin split as FeedCard: the margin holds the
            // shadow drawn by `snapshot`. The inner body holds horizontal /
            // top padding so the bottom action bar spans edge-to-edge.
            let body = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .css_classes([crate::theme::DYN_CARD_BODY])
                .build();
            body.append(&author_row);
            body.append(&self.top.root);
            body.append(&self.forward);

            self.surface
                .set_css_classes(&["bilinux-feed-card", "bilinux-dyn-card"]);
            self.surface.set_margin_top(FEED_CARD_MARGIN);
            self.surface.set_margin_bottom(FEED_CARD_MARGIN);
            self.surface.set_margin_start(FEED_CARD_MARGIN);
            self.surface.set_margin_end(FEED_CARD_MARGIN);
            self.surface.append(&body);
            self.surface.append(&self.actions);
            self.surface.set_parent(&*obj);
            obj.set_width_request(FEED_CELL_WIDTH);
            // A grid row is as tall as its tallest card; keep the card shell
            // at its own height instead of stretching it to the row.
            obj.set_valign(gtk4::Align::Start);

            // Hover only (no press scale); it also zooms both video covers.
            // Weak so the closure (owned by the card) does not hold them.
            let video = self.top.video.downgrade();
            let forward = self.forward.downgrade();
            self.motion.install_hover(&*obj, move |value| {
                if let Some(video) = video.upgrade() {
                    video.set_zoom(value);
                }
                if let Some(forward) = forward.upgrade() {
                    forward.set_zoom(value);
                }
            });

            // Dark / light flip picks the other shadow set: redraw once.
            let weak = obj.downgrade();
            let handler = adw::StyleManager::default().connect_dark_notify(move |_| {
                if let Some(card) = weak.upgrade() {
                    card.queue_draw();
                }
            });
            *self.dark_handler.borrow_mut() = Some(handler);

            obj.hook_owner(self.avatar.upcast_ref());
            obj.hook_owner(self.name.upcast_ref());
            let weak = obj.downgrade();
            self.top.pics.connect_pic_activated(move |_, index| {
                if let Some(card) = weak.upgrade() {
                    card.emit_by_name::<()>("pic-activated", &[&false, &index]);
                }
            });
            // The original block's own clicks, re-emitted by the card.
            let weak = obj.downgrade();
            self.forward.connect_owner_activated(move |_, mid, name| {
                if let Some(card) = weak.upgrade() {
                    card.emit_by_name::<()>("owner-activated", &[&mid, &name]);
                }
            });
            let weak = obj.downgrade();
            self.forward.connect_pic_activated(move |_, index| {
                if let Some(card) = weak.upgrade() {
                    card.emit_by_name::<()>("pic-activated", &[&true, &index]);
                }
            });
            let weak = obj.downgrade();
            self.forward.connect_orig_activated(move |_| {
                if let Some(card) = weak.upgrade() {
                    card.emit_by_name::<()>("orig-activated", &[]);
                }
            });
        }

        fn dispose(&self) {
            if let Some(handler) = self.dark_handler.borrow_mut().take() {
                adw::StyleManager::default().disconnect(handler);
            }
            if let Some(popover) = self.popover.borrow_mut().take() {
                popover.popdown();
                if popover.parent().is_some() {
                    popover.unparent();
                }
            }
            self.top.dispose();
            self.forward.dispose_popovers();
            self.stop_motion();
            self.surface.unparent();
        }
    }

    impl WidgetImpl for DynCard {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            snapshot_flat_card(&*self.obj(), &self.surface, snapshot, self.motion.hover());
        }
    }

    impl DynCard {
        /// Stop the hover animation (no further callbacks) and return hover
        /// and both cover zooms to rest. Recycled cards start clean.
        pub(super) fn stop_motion(&self) {
            self.motion.stop();
            self.top.video.set_zoom(0.0);
            self.forward.set_zoom(0.0);
        }
    }
}

glib::wrapper! {
    pub struct DynCard(ObjectSubclass<card_imp::DynCard>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl DynCard {
    pub fn set_narrow(&self, narrow: bool) {
        let imp = self.imp();
        if imp.narrow.replace(narrow) == narrow {
            return;
        }
        if narrow {
            imp.surface.add_css_class(crate::theme::DYN_CARD_NARROW);
        } else {
            imp.surface.remove_css_class(crate::theme::DYN_CARD_NARROW);
        }
        imp.top.set_narrow(narrow);
        imp.forward.set_narrow(narrow);
    }

    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Emitted when the avatar / name or the forward's "@author" is clicked.
    #[allow(clippy::type_complexity)] // glib connect_local callback: Fn(&Self, i64, &str)
    pub fn connect_owner_activated<F: Fn(&Self, i64, &str) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("owner-activated", false, move |values| {
            let card = values[0].get::<DynCard>().expect("card arg");
            let mid = values[1].get::<i64>().expect("mid arg");
            let name = values[2].get::<&str>().expect("name arg");
            f(&card, mid, name);
            None
        })
    }

    /// Emitted when a picture is clicked: `nested` is true for the
    /// forwarded original's pictures, `index` is the picture's position.
    pub fn connect_pic_activated<F: Fn(&Self, bool, u32) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("pic-activated", false, move |values| {
            let card = values[0].get::<DynCard>().expect("card arg");
            let nested = values[1].get::<bool>().expect("nested arg");
            let index = values[2].get::<u32>().expect("index arg");
            f(&card, nested, index);
            None
        })
    }

    /// Emitted when the rest of an available forwarded original is clicked
    /// (the card's item activation opens the forward itself).
    pub fn connect_orig_activated<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("orig-activated", false, move |values| {
            let card = values[0].get::<DynCard>().expect("card arg");
            f(&card);
            None
        })
    }

    /// Handler for @ / link clicks in the card's body and in a forwarded
    /// original's body. A click on a link only opens the link.
    pub fn set_on_link(&self, handler: Option<crate::link_open::LinkFn>) {
        let imp = self.imp();
        imp.top.set_on_link(handler.clone());
        imp.forward.set_on_link(handler);
    }

    /// Enable right-click tab-open menu (Bubble phase on `surface` so
    /// `ContentView`'s "复制选中" wins when text is selected, and keeping
    /// `DynCard` root controllers untouched) and middle-click background open
    /// on playable dynamics and forwarded playable originals.
    pub fn set_tab_open(&self, hooks: TabOpenHooks) {
        let imp = self.imp();
        if imp.tab_open.borrow().is_some() {
            return;
        }
        *imp.tab_open.borrow_mut() = Some(hooks.clone());
        imp.forward.set_tab_open(hooks.clone());

        let group = gio::SimpleActionGroup::new();
        {
            let action = gio::SimpleAction::new("open-bg", None);
            let weak = self.downgrade();
            let hooks = hooks.clone();
            action.connect_activate(move |_, _| {
                if let Some(card) = weak.upgrade()
                    && let Some(spec) = card.imp().bound_tab.borrow().clone()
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
                if let Some(card) = weak.upgrade()
                    && let Some(spec) = card.imp().bound_tab.borrow().clone()
                {
                    hooks.replace_active(spec);
                }
            });
            group.add_action(&action);
        }
        imp.surface.insert_action_group("dyn-card", Some(&group));

        let right = gtk4::GestureClick::new();
        right.set_button(gdk::BUTTON_SECONDARY);
        {
            let weak = self.downgrade();
            right.connect_pressed(move |gesture, _, x, y| {
                let Some(card) = weak.upgrade() else {
                    return;
                };
                if card.popup_tab_menu(Some((x, y))) {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                } else {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                }
            });
        }
        imp.surface.add_controller(right);

        let weak_guard = self.downgrade();
        let weak_fire = self.downgrade();
        crate::tab_open::install_middle_click(
            &imp.surface,
            move || {
                weak_guard
                    .upgrade()
                    .is_some_and(|card| card.imp().bound_tab.borrow().is_some())
            },
            move || {
                if let Some(card) = weak_fire.upgrade()
                    && let Some(spec) = card.imp().bound_tab.borrow().clone()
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
            "dyn-card",
            hooks.can_replace_active(),
        );
        let popover = imp
            .popover
            .borrow_mut()
            .get_or_insert_with(|| {
                let popover = gtk4::PopoverMenu::from_model(Some(&imp.menu_model));
                popover.set_has_arrow(false);
                popover.set_halign(gtk4::Align::Start);
                popover.set_parent(&imp.surface);
                popover
            })
            .clone();
        let (x, y) = at.unwrap_or((
            f64::from(imp.surface.width()) / 2.0,
            f64::from(imp.surface.height()) / 2.0,
        ));
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.popup();
        true
    }

    /// Fill the card from `object` and fetch its images through the shared
    /// texture cache. `actions` makes the like / forward buttons work
    /// (`None`: read-only).
    pub fn bind(
        &self,
        object: &DynObject,
        cache: &Rc<CoverCache>,
        actions: Option<&Rc<DynActions>>,
    ) {
        let imp = self.imp();
        if let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
        let entry = object.entry();
        *imp.bound_tab.borrow_mut() = crate::tab_open::spec_from_dyn_entry(entry);
        let (now, offset) = local_now();

        // Author row.
        let author = &entry.author;
        imp.name.set_label(&author.name);
        imp.avatar
            .set_text((!author.name.is_empty()).then_some(author.name.as_str()));
        imp.avatar.set_custom_image(None::<&gdk::Texture>);
        let time = dyn_time_line(author, now, offset);
        imp.time.set_visible(!time.is_empty());
        imp.time.set_label(&time);
        imp.pinned.set_visible(entry.pinned);
        *imp.author.borrow_mut() = (author.mid, author.name.clone());
        // A pgc author (a season, mid 0) opens nothing: no link cursor.
        let cursor = (author.mid != 0).then_some("pointer");
        imp.avatar.set_cursor_from_name(cursor);
        imp.name.set_cursor_from_name(cursor);
        *imp.avatar_url.borrow_mut() = None;
        if !author.face.is_empty() {
            // Avatars are square; the suffix only bounds the download size.
            let url = bili_api::cover_url(&author.face, AVATAR_PX, AVATAR_PX);
            *imp.avatar_url.borrow_mut() = Some(url.clone());
            let alive_weak = self.downgrade();
            let alive_guard = url.clone();
            let weak = self.downgrade();
            let guard = url.clone();
            cache.request_while(
                &url,
                move || {
                    alive_weak.upgrade().is_some_and(|card| {
                        card.imp().avatar_url.borrow().as_deref() == Some(alive_guard.as_str())
                    })
                },
                move |texture| {
                    if let Some(card) = weak.upgrade()
                        && card.imp().avatar_url.borrow().as_deref() == Some(guard.as_str())
                        && let Some(texture) = texture
                    {
                        card.imp().avatar.set_custom_image(Some(texture));
                    }
                },
            );
        }

        // Own content (a forward's caption; its body goes below).
        imp.top.bind(&entry.content, cache);

        // Forward block.
        match &entry.content.body {
            DynBody::Forward(forward) => {
                imp.forward.set_visible(true);
                imp.forward.bind(forward, cache, now, offset);
            }
            _ => {
                imp.forward.set_visible(false);
                imp.forward.unbind();
            }
        }

        // Action row: forward · comment · like (a forward reposts itself
        // with its comment chained).
        imp.actions.bind(
            object.state(),
            entry.stat.comment,
            actions.cloned(),
            RepostTarget::of_entry(entry),
        );
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        imp.stop_motion();
        *imp.bound_tab.borrow_mut() = None;
        if let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
        *imp.avatar_url.borrow_mut() = None;
        *imp.author.borrow_mut() = (0, String::new());
        imp.avatar.set_custom_image(None::<&gdk::Texture>);
        imp.avatar.set_text(None);
        imp.name.set_label("");
        imp.time.set_label("");
        imp.top.unbind();
        imp.forward.unbind();
        imp.actions.unbind();
    }

    /// Clicks on `widget` open the author's space. Claiming the press denies
    /// the click to the GridView's own gesture (no item activation).
    fn hook_owner(&self, widget: &gtk4::Widget) {
        widget.set_cursor_from_name(Some("pointer"));
        let click = gtk4::GestureClick::new();
        {
            let weak = self.downgrade();
            click.connect_pressed(move |gesture, _, _, _| {
                if let Some(card) = weak.upgrade()
                    && card.imp().author.borrow().0 != 0
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                }
            });
        }
        {
            let weak = self.downgrade();
            click.connect_released(move |_, _, _, _| {
                let Some(card) = weak.upgrade() else {
                    return;
                };
                let (mid, name) = card.imp().author.borrow().clone();
                if mid != 0 && !name.is_empty() {
                    card.emit_by_name::<()>("owner-activated", &[&mid, &name]);
                }
            });
        }
        widget.add_controller(click);
    }

    #[cfg(test)]
    pub(crate) fn test_top_topic_btn(&self) -> gtk4::Button {
        self.imp().top.topic_btn.clone()
    }

    #[cfg(test)]
    pub(crate) fn test_top_text(&self) -> crate::widgets::reply_text::ReplyText {
        self.imp().top.text.clone()
    }

    #[cfg(test)]
    pub(crate) fn test_orig_topic_btn(&self) -> gtk4::Button {
        self.imp().forward.nested_topic_btn().clone()
    }

    #[cfg(test)]
    pub(crate) fn test_orig_text(&self) -> crate::widgets::reply_text::ReplyText {
        self.imp().forward.nested_text().clone()
    }
}

impl Default for DynCard {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // GDK_BACKEND=x11 xvfb-run -a cargo test -p bilinux dyn_card_widget_checks -- --ignored --test-threads=1
    // One test: GTK may only be initialised on one thread per process.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn dyn_card_widget_checks() {
        adw::init().expect("display");
        unbind_resets_hover_and_zoom();
        hover_only_installs_no_click();
        surface_fills_the_cell_inset_by_the_margin();
        binds_new_kinds_and_back();
        forward_block_clicks_only_on_available_original();
        narrow_state_updates_recycled_blocks();
        grid_drag_and_click_disambiguation();
        tab_open_context_menu_selection_priority_and_zero_cycles();
    }

    fn tab_open_context_menu_selection_priority_and_zero_cycles() {
        let app = adw::Application::builder()
            .application_id("io.github._12331ms.Bilinux.DynCardTabOpenTest")
            .flags(gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gio::Cancellable::NONE).expect("register app");
        let sentinel = gtk4::Window::builder().application(&app).build();
        let coord = crate::app_coordinator::AppCoordinator::new(
            &app,
            std::time::Duration::from_secs(60),
            "no".to_owned(),
            crate::VideoPath::Offload,
        )
        .expect("coordinator");
        let toasts = adw::ToastOverlay::new();
        let hooks = TabOpenHooks::for_main(&coord, &toasts);

        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let store = DynStateStore::new();

        let card = DynCard::new();
        card.set_tab_open(hooks);
        // Root `DynCard` controllers must still contain only EventControllerMotion.
        assert_eq!(
            controllers(&card),
            vec![gtk4::EventControllerMotion::static_type()],
            "set_tab_open must attach to surface, not DynCard root"
        );

        let mut video_entry = entry(
            7,
            DynBody::Video(bili_api::DynVideo {
                item: bili_api::FeedItem {
                    bvid: "BV1GJ411x7h7".into(),
                    cid: 0,
                    title: "动态视频".into(),
                    owner_name: "UP".into(),
                    owner_mid: 7,
                    cover: String::new(),
                    duration: 120,
                    view: 100,
                    danmaku: None,
                    like: None,
                    pubdate: 0,
                    rank: None,
                    dislike: None,
                },
                danmaku: 1,
            }),
        );
        video_entry.content.nodes = vec![bili_api::RichNode::Text(
            "视频动态配文用于测试正文选区优先于右键标签菜单".into(),
        )];
        card.bind(&DynObject::new(video_entry, &store), &cache, None);

        let holder = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        holder.append(&card);
        toasts.set_child(Some(&holder));
        let win = adw::ApplicationWindow::builder()
            .application(&app)
            .decorated(false)
            .default_width(520)
            .default_height(520)
            .content(&toasts)
            .build();
        win.present();
        let pump_ms = |ms: u64| {
            let ctx = glib::MainContext::default();
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                while ctx.iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        pump_ms(120);

        // Playable dynamic opens tab menu and queues background tab.
        assert!(card.popup_tab_menu(Some((20.0, 20.0))));
        pump_ms(40);
        let card_popover = card
            .imp()
            .popover
            .borrow()
            .clone()
            .expect("dyn card popover");
        let weak_card_popover = card_popover.downgrade();
        assert!(!card_popover.has_arrow());
        assert!(card_popover.is_visible());
        card.imp()
            .surface
            .activate_action("dyn-card.open-bg", None)
            .expect("dyn-card open-bg");
        assert_eq!(
            coord.pending_background_keys(),
            vec![crate::player_tabs::TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 0
            }]
        );
        card_popover.popdown();
        pump_ms(40);

        // When body text has a selection, right-clicking on the text must let
        // `ContentView`'s "复制选中" win (dyn-card's popover stays hidden).
        if std::process::Command::new("xdotool")
            .arg("--version")
            .output()
            .is_ok()
        {
            let text = &card.imp().top.text;
            text.select_range_for_test(0, "视频动态".len());
            assert!(text.has_selection());
            if let Some(pt) = text.compute_point(
                &win,
                &gtk4::graphene::Point::new(16.0, text.height() as f32 / 2.0),
            ) {
                let _ = std::process::Command::new("xdotool")
                    .args([
                        "mousemove",
                        &(pt.x().round() as i32).to_string(),
                        &(pt.y().round() as i32).to_string(),
                    ])
                    .status();
                let _ = std::process::Command::new("xdotool")
                    .args(["mousedown", "3"])
                    .status();
                let _ = std::process::Command::new("xdotool")
                    .args(["mouseup", "3"])
                    .status();
                pump_ms(80);
                assert!(
                    !card_popover.is_visible(),
                    "ContentView copy-selection must win over DynCard tab menu when text is selected"
                );
            }
            text.clear_selection();
        }

        // Forwarded playable original: outer card has no tab menu, DynOrigBlock does.
        let orig = bili_api::DynForward::Orig {
            dyn_id: "99".into(),
            author: bili_api::DynAuthor {
                mid: 5,
                name: "原作者".into(),
                ..Default::default()
            },
            content: DynContent {
                topic: None,
                title: None,
                nodes: Vec::new(),
                truncated: false,
                article: false,
                body: DynBody::Live(DynLive {
                    room_id: 88888,
                    title: "转发直播".into(),
                    cover: String::new(),
                    live: true,
                    area: String::new(),
                    watched: String::new(),
                }),
            },
        };
        card.bind(
            &DynObject::new(entry(7, DynBody::Forward(Box::new(orig))), &store),
            &cache,
            None,
        );
        pump_ms(60);
        assert!(
            !card.popup_tab_menu(Some((10.0, 10.0))),
            "outer forward card must not claim tab menu"
        );
        assert!(card.imp().forward.popup_tab_menu(Some((20.0, 20.0))));
        pump_ms(40);
        let weak_forward_popover = card.imp().forward.test_popover_weak();
        card.imp()
            .forward
            .activate_action("dyn-orig.open-bg", None)
            .expect("dyn-orig open-bg");
        assert_eq!(
            coord.pending_background_keys().last(),
            Some(&crate::player_tabs::TabKey::Live { room_id: 88888 })
        );

        let weak_card = card.downgrade();
        card.unbind();
        pump_ms(40);
        drop(card_popover);
        holder.remove(&card);
        drop(card);
        win.close();
        pump_ms(80);
        assert!(
            weak_card.upgrade().is_none(),
            "DynCard must drop cleanly with zero cycles"
        );
        assert!(
            weak_card_popover.upgrade().is_none(),
            "DynCard PopoverMenu must drop cleanly"
        );
        assert!(
            weak_forward_popover.and_then(|w| w.upgrade()).is_none(),
            "DynOrigBlock PopoverMenu must drop cleanly"
        );
        sentinel.destroy();
        drop(coord);
        pump_ms(40);
    }

    /// Real X11 drag/click check inside a `GtkGridView` with
    /// `single_click_activate = true`: dragging text in card body or
    /// `DynOrigBlock` selects without firing `orig-activated` or `activate`;
    /// non-drag click with no selection fires the expected host action once.
    fn grid_drag_and_click_disambiguation() {
        if std::process::Command::new("xdotool")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let state_store = DynStateStore::new();
        let orig = bili_api::DynForward::Orig {
            dyn_id: "2".into(),
            author: bili_api::DynAuthor {
                mid: 5,
                name: "原作者".into(),
                ..Default::default()
            },
            content: DynContent {
                topic: Some(bili_api::DynTopic {
                    id: 20,
                    name: "原动态话题".into(),
                    jump_url: String::new(),
                }),
                title: None,
                nodes: vec![bili_api::RichNode::Text(
                    "转发原动态正文很长用来测试拖选与点击".into(),
                )],
                truncated: false,
                article: false,
                body: DynBody::Text,
            },
        };
        let mut fwd = entry(7, DynBody::Forward(Box::new(orig)));
        fwd.content.topic = Some(bili_api::DynTopic {
            id: 10,
            name: "顶层话题".into(),
            jump_url: "https://m.bilibili.com/topic-detail?topic_id=10".into(),
        });
        fwd.content.nodes = vec![bili_api::RichNode::Text(
            "卡片顶部正文很长用来测试拖选与点击".into(),
        )];

        let list = gtk4::gio::ListStore::new::<DynObject>();
        list.append(&DynObject::new(fwd, &state_store));
        let sel_model = gtk4::NoSelection::new(Some(list));
        let factory = gtk4::SignalListItemFactory::new();
        let orig_hits = Rc::new(Cell::new(0u32));
        let link_hits: Rc<RefCell<Vec<crate::link_open::RichLink>>> =
            Rc::new(RefCell::new(Vec::new()));
        let card_slot: Rc<RefCell<Option<DynCard>>> = Rc::new(RefCell::new(None));
        {
            let orig_hits = Rc::clone(&orig_hits);
            let link_hits = Rc::clone(&link_hits);
            let card_slot = Rc::clone(&card_slot);
            factory.connect_setup(move |_, item| {
                let li = item.downcast_ref::<gtk4::ListItem>().expect("list item");
                let c = DynCard::new();
                let oh = Rc::clone(&orig_hits);
                c.connect_orig_activated(move |_| oh.set(oh.get() + 1));
                let lh = Rc::clone(&link_hits);
                c.set_on_link(Some(Rc::new(move |link| {
                    lh.borrow_mut().push(link.clone())
                })));
                *card_slot.borrow_mut() = Some(c.clone());
                li.set_child(Some(&c));
            });
        }
        {
            let cache = Rc::clone(&cache);
            factory.connect_bind(move |_, item| {
                let li = item.downcast_ref::<gtk4::ListItem>().expect("list item");
                let obj = li.item().and_downcast::<DynObject>().expect("obj");
                let c = li.child().and_downcast::<DynCard>().expect("card");
                c.bind(&obj, &cache, None);
            });
        }
        let grid = gtk4::GridView::new(Some(sel_model), Some(factory));
        grid.set_single_click_activate(true);
        let grid_hits = Rc::new(Cell::new(0u32));
        {
            let gh = Rc::clone(&grid_hits);
            grid.connect_activate(move |_, _| gh.set(gh.get() + 1));
        }

        let win = gtk4::Window::new();
        win.set_decorated(false);
        win.set_default_size(600, 500);
        win.set_child(Some(&grid));
        win.present();
        let ctx = glib::MainContext::default();
        let pump_ms = |ms: u64| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < deadline {
                while ctx.iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        pump_ms(200);
        let xdo = |args: &[&str]| {
            let st = std::process::Command::new("xdotool")
                .args(args)
                .status()
                .expect("xdotool");
            assert!(st.success(), "xdotool {args:?} failed");
            pump_ms(80);
        };

        let card = card_slot.borrow().clone().expect("bound card");

        // 0. Clicking top topic & forwarded original topic buttons fires on_link
        // without triggering orig-activated or GridView activation.
        let top_topic = &card.imp().top.topic_btn;
        assert!(top_topic.is_visible());
        let top_tpt = top_topic
            .compute_point(
                &win,
                &gtk4::graphene::Point::new(
                    top_topic.width() as f32 / 2.0,
                    top_topic.height() as f32 / 2.0,
                ),
            )
            .expect("top topic point");
        xdo(&[
            "mousemove",
            &(top_tpt.x().round() as i32).to_string(),
            &(top_tpt.y().round() as i32).to_string(),
        ]);
        xdo(&["mousedown", "1"]);
        xdo(&["mouseup", "1"]);

        let orig_topic = card.imp().forward.nested_topic_btn();
        assert!(orig_topic.is_visible());
        let orig_tpt = orig_topic
            .compute_point(
                &win,
                &gtk4::graphene::Point::new(
                    orig_topic.width() as f32 / 2.0,
                    orig_topic.height() as f32 / 2.0,
                ),
            )
            .expect("orig topic point");
        xdo(&[
            "mousemove",
            &(orig_tpt.x().round() as i32).to_string(),
            &(orig_tpt.y().round() as i32).to_string(),
        ]);
        xdo(&["mousedown", "1"]);
        xdo(&["mouseup", "1"]);

        assert_eq!(
            *link_hits.borrow(),
            vec![
                crate::link_open::RichLink::Open(bili_api::RichTarget::Url(
                    "https://m.bilibili.com/topic-detail?topic_id=10".into()
                )),
                crate::link_open::RichLink::Open(bili_api::RichTarget::Search("原动态话题".into())),
            ]
        );
        assert_eq!(
            orig_hits.get(),
            0,
            "topic click must not emit orig-activated"
        );
        assert_eq!(grid_hits.get(), 0, "topic click must not activate GridView");

        // 1. Drag in DynOrigBlock nested text -> selects, 0 orig_hits, 0 grid_hits.
        let orig_text = card.imp().forward.nested_text();
        let opt = orig_text
            .compute_point(
                &win,
                &gtk4::graphene::Point::new(8.0, orig_text.height() as f32 / 2.0),
            )
            .expect("orig text point");
        let (ox0, oy0) = (opt.x().round() as i32, opt.y().round() as i32);
        let ox1 = ox0 + 90;
        xdo(&["mousemove", &ox0.to_string(), &oy0.to_string()]);
        xdo(&["mousedown", "1"]);
        xdo(&[
            "mousemove",
            &((ox0 + ox1) / 2).to_string(),
            &oy0.to_string(),
        ]);
        xdo(&["mousemove", &ox1.to_string(), &oy0.to_string()]);
        xdo(&["mouseup", "1"]);
        assert!(orig_text.has_selection(), "drag selects forward body text");
        assert_eq!(orig_hits.get(), 0, "drag must not emit orig-activated");
        assert_eq!(grid_hits.get(), 0, "drag must not activate GridView");

        // Clear selection with single click -> 0 orig_hits, 0 grid_hits.
        xdo(&["mousemove", &ox0.to_string(), &oy0.to_string()]);
        xdo(&["mousedown", "1"]);
        xdo(&["mouseup", "1"]);
        assert!(!orig_text.has_selection());
        assert_eq!(orig_hits.get(), 0);
        assert_eq!(grid_hits.get(), 0);

        // Fresh click on forward body -> orig_hits == 1, grid_hits == 0.
        pump_ms(500);
        xdo(&["mousemove", &ox0.to_string(), &oy0.to_string()]);
        xdo(&["mousedown", "1"]);
        xdo(&["mouseup", "1"]);
        assert_eq!(
            orig_hits.get(),
            1,
            "plain click on forward emits orig-activated once"
        );
        assert_eq!(
            grid_hits.get(),
            0,
            "forward click must not activate GridView"
        );

        // 2. Drag in card top body -> selects, 0 grid_hits; clear -> 0; fresh click -> 1.
        let top_text = &card.imp().top.text;
        let tpt = top_text
            .compute_point(
                &win,
                &gtk4::graphene::Point::new(8.0, top_text.height() as f32 / 2.0),
            )
            .expect("top text point");
        let (tx0, ty0) = (tpt.x().round() as i32, tpt.y().round() as i32);
        let tx1 = tx0 + 90;
        xdo(&["mousemove", &tx0.to_string(), &ty0.to_string()]);
        xdo(&["mousedown", "1"]);
        xdo(&[
            "mousemove",
            &((tx0 + tx1) / 2).to_string(),
            &ty0.to_string(),
        ]);
        xdo(&["mousemove", &tx1.to_string(), &ty0.to_string()]);
        xdo(&["mouseup", "1"]);
        assert!(top_text.has_selection(), "drag selects card top body");
        assert_eq!(
            grid_hits.get(),
            0,
            "card body drag must not activate GridView"
        );

        xdo(&["mousemove", &tx0.to_string(), &ty0.to_string()]);
        xdo(&["mousedown", "1"]);
        xdo(&["mouseup", "1"]);
        assert!(!top_text.has_selection());
        assert_eq!(grid_hits.get(), 0);

        pump_ms(500);
        xdo(&["mousemove", &tx0.to_string(), &ty0.to_string()]);
        xdo(&["mousedown", "1"]);
        xdo(&["mouseup", "1"]);
        assert_eq!(
            grid_hits.get(),
            1,
            "plain card body click activates GridView once"
        );

        win.close();
    }

    fn narrow_state_updates_recycled_blocks() {
        let card = DynCard::new();
        assert!(card.imp().time.is_single_line_mode());
        assert!(card.imp().top.video.duration_is_last());
        card.set_narrow(true);
        assert!(
            card.imp()
                .surface
                .has_css_class(crate::theme::DYN_CARD_NARROW)
        );
        assert_eq!(card.imp().top.compact.cover_size(), (80, 50));
        assert!(
            card.imp().top.compact.badge_before_subtitle(),
            "narrow compact block puts badge before subtitle on one line"
        );
        card.set_narrow(false);
        assert!(
            !card
                .imp()
                .surface
                .has_css_class(crate::theme::DYN_CARD_NARROW)
        );
        assert_eq!(card.imp().top.compact.cover_size(), (102, 64));
        assert!(
            !card.imp().top.compact.badge_before_subtitle(),
            "wide compact block keeps subtitle above badge"
        );
    }

    /// The original block claims clicks (and shows a link cursor) only for
    /// an available original; unbinding makes it inert again.
    fn forward_block_clicks_only_on_available_original() {
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let store = DynStateStore::new();
        let card = DynCard::new();
        let forward = &card.imp().forward;
        let orig = bili_api::DynForward::Orig {
            dyn_id: "2".into(),
            author: bili_api::DynAuthor {
                mid: 5,
                name: "原作者".into(),
                ..Default::default()
            },
            content: DynContent {
                topic: None,
                title: None,
                nodes: vec![bili_api::RichNode::Text("原文".into())],
                truncated: false,
                article: false,
                body: DynBody::Text,
            },
        };
        let fwd = entry(7, DynBody::Forward(Box::new(orig)));
        card.bind(&DynObject::new(fwd, &store), &cache, None);
        assert!(forward.is_visible());
        assert!(forward.is_clickable());
        assert!(forward.cursor().is_some());
        forward.nested_text().select_range_for_test(0, "原".len());
        assert!(forward.nested_text().has_selection());
        card.unbind();
        assert!(!forward.is_clickable());
        assert!(
            !forward.nested_text().has_selection(),
            "unbind clears nested forward selection"
        );

        let gone = entry(
            7,
            DynBody::Forward(Box::new(bili_api::DynForward::Unavailable {
                tip: String::new(),
            })),
        );
        card.bind(&DynObject::new(gone, &store), &cache, None);
        assert!(forward.is_visible());
        assert!(!forward.is_clickable());
        assert!(forward.cursor().is_none());
        card.unbind();

        card.bind(
            &DynObject::new(entry(7, DynBody::Text), &store),
            &cache,
            None,
        );
        assert!(!forward.is_visible());
        assert!(!forward.is_clickable());
        card.unbind();
    }

    fn entry(author_mid: i64, body: DynBody) -> bili_api::DynamicsEntry {
        bili_api::DynamicsEntry {
            dyn_id: "1".into(),
            author: bili_api::DynAuthor {
                mid: author_mid,
                name: "作者".into(),
                ..Default::default()
            },
            pinned: false,
            stat: bili_api::DynStat::default(),
            content: DynContent {
                topic: None,
                title: None,
                nodes: Vec::new(),
                truncated: false,
                article: false,
                body,
            },
        }
    }

    /// Recycling one card across live → pgc → compact → video: one block
    /// visible at a time, the badge only on media kinds. Empty covers, so
    /// nothing is fetched.
    fn binds_new_kinds_and_back() {
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let store = DynStateStore::new();
        let card = DynCard::new();
        let imp = card.imp();
        let visible = |imp: &card_imp::DynCard| {
            (
                imp.top.video.is_visible(),
                imp.top.pics.is_visible(),
                imp.top.compact.is_visible(),
            )
        };

        let live = entry(
            7,
            DynBody::Live(DynLive {
                room_id: 9,
                title: "直播标题".into(),
                cover: String::new(),
                live: true,
                area: "购物".into(),
                watched: "7947人看过".into(),
            }),
        );
        card.bind(&DynObject::new(live, &store), &cache, None);
        assert_eq!(visible(imp), (true, false, false));
        assert_eq!(imp.top.video.badge(), Some(("直播中".into(), true)));
        assert_eq!(
            imp.top.video.bar(),
            [String::new(), "7947人看过".into(), "购物".into()]
        );
        card.unbind();

        let pgc = entry(
            0,
            DynBody::Media(DynMedia {
                kind: MediaKind::Pgc {
                    target: bili_api::PgcId::Episode(6_828_387),
                },
                title: "第2集".into(),
                cover: String::new(),
                badge: "纪录片".into(),
                duration: 0,
                play: 70_000,
                danmaku: 0,
            }),
        );
        card.bind(&DynObject::new(pgc, &store), &cache, None);
        assert_eq!(visible(imp), (true, false, false));
        assert_eq!(imp.top.video.badge(), Some(("纪录片".into(), false)));
        assert_eq!(
            imp.top.video.bar(),
            [String::new(), "7万播放".into(), String::new()]
        );
        assert!(imp.avatar.cursor().is_none(), "season author: no link");
        card.unbind();

        let compact = entry(
            7,
            DynBody::Compact(bili_api::DynCompact {
                kind: bili_api::CompactKind::Music,
                title: "歌名".into(),
                subtitle: String::new(),
                cover: String::new(),
                badge: String::new(),
            }),
        );
        card.bind(&DynObject::new(compact, &store), &cache, None);
        assert_eq!(visible(imp), (false, false, true));
        assert!(imp.top.video.badge().is_none());
        assert!(imp.avatar.cursor().is_some());
        card.unbind();

        let video = entry(
            7,
            DynBody::Video(bili_api::DynVideo {
                item: bili_api::FeedItem {
                    bvid: "BV1".into(),
                    cid: 0,
                    title: "视频".into(),
                    owner_name: String::new(),
                    owner_mid: 7,
                    cover: String::new(),
                    duration: 252,
                    view: 10,
                    danmaku: None,
                    like: None,
                    pubdate: 0,
                    rank: None,
                    dislike: None,
                },
                danmaku: 3,
            }),
        );
        card.bind(&DynObject::new(video, &store), &cache, None);
        assert_eq!(visible(imp), (true, false, false));
        assert!(imp.top.video.badge().is_none(), "videos have no badge");
        assert_eq!(
            imp.top.video.bar(),
            ["4:12", "10播放", "3弹幕"].map(String::from)
        );
        card.unbind();
    }

    fn unbind_resets_hover_and_zoom() {
        let card = DynCard::new();
        let imp = card.imp();
        imp.motion.animate_hover(true);
        imp.motion.set_progress(0.6, 0.0);
        imp.top.video.set_zoom(0.6);
        imp.forward.set_zoom(0.6);
        card.unbind();
        assert_eq!(imp.motion.hover(), 0.0);
        assert_eq!(imp.motion.press(), 0.0);
        assert_eq!(imp.top.video.zoom(), 0.0);
        assert_eq!(imp.forward.zoom(), 0.0);
        assert!(!imp.motion.is_animating());
    }

    /// Controller type names on `widget`.
    fn controllers(widget: &impl IsA<gtk4::Widget>) -> Vec<glib::Type> {
        let list = widget.as_ref().observe_controllers();
        (0..list.n_items())
            .filter_map(|i| list.item(i))
            .map(|c| c.type_())
            .collect()
    }

    fn hover_only_installs_no_click() {
        // `install` keeps the press gesture; `install_hover` attaches only
        // the motion controller, so nothing can drive `press`.
        let pressable = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        CardMotion::new().install(&pressable, |_| {});
        let kinds = controllers(&pressable);
        assert!(kinds.contains(&gtk4::EventControllerMotion::static_type()));
        assert!(kinds.contains(&gtk4::GestureClick::static_type()));

        let card = DynCard::new();
        let kinds = controllers(&card);
        assert_eq!(kinds, vec![gtk4::EventControllerMotion::static_type()]);
        let motion = &card.imp().motion;
        motion.animate_hover(true);
        assert_eq!(motion.press(), 0.0);
        assert!(!motion.pressing());
        motion.stop();
    }

    fn surface_fills_the_cell_inset_by_the_margin() {
        let card = DynCard::new();
        let imp = card.imp();
        assert_eq!(card.width_request(), FEED_CELL_WIDTH);
        assert_eq!(card.valign(), gtk4::Align::Start);
        for margin in [
            imp.surface.margin_top(),
            imp.surface.margin_bottom(),
            imp.surface.margin_start(),
            imp.surface.margin_end(),
        ] {
            assert_eq!(margin, FEED_CARD_MARGIN);
        }
        assert!(imp.surface.has_css_class("bilinux-feed-card"));
        assert!(imp.surface.has_css_class("bilinux-dyn-card"));
        assert!(!card.has_css_class("card"));
        assert_eq!(imp.avatar.size(), 36);
        assert_eq!(imp.avatar.valign(), gtk4::Align::Center);
        let body = imp.surface.first_child().expect("dyn body");
        assert!(body.has_css_class(crate::theme::DYN_CARD_BODY));
        assert_eq!(
            body.next_sibling().as_ref(),
            Some(imp.actions.upcast_ref::<gtk4::Widget>())
        );

        // Card-mode action row: full-width equal thirds, >=40px tall.
        crate::theme::install();
        crate::pages::home::install_css();
        let (fwd_btn, fwd_cell, comment_cell, like_btn, like_cell) = imp.actions.test_card_cells();
        assert!(imp.actions.has_css_class(crate::theme::DYN_ACTION_BAR));
        assert!(imp.actions.is_homogeneous());
        assert!(imp.actions.buttons_have_interact_base());
        for w in [
            fwd_btn.upcast_ref::<gtk4::Widget>(),
            fwd_cell.upcast_ref::<gtk4::Widget>(),
            comment_cell.upcast_ref::<gtk4::Widget>(),
            like_btn.upcast_ref::<gtk4::Widget>(),
            like_cell.upcast_ref::<gtk4::Widget>(),
        ] {
            assert_eq!(w.halign(), gtk4::Align::Fill);
            assert!(w.hexpands());
        }
        let detail_row = DynActionRow::new_detail();
        assert!(!detail_row.has_css_class(crate::theme::DYN_ACTION_BAR));
        assert!(!detail_row.is_homogeneous());
        assert!(detail_row.buttons_have_interact_base());
        assert!(detail_row.test_detail_classes_set());

        // Populate author row to verify symmetric left == top avatar inset.
        imp.name.set_label("香蕉省钱");
        imp.time.set_label("4分钟前 · 投稿了视频");

        // Real layout check for equal 1/3 widths and >=40px height.
        let win = gtk4::Window::new();
        win.set_decorated(false);
        win.set_default_size(600, 400);
        win.set_child(Some(&card));
        win.present();
        let ctx = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < deadline {
            while ctx.iteration(false) {}
            if imp.actions.width() > 300 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let avatar_wide = imp
            .avatar
            .compute_bounds(&imp.surface)
            .expect("wide avatar bounds");
        eprintln!(
            "dyn_card wide avatar: x={:.1} y={:.1} w={:.1} h={:.1}",
            avatar_wide.x(),
            avatar_wide.y(),
            avatar_wide.width(),
            avatar_wide.height()
        );
        assert!(
            (avatar_wide.x() - 16.0).abs() <= 0.5 && (avatar_wide.y() - 16.0).abs() <= 0.5,
            "wide avatar ({:.1}, {:.1}) != (16, 16)",
            avatar_wide.x(),
            avatar_wide.y()
        );
        assert!(
            (avatar_wide.x() - avatar_wide.y()).abs() <= 0.5,
            "wide avatar inset asymmetric: x={:.1} y={:.1}",
            avatar_wide.x(),
            avatar_wide.y()
        );

        let surface_w = imp.surface.width() as f32;
        let surface_h = imp.surface.height() as f32;
        let bar_w = imp.actions.width() as f32;
        let third = bar_w / 3.0;
        assert!(
            (bar_w - surface_w).abs() <= 0.5,
            "action bar width {bar_w} != surface width {surface_w}"
        );
        for (name, cell) in [
            ("fwd_btn", fwd_btn.upcast_ref::<gtk4::Widget>()),
            ("comment_cell", comment_cell.upcast_ref()),
            ("like_btn", like_btn.upcast_ref()),
        ] {
            let bounds = cell.compute_bounds(&imp.surface).expect("cell bounds");
            eprintln!(
                "dyn_action_bar {name}: x={:.1} y={:.1} w={:.1} h={:.1} (surface={surface_w}x{surface_h})",
                bounds.x(),
                bounds.y(),
                bounds.width(),
                bounds.height(),
            );
            if name == "fwd_btn" {
                assert!(
                    bounds.x().abs() <= 0.5,
                    "fwd_btn left edge {} != 0",
                    bounds.x()
                );
            }
            if name == "like_btn" {
                assert!(
                    (bounds.x() + bounds.width() - surface_w).abs() <= 0.5,
                    "like_btn right edge {} != {surface_w}",
                    bounds.x() + bounds.width()
                );
            }
            assert!(
                (bounds.y() + bounds.height() - surface_h).abs() <= 0.5,
                "{name} bottom edge {} != {surface_h}",
                bounds.y() + bounds.height()
            );
            assert!(
                (bounds.width() - third).abs() <= 2.0,
                "{name} width {:.1} != ~{third:.1} (bar {bar_w})",
                bounds.width()
            );
            assert!(
                bounds.height() >= 40.0,
                "{name} height {:.1} < 40",
                bounds.height()
            );
        }

        card.set_narrow(true);
        let narrow_deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
        while std::time::Instant::now() < narrow_deadline {
            while ctx.iteration(false) {}
            if imp
                .avatar
                .compute_bounds(&imp.surface)
                .is_some_and(|b| b.x() <= 12.5)
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let avatar_narrow = imp
            .avatar
            .compute_bounds(&imp.surface)
            .expect("narrow avatar bounds");
        eprintln!(
            "dyn_card narrow avatar: x={:.1} y={:.1} w={:.1} h={:.1}",
            avatar_narrow.x(),
            avatar_narrow.y(),
            avatar_narrow.width(),
            avatar_narrow.height()
        );
        assert!(
            (avatar_narrow.x() - 12.0).abs() <= 0.5 && (avatar_narrow.y() - 12.0).abs() <= 0.5,
            "narrow avatar ({:.1}, {:.1}) != (12, 12)",
            avatar_narrow.x(),
            avatar_narrow.y()
        );
        assert!(
            (avatar_narrow.x() - avatar_narrow.y()).abs() <= 0.5,
            "narrow avatar inset asymmetric: x={:.1} y={:.1}",
            avatar_narrow.x(),
            avatar_narrow.y()
        );
        win.destroy();
    }
}
