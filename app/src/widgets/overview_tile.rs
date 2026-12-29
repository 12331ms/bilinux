//! Horizontal overview shelf tile (200 px wide, 192×108 16:9 cover).
//!
//! Uses [`CardMotion`] and [`snapshot_card`] for rest/hover/press elevation
//! and cover zoom without CSS transitions or idle frame ticks.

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
use crate::widgets::card_motion::{CardMotion, snapshot_media_card};
use crate::widgets::cover_picture::CoverPicture;

const TILE_W: i32 = COVER_W;
const COVER_W: i32 = 192;
const COVER_H: i32 = 108;
const TILE_MARGIN_X: i32 = 10;
const TILE_CELL_W: i32 = TILE_W + 2 * TILE_MARGIN_X;
const TILE_MARGIN_TOP: i32 = 12;
const TILE_MARGIN_BOTTOM: i32 = 18;

type ActivateCb = Rc<dyn Fn(&OverviewTile)>;

mod imp {
    use super::*;

    pub struct OverviewTile {
        pub(super) surface: gtk4::Box,
        pub(super) cover: CoverPicture,
        pub(super) duration_badge: gtk4::Label,
        pub(super) type_badge: gtk4::Box,
        pub(super) type_badge_icon: gtk4::Image,
        pub(super) type_badge_label: gtk4::Label,
        pub(super) progress_bar: gtk4::ProgressBar,
        pub(super) title_probe: gtk4::Label,
        pub(super) title: gtk4::Label,
        pub(super) meta: gtk4::Label,
        pub(super) activatable: Cell<bool>,
        pub(super) on_activate: RefCell<Option<ActivateCb>>,
        pub(super) request_url: RefCell<Option<String>>,
        pub(super) in_request: Cell<bool>,
        pub(super) motion: Rc<CardMotion>,
        pub(super) tab_open: RefCell<Option<(TabOpenHooks, TabSpec)>>,
        pub(super) menu_model: gio::Menu,
        pub(super) popover: RefCell<Option<gtk4::PopoverMenu>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for OverviewTile {
        type ParentType = gtk4::Widget;
        type Type = super::OverviewTile;
        const NAME: &'static str = "BilinuxOverviewTile";

        fn new() -> Self {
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
            cover_overlay.set_child(Some(&cover));
            cover_overlay.add_css_class(theme::LIBRARY_COVER_WRAP);
            cover_overlay.set_overflow(gtk4::Overflow::Hidden);
            cover_overlay.add_overlay(&duration_badge);
            cover_overlay.add_overlay(&type_badge);
            cover_overlay.add_overlay(&progress_bar);

            let title_probe = gtk4::Label::builder()
                .label(crate::widgets::feed_card::TITLE_PROBE)
                .css_classes(["bilinux-feed-title"])
                .build();
            let title = gtk4::Label::builder()
                .wrap(true)
                .lines(2)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .yalign(0.0)
                .css_classes(["bilinux-feed-title"])
                .build();
            let title_slot = gtk4::Stack::builder()
                .hhomogeneous(false)
                .vhomogeneous(true)
                .build();
            title_slot.add_child(&title_probe);
            title_slot.add_child(&title);
            title_slot.set_visible_child(&title);

            let meta = gtk4::Label::builder()
                .single_line_mode(true)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .css_classes(["bilinux-feed-caption", "dim-label"])
                .visible(false)
                .build();

            let text_box = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(4)
                .margin_top(8)
                .margin_bottom(4)
                .margin_start(0)
                .margin_end(0)
                .build();
            text_box.append(&title_slot);
            text_box.append(&meta);

            let surface = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .width_request(TILE_W)
                .margin_start(TILE_MARGIN_X)
                .margin_end(TILE_MARGIN_X)
                .margin_top(TILE_MARGIN_TOP)
                .margin_bottom(TILE_MARGIN_BOTTOM)
                .css_classes(["bilinux-feed-card", theme::MEDIA_CARD])
                .build();
            surface.append(&cover_overlay);
            surface.append(&text_box);

            Self {
                surface,
                cover,
                duration_badge,
                type_badge,
                type_badge_icon,
                type_badge_label,
                progress_bar,
                title_probe,
                title,
                meta,
                activatable: Cell::new(true),
                on_activate: RefCell::new(None),
                request_url: RefCell::new(None),
                in_request: Cell::new(false),
                motion: CardMotion::new(),
                tab_open: RefCell::new(None),
                menu_model: gio::Menu::new(),
                popover: RefCell::new(None),
            }
        }
    }

    impl ObjectImpl for OverviewTile {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.add_css_class(theme::OVERVIEW_TILE);
            obj.set_focusable(true);
            obj.set_valign(gtk4::Align::Start);
            self.surface.set_parent(&*obj);

            let cover = self.cover.downgrade();
            self.motion.install(&*obj, move |value| {
                if let Some(cover) = cover.upgrade() {
                    cover.set_zoom(value);
                }
            });

            {
                let weak = obj.downgrade();
                let click = gtk4::GestureClick::new();
                click.connect_released(move |_, _, x, y| {
                    let Some(tile) = weak.upgrade() else {
                        return;
                    };
                    if x >= 0.0
                        && y >= 0.0
                        && x <= f64::from(tile.width())
                        && y <= f64::from(tile.height())
                    {
                        tile.activate_if_enabled();
                    }
                });
                obj.add_controller(click);
            }
            {
                let weak = obj.downgrade();
                let key = gtk4::EventControllerKey::new();
                key.connect_key_pressed(move |_, keyval, _, mods| {
                    let Some(tile) = weak.upgrade() else {
                        return glib::Propagation::Proceed;
                    };
                    if crate::pages::home::is_menu_key(keyval, mods) && tile.popup_tab_menu(None) {
                        return glib::Propagation::Stop;
                    }
                    if matches!(
                        keyval,
                        gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space
                    ) && tile.activate_if_enabled()
                    {
                        return glib::Propagation::Stop;
                    }
                    glib::Propagation::Proceed
                });
                obj.add_controller(key);
            }
        }

        fn dispose(&self) {
            if let Some(popover) = self.popover.borrow_mut().take() {
                popover.popdown();
                if popover.parent().is_some() {
                    popover.unparent();
                }
            }
            self.stop_motion();
            self.surface.unparent();
        }
    }

    impl WidgetImpl for OverviewTile {
        fn request_mode(&self) -> gtk4::SizeRequestMode {
            gtk4::SizeRequestMode::ConstantSize
        }

        fn measure(&self, orientation: gtk4::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            if orientation == gtk4::Orientation::Horizontal {
                (TILE_CELL_W, TILE_CELL_W, -1, -1)
            } else {
                self.surface
                    .measure(gtk4::Orientation::Vertical, TILE_CELL_W)
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.surface
                .size_allocate(&gtk4::Allocation::new(0, 0, width, height), baseline);
        }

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

    impl OverviewTile {
        pub(super) fn stop_motion(&self) {
            self.motion.stop();
            self.cover.set_zoom(0.0);
        }
    }
}

glib::wrapper! {
    pub struct OverviewTile(ObjectSubclass<imp::OverviewTile>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Default for OverviewTile {
    fn default() -> Self {
        Self::new()
    }
}

impl OverviewTile {
    pub fn new() -> Self {
        crate::theme::install();
        crate::pages::home::install_css();
        glib::Object::new()
    }

    pub fn set_title(&self, title: &str, single_line: bool) {
        let imp = self.imp();
        imp.title.set_label(title);
        imp.title.set_wrap(!single_line);
        imp.title.set_single_line_mode(single_line);
        imp.title.set_lines(if single_line { 1 } else { 2 });
        imp.title_probe.set_visible(!single_line);
    }

    pub fn set_meta(&self, meta: &str) {
        let imp = self.imp();
        imp.meta.set_label(meta);
        imp.meta.set_visible(!meta.is_empty());
    }

    pub fn set_duration(&self, duration_secs: i64) {
        let imp = self.imp();
        if duration_secs > 0 {
            let secs = u32::try_from(duration_secs).unwrap_or(u32::MAX);
            imp.duration_badge.set_label(&format_duration(secs));
            imp.duration_badge.set_visible(true);
        } else {
            imp.duration_badge.set_label("");
            imp.duration_badge.set_visible(false);
        }
    }

    pub fn set_progress(&self, fraction: Option<f64>) {
        let imp = self.imp();
        match fraction {
            Some(value) => {
                // Static progress bar only; never call pulse().
                imp.progress_bar.set_fraction(value.clamp(0.0, 1.0));
                imp.progress_bar.set_visible(true);
            }
            None => {
                imp.progress_bar.set_visible(false);
                imp.progress_bar.set_fraction(0.0);
            }
        }
    }

    pub fn set_type_badge(&self, icon_name: Option<&str>, text: Option<&str>) {
        let imp = self.imp();
        match text.filter(|s| !s.is_empty()) {
            Some(label) => {
                match icon_name.filter(|s| !s.is_empty()) {
                    Some(icon) => {
                        imp.type_badge_icon.set_icon_name(Some(icon));
                        imp.type_badge_icon.set_visible(true);
                    }
                    None => {
                        imp.type_badge_icon.clear();
                        imp.type_badge_icon.set_visible(false);
                    }
                }
                imp.type_badge_label.set_label(label);
                imp.type_badge.set_visible(true);
            }
            None => {
                imp.type_badge_icon.clear();
                imp.type_badge_icon.set_visible(false);
                imp.type_badge_label.set_label("");
                imp.type_badge.set_visible(false);
            }
        }
    }

    pub fn set_activatable(&self, activatable: bool) {
        self.imp().activatable.set(activatable);
        self.set_focusable(activatable);
    }

    pub fn set_on_activate(&self, cb: ActivateCb) {
        *self.imp().on_activate.borrow_mut() = Some(cb);
    }

    /// Attach right-click tab-open menu and middle-click background open for a
    /// playable shelf item (idempotent).
    pub fn set_tab_open(&self, hooks: TabOpenHooks, spec: TabSpec) {
        let imp = self.imp();
        if imp.tab_open.borrow().is_some() {
            return;
        }
        *imp.tab_open.borrow_mut() = Some((hooks.clone(), spec.clone()));

        let group = gio::SimpleActionGroup::new();
        {
            let action = gio::SimpleAction::new("open-bg", None);
            let hooks = hooks.clone();
            let spec = spec.clone();
            action.connect_activate(move |_, _| hooks.open_background(spec.clone()));
            group.add_action(&action);
        }
        {
            let action = gio::SimpleAction::new("replace-active", None);
            let hooks = hooks.clone();
            let spec = spec.clone();
            action.connect_activate(move |_, _| hooks.replace_active(spec.clone()));
            group.add_action(&action);
        }
        self.insert_action_group("overview-tile", Some(&group));

        let click = gtk4::GestureClick::new();
        click.set_button(gdk::BUTTON_SECONDARY);
        click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let weak = self.downgrade();
            click.connect_pressed(move |gesture, _, x, y| {
                if let Some(tile) = weak.upgrade()
                    && tile.popup_tab_menu(Some((x, y)))
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                } else {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                }
            });
        }
        self.add_controller(click);

        crate::tab_open::install_middle_click(
            self,
            || true,
            move || {
                hooks.open_background(spec.clone());
            },
        );
    }

    pub fn popup_tab_menu(&self, at: Option<(f64, f64)>) -> bool {
        let imp = self.imp();
        let Some((hooks, _)) = imp.tab_open.borrow().clone() else {
            return false;
        };
        imp.menu_model.remove_all();
        crate::tab_open::append_tab_menu_section(
            &imp.menu_model,
            "overview-tile",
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

    pub fn stop_motion(&self) {
        self.imp().stop_motion();
    }

    /// A Box maps the entire row, including tiles clipped by the viewport.
    /// Shelf cells have a fixed width and no spacing, so the adjustment
    /// identifies visible cells even before GTK allocates individual children.
    pub fn bind_shelf_covers(
        scroll: &gtk4::ScrolledWindow,
        tiles: Vec<(Self, &str)>,
        cache: &Rc<CoverCache>,
    ) {
        let mut pending: Vec<_> = tiles
            .into_iter()
            .map(|(tile, base)| {
                (
                    tile.downgrade(),
                    Cell::new((!base.is_empty()).then(|| base.to_owned())),
                )
            })
            .collect();
        if scroll.direction() == gtk4::TextDirection::Rtl {
            pending.reverse();
        }
        let pending = Rc::new(pending);
        let cache = Rc::clone(cache);
        let sync = move |adj: &gtk4::Adjustment| {
            if adj.page_size() <= 0.0 {
                return;
            }
            let width = f64::from(TILE_CELL_W);
            let first = (adj.value() / width).floor() as usize;
            let end = ((adj.value() + adj.page_size()) / width).ceil() as usize;
            for (tile, base) in pending.iter().take(end).skip(first) {
                if let Some(tile) = tile.upgrade()
                    && tile.is_mapped()
                    && let Some(base) = base.take()
                {
                    tile.request_cover_now(&base, &cache);
                }
            }
        };
        let adj = scroll.hadjustment();
        adj.connect_changed(sync.clone());
        adj.connect_value_changed(sync.clone());
        scroll.connect_map(move |scroll| sync(&scroll.hadjustment()));
    }

    fn request_cover_now(&self, base: &str, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let scale = crate::cover_cache::widget_scale(self);
        let (rw, rh) = cover_size(COVER_W, scale);
        let url = bili_api::cover_url(base, rw, rh);
        *imp.request_url.borrow_mut() = Some(url.clone());
        let weak = self.downgrade();
        let guard = url.clone();
        imp.in_request.set(true);
        let alive = weak.clone();
        let expected = guard.clone();
        cache.request_while(
            &url,
            move || {
                alive.upgrade().is_some_and(|tile| {
                    tile.imp().request_url.borrow().as_deref() == Some(expected.as_str())
                })
            },
            move |texture| {
                let Some(tile) = weak.upgrade() else {
                    return;
                };
                let imp = tile.imp();
                if imp.request_url.borrow().as_deref() != Some(guard.as_str()) {
                    return;
                }
                if let Some(texture) = texture {
                    let fade = crate::widgets::feed_card::cover_fades_in(
                        imp.in_request.get(),
                        imp.cover.has_texture(),
                    );
                    imp.cover.set_texture(Some(texture));
                    if fade {
                        imp.cover.fade_in();
                    }
                }
            },
        );
        imp.in_request.set(false);
    }

    fn activate_if_enabled(&self) -> bool {
        let imp = self.imp();
        if !imp.activatable.get() || !self.is_sensitive() {
            return false;
        }
        let cb = imp.on_activate.borrow().clone();
        if let Some(cb) = cb {
            cb(self);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libadwaita as adw;

    #[test]
    #[ignore = "requires an X11/Wayland display (run under xvfb-run)"]
    fn overview_tile_widget_checks() {
        adw::init().expect("display");
        let tile = OverviewTile::new();
        tile.set_title("测试视频标题", false);
        tile.set_meta("UP 主");
        tile.set_duration(125);
        tile.set_progress(Some(0.45));
        tile.set_type_badge(Some(crate::icons::VIDEO), Some("直播"));

        let activated = Rc::new(Cell::new(0u32));
        {
            let activated = Rc::clone(&activated);
            tile.set_on_activate(Rc::new(move |_| {
                activated.set(activated.get() + 1);
            }));
        }

        let box_wrap = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        box_wrap.append(&tile);
        let win = adw::ApplicationWindow::builder()
            .default_width(480)
            .default_height(320)
            .content(&box_wrap)
            .build();
        win.present();

        let ctx = glib::MainContext::default();
        let run_ms = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                glib::timeout_add_local_once(std::time::Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        run_ms(50);

        let bounds = tile
            .imp()
            .surface
            .compute_bounds(&tile)
            .expect("surface bounds");
        assert_eq!(bounds.width(), TILE_W as f32);
        assert_eq!(bounds.y(), TILE_MARGIN_TOP as f32);
        assert!(
            tile.height() as f32 - (bounds.y() + bounds.height()) >= TILE_MARGIN_BOTTOM as f32,
            "bottom margin preserves room for hover shadow and overlay scrollbar"
        );
        assert!(tile.imp().progress_bar.is_visible());
        assert!((tile.imp().progress_bar.fraction() - 0.45).abs() < 1e-6);
        assert!(tile.imp().duration_badge.is_visible());
        assert!(tile.imp().type_badge.is_visible());
        assert!(tile.activate_if_enabled());
        assert_eq!(activated.get(), 1);

        // Shelf clipping & alignment regression: long two-line CJK titles inside
        // a horizontal ScrolledWindow must measure at fixed 212px width, never
        // clip at the bottom, and keep 1-line and 2-line titles equal height.
        let long_two = OverviewTile::new();
        long_two.set_title(
            "这是一个非常非常长的测试视频标题用于检查双行换行与底部防裁切效果到底正不正常",
            false,
        );
        long_two.set_meta("UP 主");
        let short_two = OverviewTile::new();
        short_two.set_title("短标题", false);
        short_two.set_meta("UP 主");
        let long_one = OverviewTile::new();
        long_one.set_title(
            "这是一个非常非常长的单行收藏夹标题不应该撑宽或者触发双行高度测量",
            true,
        );
        long_one.set_meta("12 个内容 · 公开");

        assert_eq!(
            long_two.measure(gtk4::Orientation::Horizontal, -1),
            (TILE_CELL_W, TILE_CELL_W, -1, -1)
        );
        assert_eq!(
            long_one.measure(gtk4::Orientation::Horizontal, -1),
            (TILE_CELL_W, TILE_CELL_W, -1, -1)
        );

        let shelf_row_two = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        shelf_row_two.append(&long_two);
        shelf_row_two.append(&short_two);
        let offscreen = OverviewTile::new();
        shelf_row_two.append(&offscreen);
        let shelf_scroll_two = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Automatic)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .overlay_scrolling(true)
            .propagate_natural_height(true)
            .hexpand(true)
            .child(&shelf_row_two)
            .build();
        let shelf_row_one = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        shelf_row_one.append(&long_one);
        let shelf_scroll_one = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Automatic)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .overlay_scrolling(true)
            .propagate_natural_height(true)
            .hexpand(true)
            .child(&shelf_row_one)
            .build();
        let shelf_stack = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
        shelf_stack.append(&shelf_scroll_two);
        shelf_stack.append(&shelf_scroll_one);
        let shelf_win = adw::ApplicationWindow::builder()
            .default_width(360)
            .default_height(600)
            .content(&shelf_stack)
            .build();
        let cache = CoverCache::new(bili_api::Client::new(Default::default()).unwrap());
        let (w, h) = cover_size(COVER_W, crate::cover_cache::widget_scale(&tile));
        let bytes = glib::Bytes::from_owned(vec![255u8; 16]);
        let texture = gdk::MemoryTexture::new(2, 2, gdk::MemoryFormat::R8g8b8a8, &bytes, 8);
        cache.insert_test_texture(&bili_api::cover_url("fixture", w, h), texture.upcast());
        OverviewTile::bind_shelf_covers(
            &shelf_scroll_two,
            vec![
                (long_two.clone(), "fixture"),
                (short_two.clone(), "fixture"),
                (offscreen.clone(), "fixture"),
            ],
            &cache,
        );
        assert!(!long_two.imp().cover.has_texture());
        shelf_win.present();
        run_ms(50);

        assert!(
            shelf_scroll_two.height() >= long_two.height(),
            "two-line shelf scroll height {} must not clip tile height {}",
            shelf_scroll_two.height(),
            long_two.height()
        );
        assert!(
            shelf_scroll_one.height() >= long_one.height(),
            "single-line shelf scroll height {} must not clip tile height {}",
            shelf_scroll_one.height(),
            long_one.height()
        );
        assert_eq!(
            long_two.height(),
            short_two.height(),
            "1-line and 2-line titles in two-line mode must share the same height"
        );
        assert!(
            long_two.height() > long_one.height(),
            "two-line tile {} must be taller than single-line tile {}",
            long_two.height(),
            long_one.height()
        );
        assert_eq!(long_two.width(), TILE_CELL_W);
        assert_eq!(long_one.width(), TILE_CELL_W);
        assert!(long_two.imp().cover.has_texture());
        assert!(
            short_two.imp().cover.has_texture(),
            "partially visible tile"
        );
        assert!(!offscreen.imp().cover.has_texture());
        shelf_scroll_two.set_visible(false);
        let adj = shelf_scroll_two.hadjustment();
        adj.set_value(adj.upper() - adj.page_size());
        assert!(!offscreen.imp().cover.has_texture(), "hidden shelf");
        shelf_scroll_two.set_visible(true);
        run_ms(50);
        assert!(
            offscreen.imp().cover.has_texture(),
            "scrolled shelf on remap"
        );
        shelf_win.close();

        tile.set_activatable(false);
        assert!(!tile.is_focusable());
        assert!(!tile.activate_if_enabled());
        assert_eq!(activated.get(), 1);

        tile.stop_motion();
        assert_eq!(tile.imp().motion.hover(), 0.0);
        assert_eq!(tile.imp().motion.press(), 0.0);

        let frames = Rc::new(Cell::new(0u32));
        {
            let frames = Rc::clone(&frames);
            win.frame_clock()
                .expect("clock")
                .connect_after_paint(move |_| frames.set(frames.get() + 1));
        }
        run_ms(500);
        frames.set(0);
        run_ms(2000);
        assert_eq!(frames.get(), 0, "idle OverviewTile draws nothing");

        // Tab-open context menu + action + zero-cycle drop check.
        let app = adw::Application::builder()
            .application_id("io.github._12331ms.Bilinux.OverviewTileTest")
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
        let spec =
            crate::tab_open::spec_from_rail_target(None, None, "BV1GJ411x7h7", "测试", "", "")
                .expect("rail spec");
        tile.set_tab_open(hooks, spec);
        assert!(tile.popup_tab_menu(Some((20.0, 20.0))));
        run_ms(40);
        let popover = tile
            .imp()
            .popover
            .borrow()
            .clone()
            .expect("overview tile popover");
        let weak_popover = popover.downgrade();
        assert!(!popover.has_arrow());
        assert!(popover.is_visible());
        tile.activate_action("overview-tile.open-bg", None)
            .expect("overview-tile open-bg");
        assert_eq!(
            coord.pending_background_keys(),
            vec![crate::player_tabs::TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 0
            }]
        );
        popover.popdown();
        drop(popover);
        run_ms(40);

        let weak_tile = tile.downgrade();
        box_wrap.remove(&tile);
        drop(tile);
        win.close();
        run_ms(60);
        assert!(
            weak_tile.upgrade().is_none(),
            "OverviewTile must drop cleanly with zero cycles"
        );
        assert!(
            weak_popover.upgrade().is_none(),
            "OverviewTile PopoverMenu must drop cleanly"
        );
        sentinel.destroy();
        drop(coord);
    }
}
