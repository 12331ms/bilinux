//! Favourite-folder row model (`FavObject`), subtitle formatting helpers,
//! and [`LibraryRow`] binding.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib};

use crate::cover_cache::CoverCache;
use crate::feed_model::{
    FEED_CARD_MARGIN, FEED_CELL_WIDTH, format_card_pubdate, format_duration, format_views,
};
use crate::player_tabs::TabSpec;
use crate::tab_open::TabOpenHooks;
use crate::theme;
use crate::widgets::card_motion::{CardMotion, snapshot_media_card};
use crate::widgets::cover_picture::CoverPicture;
use crate::widgets::feed_card::{COVER_RADIUS, TITLE_PROBE};
use crate::widgets::library_row::LibraryRow;

// gio list-store item wrapping a bili_api::FavResourceItem.
glib::wrapper! {
    pub struct FavObject(ObjectSubclass<imp::FavObjectImp>);
}

mod imp {
    use super::*;

    pub struct FavObjectImp {
        pub item: OnceCell<bili_api::FavResourceItem>,
        pub busy: Cell<bool>,
        pub selected: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FavObjectImp {
        type ParentType = glib::Object;
        type Type = super::FavObject;
        const NAME: &'static str = "BilinuxFavObject";

        fn new() -> Self {
            Self {
                item: OnceCell::new(),
                busy: Cell::new(false),
                selected: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for FavObjectImp {}
}

impl FavObject {
    pub(crate) fn new(item: bili_api::FavResourceItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("fav item set once");
        this
    }

    pub fn item(&self) -> &bili_api::FavResourceItem {
        self.imp().item.get().expect("fav item set in constructor")
    }

    pub fn busy(&self) -> bool {
        self.imp().busy.get()
    }

    pub fn set_busy(&self, busy: bool) {
        self.imp().busy.set(busy);
    }

    pub fn selected(&self) -> bool {
        self.imp().selected.get()
    }

    pub fn set_selected(&self, selected: bool) {
        self.imp().selected.set(selected);
    }

    /// Fresh GObject copy carrying the current item and row state so
    /// `gio::ListStore::splice` rebinds visible rows in place.
    pub fn clone_with_state(&self) -> Self {
        let copy = Self::new(self.item().clone());
        copy.set_busy(self.busy());
        copy.set_selected(self.selected());
        copy
    }
}

pub fn fav_display_title(item: &bili_api::FavResourceItem) -> &str {
    if item.invalid {
        "已失效视频"
    } else {
        item.title.as_str()
    }
}

pub fn format_fav_subtitles(
    item: &bili_api::FavResourceItem,
    now: i64,
    utc_offset: i64,
) -> (Option<String>, String) {
    let fav_date =
        format_card_pubdate(item.fav_time, now, utc_offset).map(|date| format!("收藏于 {date}"));
    if item.invalid {
        return (None, fav_date.unwrap_or_default());
    }
    let upper = item.upper_name.trim();
    let sub1 = (!upper.is_empty()).then(|| upper.to_owned());
    let mut parts = Vec::new();
    if item.play_count > 0 || item.playable() {
        parts.push(format!("{} 播放", format_views(item.play_count)));
    }
    if let Some(date) = fav_date {
        parts.push(date);
    }
    (sub1, parts.join(" · "))
}

pub fn bind_fav_row(
    row: &LibraryRow,
    obj: &FavObject,
    cache: &Rc<CoverCache>,
    writable: bool,
    selecting: bool,
    now: i64,
    utc_offset: i64,
) {
    let data = obj.item();
    let (sub1, sub2) = format_fav_subtitles(data, now, utc_offset);
    row.set_texts(fav_display_title(data), sub1.as_deref(), &sub2);
    row.set_invalid(data.invalid);
    row.set_duration(if data.invalid { 0 } else { data.duration });
    row.set_check_mode(selecting, obj.selected());
    let can_remove = writable && !selecting && data.aid > 0 && data.resource_type > 0;
    row.set_action(can_remove, crate::icons::STAR_FILL, "取消收藏", !obj.busy());
    row.set_cover(&data.cover, cache);
}

mod card_imp {
    use super::*;

    pub struct FavGridCard {
        pub(super) surface: gtk4::Box,
        pub(super) content: gtk4::Box,
        pub(super) cover: CoverPicture,
        pub(super) duration: gtk4::Label,
        pub(super) check_wrap: gtk4::Box,
        pub(super) check: gtk4::CheckButton,
        pub(super) remove_btn: gtk4::Button,
        pub(super) title: gtk4::Label,
        pub(super) sub1: gtk4::Label,
        pub(super) sub2: gtk4::Label,
        pub(super) base_url: RefCell<String>,
        pub(super) request_url: Rc<RefCell<Option<String>>>,
        pub(super) cache: RefCell<Option<Rc<CoverCache>>>,
        pub(super) motion: Rc<CardMotion>,
        pub(super) bound_tab: RefCell<Option<TabSpec>>,
        pub(super) can_remove: Cell<bool>,
        pub(super) busy: Cell<bool>,
        pub(super) selecting: Cell<bool>,
        pub(super) invalid: Cell<bool>,
        pub(super) remove_action: RefCell<Option<gio::SimpleAction>>,
        pub(super) tab_open: RefCell<Option<TabOpenHooks>>,
        pub(super) menu_model: gio::Menu,
        pub(super) popover: RefCell<Option<gtk4::PopoverMenu>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FavGridCard {
        type ParentType = gtk4::Widget;
        type Type = super::FavGridCard;
        const NAME: &'static str = "BilinuxFavGridCard";

        fn class_init(klass: &mut Self::Class) {
            klass.set_layout_manager_type::<gtk4::BinLayout>();
        }

        fn new() -> Self {
            let cover = CoverPicture::new();
            cover.add_css_class("bilinux-cover");
            cover.set_radius(COVER_RADIUS);

            let duration = gtk4::Label::builder()
                .css_classes(["bilinux-duration"])
                .halign(gtk4::Align::End)
                .valign(gtk4::Align::End)
                .margin_bottom(6)
                .margin_end(6)
                .visible(false)
                .build();

            let check = gtk4::CheckButton::builder()
                .valign(gtk4::Align::Center)
                .halign(gtk4::Align::Center)
                .can_target(false)
                .can_focus(false)
                .build();
            let check_wrap = gtk4::Box::builder()
                .css_classes([theme::FAV_CARD_CHECK])
                .halign(gtk4::Align::Start)
                .valign(gtk4::Align::Start)
                .margin_top(6)
                .margin_start(6)
                .can_target(false)
                .can_focus(false)
                .visible(false)
                .build();
            check_wrap.append(&check);

            let remove_btn = gtk4::Button::builder()
                .icon_name(crate::icons::STAR_FILL)
                .tooltip_text("取消收藏")
                .css_classes(["flat", theme::FAV_CARD_ACTION])
                .halign(gtk4::Align::End)
                .valign(gtk4::Align::Start)
                .margin_top(6)
                .margin_end(6)
                .visible(false)
                .build();

            let title = gtk4::Label::builder()
                .wrap(true)
                .lines(2)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .yalign(0.0)
                .halign(gtk4::Align::Fill)
                .css_classes(["bilinux-feed-title"])
                .build();

            let sub1 = gtk4::Label::builder()
                .single_line_mode(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .css_classes(["bilinux-feed-caption", "dim-label"])
                .visible(false)
                .build();

            let sub2 = gtk4::Label::builder()
                .single_line_mode(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .css_classes(["bilinux-feed-caption", "dim-label"])
                .visible(false)
                .build();

            Self {
                surface: gtk4::Box::new(gtk4::Orientation::Vertical, 0),
                content: gtk4::Box::new(gtk4::Orientation::Vertical, 0),
                cover,
                duration,
                check_wrap,
                check,
                remove_btn,
                title,
                sub1,
                sub2,
                base_url: RefCell::new(String::new()),
                request_url: Rc::new(RefCell::new(None)),
                cache: RefCell::new(None),
                motion: CardMotion::new(),
                bound_tab: RefCell::new(None),
                can_remove: Cell::new(false),
                busy: Cell::new(false),
                selecting: Cell::new(false),
                invalid: Cell::new(false),
                remove_action: RefCell::new(None),
                tab_open: RefCell::new(None),
                menu_model: gio::Menu::new(),
                popover: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for FavGridCard {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("remove-clicked")
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            let overlay = gtk4::Overlay::new();
            overlay.set_child(Some(&self.cover));
            overlay.add_overlay(&self.duration);
            overlay.add_overlay(&self.check_wrap);
            overlay.add_overlay(&self.remove_btn);

            let body = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .margin_top(8)
                .margin_bottom(4)
                .build();
            let probe = gtk4::Label::builder()
                .label(TITLE_PROBE)
                .css_classes(["bilinux-feed-title"])
                .build();
            let title_slot = gtk4::Stack::builder()
                .hhomogeneous(false)
                .vhomogeneous(true)
                .build();
            title_slot.add_child(&probe);
            title_slot.add_child(&self.title);
            title_slot.set_visible_child(&self.title);
            body.append(&title_slot);
            body.append(&self.sub1);
            body.append(&self.sub2);

            self.content.append(&overlay);
            self.content.append(&body);

            self.surface.add_css_class("bilinux-feed-card");
            self.surface.add_css_class(theme::MEDIA_CARD);
            self.surface.set_margin_top(FEED_CARD_MARGIN);
            self.surface.set_margin_bottom(FEED_CARD_MARGIN);
            self.surface.set_margin_start(FEED_CARD_MARGIN);
            self.surface.set_margin_end(FEED_CARD_MARGIN);
            self.surface.append(&self.content);
            self.surface.set_parent(&*obj);
            obj.set_width_request(FEED_CELL_WIDTH);

            {
                let weak = obj.downgrade();
                self.remove_btn.connect_clicked(move |_| {
                    if let Some(card) = weak.upgrade() {
                        card.emit_by_name::<()>("remove-clicked", &[]);
                    }
                });
            }

            let group = gio::SimpleActionGroup::new();
            let remove_action = gio::SimpleAction::new("remove", None);
            {
                let weak = obj.downgrade();
                remove_action.connect_activate(move |_, _| {
                    if let Some(card) = weak.upgrade()
                        && card.imp().can_remove.get()
                        && !card.imp().busy.get()
                    {
                        card.emit_by_name::<()>("remove-clicked", &[]);
                    }
                });
            }
            group.add_action(&remove_action);
            *self.remove_action.borrow_mut() = Some(remove_action);
            obj.insert_action_group("fav-card", Some(&group));

            let weak = obj.downgrade();
            self.cover.set_width_callback(move |w| {
                if let Some(card) = weak.upgrade() {
                    card.imp().request_cover(w);
                }
            });

            let cover = self.cover.downgrade();
            self.motion.install(&*obj, move |value| {
                if let Some(cover) = cover.upgrade() {
                    cover.set_zoom(value);
                }
            });

            // Secondary click opens context menu (tab-open + unfav).
            let right_click = gtk4::GestureClick::new();
            right_click.set_button(gdk::BUTTON_SECONDARY);
            right_click.set_propagation_phase(gtk4::PropagationPhase::Capture);
            {
                let weak = obj.downgrade();
                right_click.connect_pressed(move |gesture, _, x, y| {
                    if let Some(card) = weak.upgrade()
                        && card.popup_context_menu(Some((x, y)))
                    {
                        gesture.set_state(gtk4::EventSequenceState::Claimed);
                    } else {
                        gesture.set_state(gtk4::EventSequenceState::Denied);
                    }
                });
            }
            obj.add_controller(right_click);
        }

        fn dispose(&self) {
            if let Some(popover) = self.popover.borrow_mut().take() {
                popover.popdown();
                if popover.parent().is_some() {
                    popover.unparent();
                }
            }
            self.motion.stop();
            self.cover.set_zoom(0.0);
            self.surface.unparent();
        }
    }

    impl WidgetImpl for FavGridCard {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            snapshot_media_card(
                &*self.obj(),
                &self.surface,
                snapshot,
                self.motion.hover(),
                self.motion.press(),
            );
        }
    }

    impl FavGridCard {
        pub(super) fn request_cover(&self, cover_w: i32) {
            let Some(cache) = self.cache.borrow().clone() else {
                return;
            };
            let base = self.base_url.borrow().clone();
            if base.is_empty() {
                return;
            }
            cache.request_picture(&self.cover, &self.request_url, &base, cover_w);
        }
    }
}

glib::wrapper! {
    /// Frameless 16:9 media card used by the favourite-folder grid view.
    pub struct FavGridCard(ObjectSubclass<card_imp::FavGridCard>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Default for FavGridCard {
    fn default() -> Self {
        Self::new()
    }
}

impl FavGridCard {
    pub fn new() -> Self {
        theme::install();
        crate::pages::home::install_css();
        glib::Object::new()
    }

    pub fn connect_remove_clicked(&self, f: impl Fn(&Self) + 'static) -> glib::SignalHandlerId {
        self.connect_local("remove-clicked", false, move |values| {
            let card = values[0].get::<Self>().expect("FavGridCard sender");
            f(&card);
            None
        })
    }

    pub fn set_tab_open(&self, hooks: TabOpenHooks) {
        let imp = self.imp();
        if imp.tab_open.borrow().is_some() {
            return;
        }
        *imp.tab_open.borrow_mut() = Some(hooks.clone());

        let group = gio::SimpleActionGroup::new();
        {
            let action = gio::SimpleAction::new("open-bg", None);
            let hooks = hooks.clone();
            let weak = self.downgrade();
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
            let hooks = hooks.clone();
            let weak = self.downgrade();
            action.connect_activate(move |_, _| {
                if let Some(card) = weak.upgrade()
                    && let Some(spec) = card.imp().bound_tab.borrow().clone()
                {
                    hooks.replace_active(spec);
                }
            });
            group.add_action(&action);
        }
        self.insert_action_group("fav-card-tab", Some(&group));

        let weak = self.downgrade();
        let active_weak = self.downgrade();
        crate::tab_open::install_middle_click(
            self,
            move || {
                active_weak.upgrade().is_some_and(|card| {
                    let imp = card.imp();
                    !imp.selecting.get() && !imp.invalid.get() && imp.bound_tab.borrow().is_some()
                })
            },
            move || {
                if let Some(card) = weak.upgrade()
                    && let Some(spec) = card.imp().bound_tab.borrow().clone()
                {
                    hooks.open_background(spec);
                }
            },
        );
    }

    pub fn bind(
        &self,
        obj: &FavObject,
        cache: &Rc<CoverCache>,
        writable: bool,
        selecting: bool,
        now: i64,
        utc_offset: i64,
    ) {
        let imp = self.imp();
        if let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
        imp.motion.stop();
        imp.cover.reset_motion();
        let data = obj.item();
        let (sub1, sub2) = format_fav_subtitles(data, now, utc_offset);
        super::set_label_if_changed(&imp.title, fav_display_title(data));
        // Keep two caption lines even when the first item has no owner.
        // The grid takes one uniform height from that first bound card.
        let (line1, line2) = match sub1.as_deref() {
            Some(name) => (name, sub2.as_str()),
            None => (sub2.as_str(), ""),
        };
        super::set_label_if_changed(&imp.sub1, line1);
        super::set_label_if_changed(&imp.sub2, line2);
        imp.sub1.set_visible(true);
        imp.sub2.set_visible(true);

        if !data.invalid && data.duration > 0 {
            let secs = u32::try_from(data.duration).unwrap_or(u32::MAX);
            super::set_label_if_changed(&imp.duration, &format_duration(secs));
            imp.duration.set_visible(true);
        } else {
            super::set_label_if_changed(&imp.duration, "");
            imp.duration.set_visible(false);
        }

        imp.invalid.set(data.invalid);
        imp.selecting.set(selecting);
        if data.invalid {
            imp.content.add_css_class(theme::FAV_CARD_INVALID);
        } else {
            imp.content.remove_css_class(theme::FAV_CARD_INVALID);
        }

        imp.check_wrap.set_visible(selecting);
        imp.check.set_active(selecting && obj.selected());
        if selecting && obj.selected() {
            imp.surface.add_css_class(theme::FAV_CARD_SELECTED);
        } else {
            imp.surface.remove_css_class(theme::FAV_CARD_SELECTED);
        }

        let can_remove = writable && !selecting && data.aid > 0 && data.resource_type > 0;
        let busy = obj.busy();
        imp.can_remove.set(can_remove);
        imp.busy.set(busy);
        imp.remove_btn.set_visible(can_remove);
        imp.remove_btn.set_sensitive(can_remove && !busy);
        if let Some(action) = imp.remove_action.borrow().as_ref() {
            action.set_enabled(can_remove && !busy);
        }
        *imp.bound_tab.borrow_mut() = if data.invalid {
            None
        } else {
            crate::tab_open::spec_from_fav_item(data)
        };

        if *imp.base_url.borrow() == data.cover && imp.cache.borrow().is_some() {
            return;
        }
        imp.cover.set_texture(None);
        *imp.base_url.borrow_mut() = data.cover.clone();
        *imp.request_url.borrow_mut() = None;
        *imp.cache.borrow_mut() = Some(Rc::clone(cache));
        imp.cover.forget_reported_width();
        imp.cover.queue_draw();
        if imp.cover.width() > 0 && !data.cover.is_empty() {
            imp.request_cover(imp.cover.width());
        }
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        if let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
        imp.motion.stop();
        imp.cover.reset_motion();
        imp.cover.set_texture(None);
        imp.base_url.borrow_mut().clear();
        *imp.request_url.borrow_mut() = None;
        *imp.cache.borrow_mut() = None;
        *imp.bound_tab.borrow_mut() = None;
        imp.can_remove.set(false);
        imp.busy.set(false);
        imp.selecting.set(false);
        imp.invalid.set(false);
        super::set_label_if_changed(&imp.title, "");
        super::set_label_if_changed(&imp.sub1, "");
        imp.sub1.set_visible(false);
        super::set_label_if_changed(&imp.sub2, "");
        imp.sub2.set_visible(false);
        super::set_label_if_changed(&imp.duration, "");
        imp.duration.set_visible(false);
        imp.check_wrap.set_visible(false);
        imp.check.set_active(false);
        imp.remove_btn.set_visible(false);
        imp.content.remove_css_class(theme::FAV_CARD_INVALID);
        imp.surface.remove_css_class(theme::FAV_CARD_SELECTED);
    }

    pub fn popup_context_menu(&self, at: Option<(f64, f64)>) -> bool {
        let imp = self.imp();
        if imp.selecting.get() {
            return false;
        }
        let has_tab = !imp.invalid.get()
            && imp.bound_tab.borrow().is_some()
            && imp.tab_open.borrow().is_some();
        let has_remove = imp.can_remove.get();
        if !has_tab && !has_remove {
            return false;
        }
        imp.menu_model.remove_all();
        if has_tab && let Some(hooks) = imp.tab_open.borrow().as_ref() {
            crate::tab_open::append_tab_menu_section(
                &imp.menu_model,
                "fav-card-tab",
                hooks.can_replace_active(),
            );
        }
        if has_remove {
            let section = gio::Menu::new();
            section.append(Some("取消收藏"), Some("fav-card.remove"));
            imp.menu_model.append_section(None, &section);
        }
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

    #[cfg(test)]
    pub(crate) fn test_parts(&self) -> (gtk4::CheckButton, gtk4::Label, gtk4::Button, gtk4::Box) {
        let imp = self.imp();
        (
            imp.check.clone(),
            imp.title.clone(),
            imp.remove_btn.clone(),
            imp.surface.clone(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CST: i64 = 8 * 3600;

    fn sample(invalid: bool) -> bili_api::FavResourceItem {
        bili_api::FavResourceItem {
            title: if invalid {
                "原标题".into()
            } else {
                "Rust 教学".into()
            },
            cover: String::new(),
            input: if invalid {
                String::new()
            } else {
                "BV1xx411c7mD".into()
            },
            aid: 9,
            resource_type: 2,
            invalid,
            duration: 120,
            upper_name: "  测试UP  ".into(),
            play_count: 15_200,
            fav_time: 1_700_000_000,
        }
    }

    #[test]
    fn valid_item_formats_upper_play_and_fav_date() {
        let now = 1_700_000_000 + 3 * 86_400;
        let item = sample(false);
        assert_eq!(fav_display_title(&item), "Rust 教学");
        let (sub1, sub2) = format_fav_subtitles(&item, now, CST);
        assert_eq!(sub1.as_deref(), Some("测试UP"));
        assert!(sub2.starts_with("1.5万 播放 · 收藏于 "), "{sub2}");
    }

    #[test]
    fn invalid_item_dims_title_and_keeps_only_fav_date() {
        let now = 1_700_000_000 + 3 * 86_400;
        let item = sample(true);
        assert_eq!(fav_display_title(&item), "已失效视频");
        let (sub1, sub2) = format_fav_subtitles(&item, now, CST);
        assert_eq!(sub1, None);
        assert!(sub2.starts_with("收藏于 "), "{sub2}");
    }

    #[test]
    fn missing_fields_omit_empty_parts() {
        let mut item = sample(false);
        item.upper_name.clear();
        item.fav_time = 0;
        item.play_count = 0;
        item.input.clear();
        let (sub1, sub2) = format_fav_subtitles(&item, 1_700_000_000, CST);
        assert_eq!(sub1, None);
        assert_eq!(sub2, "");
    }
}
