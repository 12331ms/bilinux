//! One related-archive row: cover, title, UP, play count.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, gio, glib};

use crate::cover_cache::CoverCache;
use crate::feed_model::{cover_size, format_duration, format_views};
use crate::player_tabs::TabSpec;
use crate::theme;
use crate::widgets::cover_picture::CoverPicture;

const COVER_W: i32 = 160;
const COVER_H: i32 = COVER_W * 9 / 16;
const COVER_RADIUS: f32 = 10.0;

#[derive(Debug, Clone)]
pub enum RelatedData {
    Archive(bili_api::RelatedItem),
    Pgc(bili_api::PgcRelatedItem),
}

impl From<bili_api::RelatedItem> for RelatedData {
    fn from(item: bili_api::RelatedItem) -> Self {
        Self::Archive(item)
    }
}

impl From<bili_api::PgcRelatedItem> for RelatedData {
    fn from(item: bili_api::PgcRelatedItem) -> Self {
        Self::Pgc(item)
    }
}

impl RelatedData {
    pub fn target(&self) -> crate::panels::PlayTarget {
        match self {
            Self::Archive(item) => crate::panels::PlayTarget::Video {
                bvid: item.bvid.clone(),
                cid: None,
            },
            Self::Pgc(item) => crate::panels::PlayTarget::Pgc {
                season_id: Some(item.season_id),
                intent: bili_api::PgcRef {
                    id: bili_api::PgcId::Season(item.season_id),
                    start: None,
                },
            },
        }
    }
}

glib::wrapper! {
    pub struct RelatedObject(ObjectSubclass<imp::RelatedObjectImp>);
}

mod imp {
    use super::*;

    pub struct RelatedObjectImp {
        pub item: OnceCell<RelatedData>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RelatedObjectImp {
        type ParentType = glib::Object;
        type Type = super::RelatedObject;
        const NAME: &'static str = "BilinuxRelatedObject";

        fn new() -> Self {
            Self {
                item: OnceCell::new(),
            }
        }
    }

    impl ObjectImpl for RelatedObjectImp {}
}

impl RelatedObject {
    pub fn new(item: impl Into<RelatedData>) -> Self {
        let this: Self = glib::Object::new();
        this.imp()
            .item
            .set(item.into())
            .expect("related item set once");
        this
    }

    pub fn item(&self) -> &RelatedData {
        self.imp()
            .item
            .get()
            .expect("related item set in constructor")
    }
}

pub type OpenTabBgFn = Rc<dyn Fn(TabSpec)>;

mod row_imp {
    use super::*;

    pub struct RelatedRow {
        pub(super) cover_overlay: gtk4::Overlay,
        pub(super) cover: CoverPicture,
        pub(super) duration: gtk4::Label,
        pub(super) title: gtk4::Label,
        pub(super) meta: gtk4::Label,
        pub(super) views: gtk4::Label,
        pub(super) bound: RefCell<Option<RelatedData>>,
        pub(super) request_url: RefCell<Option<String>>,
        pub(super) open_tab_bg: RefCell<Option<OpenTabBgFn>>,
        pub(super) menu_model: gio::Menu,
        pub(super) popover: RefCell<Option<gtk4::PopoverMenu>>,
        pub(super) menu_installed: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for RelatedRow {
        type ParentType = gtk4::Box;
        type Type = super::RelatedRow;
        const NAME: &'static str = "BilinuxRelatedRow";

        fn new() -> Self {
            let cover = CoverPicture::new();
            cover.set_size_request(COVER_W, COVER_H);
            cover.set_fixed_size(COVER_W, COVER_H);
            cover.set_radius(COVER_RADIUS);
            cover.add_css_class("bilinux-cover");
            cover.set_hexpand(false);
            cover.set_vexpand(false);
            let duration = gtk4::Label::builder()
                .css_classes(["bilinux-duration"])
                .halign(gtk4::Align::End)
                .valign(gtk4::Align::End)
                .margin_end(6)
                .margin_bottom(6)
                .visible(false)
                .build();
            let cover_overlay = gtk4::Overlay::new();
            cover_overlay.set_size_request(COVER_W, COVER_H);
            cover_overlay.set_hexpand(false);
            cover_overlay.set_vexpand(false);
            cover_overlay.set_valign(gtk4::Align::Center);
            cover_overlay.set_overflow(gtk4::Overflow::Hidden);
            cover_overlay.add_css_class(theme::RELATED_COVER_WRAP);
            cover_overlay.set_child(Some(&cover));
            cover_overlay.add_overlay(&duration);
            let title = gtk4::Label::builder()
                .wrap(true)
                .wrap_mode(gtk4::pango::WrapMode::WordChar)
                .lines(2)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .hexpand(true)
                .css_classes([theme::RELATED_TITLE])
                .build();
            let meta = gtk4::Label::builder()
                .xalign(0.0)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes([theme::RELATED_META, "dim-label"])
                .build();
            let views = gtk4::Label::builder()
                .xalign(0.0)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .css_classes([theme::RELATED_META, "dim-label"])
                .visible(false)
                .build();
            Self {
                cover_overlay,
                cover,
                duration,
                title,
                meta,
                views,
                bound: RefCell::new(None),
                request_url: RefCell::new(None),
                open_tab_bg: RefCell::new(None),
                menu_model: gio::Menu::new(),
                popover: RefCell::new(None),
                menu_installed: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for RelatedRow {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("activated")
                        .run_first()
                        .build(),
                ]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            let text = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
            text.set_hexpand(true);
            text.set_valign(gtk4::Align::Center);
            text.append(&self.title);
            text.append(&self.meta);
            text.append(&self.views);
            obj.set_orientation(gtk4::Orientation::Horizontal);
            obj.set_spacing(12);
            obj.set_css_classes(&[theme::RELATED_ROW]);
            obj.set_cursor_from_name(Some("pointer"));
            obj.append(&self.cover_overlay);
            obj.append(&text);
            let click = gtk4::GestureClick::new();
            {
                let weak = obj.downgrade();
                click.connect_released(move |_, _, _, _| {
                    let Some(row) = weak.upgrade() else {
                        return;
                    };
                    if row.imp().bound.borrow().is_some() {
                        row.emit_by_name::<()>("activated", &[]);
                    }
                });
            }
            obj.add_controller(click);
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

    impl WidgetImpl for RelatedRow {}
    impl BoxImpl for RelatedRow {}
}

glib::wrapper! {
    pub struct RelatedRow(ObjectSubclass<row_imp::RelatedRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl RelatedRow {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn connect_activated<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("activated", false, move |values| {
            let row = values[0].get::<RelatedRow>().expect("row arg");
            f(&row);
            None
        })
    }

    pub fn bound_item(&self) -> Option<RelatedData> {
        self.imp().bound.borrow().clone()
    }

    /// Enable right-click "在后台新标签页打开" menu and middle-click background
    /// open on this related row (passing `None` disables it without tearing
    /// down controllers).
    pub fn set_open_tab_bg(&self, cb: Option<OpenTabBgFn>) {
        let imp = self.imp();
        *imp.open_tab_bg.borrow_mut() = cb;
        if imp.open_tab_bg.borrow().is_none() || imp.menu_installed.replace(true) {
            return;
        }
        crate::tab_open::append_tab_menu_section(&imp.menu_model, "related-row", false);

        let group = gio::SimpleActionGroup::new();
        {
            let action = gio::SimpleAction::new("open-bg", None);
            let weak = self.downgrade();
            action.connect_activate(move |_, _| {
                let Some(row) = weak.upgrade() else {
                    return;
                };
                let cb = row.imp().open_tab_bg.borrow().clone();
                let spec = row
                    .imp()
                    .bound
                    .borrow()
                    .as_ref()
                    .and_then(crate::tab_open::spec_from_related);
                if let (Some(cb), Some(spec)) = (cb, spec) {
                    cb(spec);
                }
            });
            group.add_action(&action);
        }
        self.insert_action_group("related-row", Some(&group));

        let right = gtk4::GestureClick::new();
        right.set_button(gdk::BUTTON_SECONDARY);
        right.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let weak = self.downgrade();
            right.connect_pressed(move |gesture, _, x, y| {
                if let Some(row) = weak.upgrade()
                    && row.can_open_tab_bg()
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    row.popup_menu(Some((x, y)));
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
                    .is_some_and(|row| row.can_open_tab_bg())
            },
            move || {
                let Some(row) = weak_fire.upgrade() else {
                    return;
                };
                let cb = row.imp().open_tab_bg.borrow().clone();
                let spec = row
                    .imp()
                    .bound
                    .borrow()
                    .as_ref()
                    .and_then(crate::tab_open::spec_from_related);
                if let (Some(cb), Some(spec)) = (cb, spec) {
                    cb(spec);
                }
            },
        );
    }

    fn can_open_tab_bg(&self) -> bool {
        let imp = self.imp();
        imp.open_tab_bg.borrow().is_some()
            && imp
                .bound
                .borrow()
                .as_ref()
                .and_then(crate::tab_open::spec_from_related)
                .is_some()
    }

    pub fn popup_menu(&self, at: Option<(f64, f64)>) {
        if !self.can_open_tab_bg() {
            return;
        }
        let imp = self.imp();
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

    pub fn bind(&self, item: &RelatedObject, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        let data = item.item();
        *imp.bound.borrow_mut() = Some(data.clone());
        let (title, meta, views, duration, pic, width, height) = match data {
            RelatedData::Archive(data) => (
                data.title.as_str(),
                data.owner_name.clone(),
                Some(format!("{}播放", format_views(data.view))),
                (data.duration > 0).then(|| format_duration(data.duration)),
                data.pic.as_str(),
                COVER_W,
                COVER_H,
            ),
            RelatedData::Pgc(data) => (
                data.title.as_str(),
                data.index_show.clone().unwrap_or_default(),
                None,
                None,
                data.cover.as_str(),
                90,
                120,
            ),
        };
        imp.cover.set_size_request(width, height);
        imp.cover.set_fixed_size(width, height);
        imp.cover_overlay.set_size_request(width, height);
        imp.cover.set_valign(gtk4::Align::Fill);
        if let Some(dur) = duration {
            imp.duration.set_label(&dur);
            imp.duration.set_visible(true);
        } else {
            imp.duration.set_label("");
            imp.duration.set_visible(false);
        }
        imp.title.set_label(title);
        imp.meta.set_label(&meta);
        imp.meta.set_visible(!meta.is_empty());
        if let Some(views) = views {
            imp.views.set_label(&views);
            imp.views.set_visible(true);
        } else {
            imp.views.set_label("");
            imp.views.set_visible(false);
        }
        imp.cover.set_texture(None);
        if pic.is_empty() {
            *imp.request_url.borrow_mut() = None;
            return;
        }
        let scale = self
            .native()
            .and_then(|n| n.surface())
            .map(|s| s.scale())
            .unwrap_or(1.0);
        let (rw, rh) = match data {
            RelatedData::Archive(_) => cover_size(COVER_W, scale),
            RelatedData::Pgc(_) => (
                (f64::from(width) * scale).ceil() as u32,
                (f64::from(height) * scale).ceil() as u32,
            ),
        };
        let url = bili_api::cover_url(pic, rw, rh);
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

    pub fn unbind(&self) {
        let imp = self.imp();
        if let Some(popover) = imp.popover.borrow().as_ref() {
            popover.popdown();
        }
        *imp.bound.borrow_mut() = None;
        *imp.request_url.borrow_mut() = None;
        imp.cover.set_texture(None);
        imp.duration.set_label("");
        imp.duration.set_visible(false);
        imp.title.set_label("");
        imp.meta.set_label("");
        imp.views.set_label("");
        imp.views.set_visible(false);
    }
}

impl Default for RelatedRow {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pgc() -> bili_api::PgcRelatedItem {
        bili_api::PgcRelatedItem {
            season_id: 1000,
            season_type: Some(1),
            title: "fixture work".into(),
            cover: String::new(),
            index_show: Some("fixture update".into()),
        }
    }
    fn archive() -> bili_api::RelatedItem {
        bili_api::RelatedItem {
            bvid: "BV1GJ411x7h7".into(),
            title: "fixture archive".into(),
            pic: String::new(),
            duration: 120,
            owner_mid: 22,
            owner_name: "fixture UP".into(),
            view: 100,
            danmaku: 3,
        }
    }
    #[test]
    fn related_projection_keeps_real_work_identity_separate_from_archives() {
        let work = RelatedData::Pgc(pgc());
        assert_eq!(
            work.target(),
            crate::panels::PlayTarget::Pgc {
                season_id: Some(1000),
                intent: bili_api::PgcRef {
                    id: bili_api::PgcId::Season(1000),
                    start: None
                }
            }
        );
        assert_eq!(
            RelatedData::Archive(archive()).target(),
            crate::panels::PlayTarget::Video {
                bvid: "BV1GJ411x7h7".into(),
                cid: None
            }
        );
    }
    #[test]
    #[ignore = "isolated Xvfb and local fixture only"]
    fn related_row_pgc_portrait_archive_geometry_and_rebind_widget_checks() {
        gtk4::init().expect("Xvfb");
        libadwaita::init().expect("adwaita");
        let client = bili_api::Client::new(bili_api::ClientConfig {
            api_base: "http://127.0.0.1:9".into(),
            ..Default::default()
        })
        .expect("offline client");
        let cache = CoverCache::new(client);
        let row = RelatedRow::new();
        row.set_valign(gtk4::Align::Start);
        let window = gtk4::Window::builder()
            .default_width(600)
            .default_height(180)
            .child(&row)
            .build();
        crate::app_window::reset_stale_focus_chain(&window);
        window.present();
        let pump = || {
            let ctx = glib::MainContext::default();
            for _ in 0..30 {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        row.bind(&RelatedObject::new(pgc()), &cache);
        pump();
        assert_eq!(
            (row.imp().cover.width(), row.imp().cover.height()),
            (90, 120)
        );
        assert_eq!(row.imp().title.label(), "fixture work");
        assert_eq!(row.imp().meta.label(), "fixture update");
        assert!(!row.imp().views.is_visible());
        assert!(!row.imp().duration.is_visible());
        assert!(matches!(row.bound_item(), Some(RelatedData::Pgc(_))));
        row.unbind();
        assert!(row.bound_item().is_none());
        assert!(row.imp().request_url.borrow().is_none());
        assert!(!row.imp().views.is_visible());
        assert!(!row.imp().duration.is_visible());
        row.bind(&RelatedObject::new(archive()), &cache);
        pump();
        assert_eq!(
            (row.imp().cover.width(), row.imp().cover.height()),
            (160, 90)
        );
        assert_eq!(row.imp().title.label(), "fixture archive");
        assert_eq!(row.imp().meta.label(), "fixture UP");
        assert!(row.imp().meta.is_visible());
        assert_eq!(row.imp().views.label(), "100播放");
        assert!(row.imp().views.is_visible());
        assert_eq!(row.imp().duration.label(), "2:00");
        assert!(row.imp().duration.is_visible());
        assert!(matches!(row.bound_item(), Some(RelatedData::Archive(_))));

        // Background-tab context menu (only "在后台新标签页打开") + middle-click isolation.
        let bg_opened: Rc<RefCell<Vec<crate::player_tabs::TabKey>>> = Rc::default();
        let activated = Rc::new(Cell::new(0u32));
        {
            let activated = Rc::clone(&activated);
            row.connect_activated(move |_| activated.set(activated.get() + 1));
        }
        {
            let bg_opened = Rc::clone(&bg_opened);
            row.set_open_tab_bg(Some(Rc::new(move |spec| {
                bg_opened.borrow_mut().push(spec.key);
            })));
        }
        row.popup_menu(Some((20.0, 20.0)));
        pump();
        let popover = row
            .imp()
            .popover
            .borrow()
            .clone()
            .expect("related row popover");
        let weak_popover = popover.downgrade();
        assert!(!popover.has_arrow());
        assert!(popover.is_visible());
        assert_eq!(row.imp().menu_model.n_items(), 1);
        let sec = row
            .imp()
            .menu_model
            .item_link(0, gio::MENU_LINK_SECTION)
            .expect("related section");
        assert_eq!(
            sec.n_items(),
            1,
            "player window related row must only expose open-bg"
        );
        row.activate_action("related-row.open-bg", None)
            .expect("open-bg action");
        assert_eq!(
            *bg_opened.borrow(),
            vec![crate::player_tabs::TabKey::Archive {
                bvid: "BV1GJ411x7h7".into(),
                aid: 0
            }]
        );
        assert_eq!(activated.get(), 0);
        popover.popdown();
        pump();

        if std::process::Command::new("xdotool")
            .arg("--version")
            .output()
            .is_ok()
            && let Some(pt) = row.compute_point(
                &window,
                &gtk4::graphene::Point::new(row.width() as f32 / 2.0, row.height() as f32 / 2.0),
            )
        {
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
            pump();
            assert_eq!(bg_opened.borrow().len(), 2);
            assert_eq!(
                activated.get(),
                0,
                "middle-click on RelatedRow must not fire activated"
            );
        }

        let mut empty = pgc();
        empty.index_show = None;
        row.bind(&RelatedObject::new(empty), &cache);
        assert!(!row.imp().meta.is_visible());
        assert!(!row.imp().views.is_visible());
        assert!(!row.imp().duration.is_visible());
        row.activate_action("related-row.open-bg", None)
            .expect("pgc open-bg");
        assert_eq!(
            bg_opened.borrow().last(),
            Some(&crate::player_tabs::TabKey::Pgc {
                season_id: 1000,
                ep_id: 0
            })
        );
        let weak_row = row.downgrade();
        row.unbind();
        drop(popover);
        window.set_child(None::<&gtk4::Widget>);
        drop(row);
        window.close();
        pump();
        assert!(
            weak_row.upgrade().is_none(),
            "RelatedRow must drop cleanly with zero cycles"
        );
        assert!(
            weak_popover.upgrade().is_none(),
            "RelatedRow PopoverMenu must drop cleanly"
        );
    }
}
