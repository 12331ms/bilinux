//! Rows of the favourite-folder list page (`pages/fav_folders.rs`): the
//! list-store objects of its two views (created folders, subscribed folders
//! and seasons), their caption text, the [`LibraryRow`] binding, and the
//! created row's overflow menu. Also the folder delete confirm, shared with
//! the contents page.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;

use bili_api::{CollectedItem, CollectedKind, FavFolder};
use gtk4::gio;
use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;

use crate::cover_cache::CoverCache;
use crate::feed_model::{cover_size, format_card_pubdate, format_views};
use crate::theme;
use crate::widgets::cover_picture::CoverPicture;

/// The observable property of both row objects: a write for this row is in
/// flight. A list row is only bound again when it gets another object
/// (re-emitting `items-changed` for an unchanged object does not rebind
/// it), so the list factory watches this property to grey the row's
/// trailing control out and back.
pub const BUSY: &str = "busy";

/// Observable property on both row objects: whether this folder is currently
/// open in the split view's right content pane.
pub const SELECTED: &str = "selected";

/// Lock in front of a private folder's caption.
const PRIVATE_ICON: &str = crate::icons::LOCK;

glib::wrapper! {
    /// List-store item of the created view: one of the user's own folders.
    pub struct FavFolderObject(ObjectSubclass<imp::FavFolderObjectImp>);
}

glib::wrapper! {
    /// List-store item of the subscriptions view: a subscribed folder or
    /// season.
    pub struct CollectedObject(ObjectSubclass<imp::CollectedObjectImp>);
}

mod imp {
    use super::*;

    /// One spec list per class: a `ParamSpec` belongs to the class it is
    /// installed on.
    fn row_properties() -> Vec<glib::ParamSpec> {
        vec![
            glib::ParamSpecBoolean::builder(BUSY).read_only().build(),
            glib::ParamSpecBoolean::builder(SELECTED)
                .read_only()
                .build(),
        ]
    }

    pub struct FavFolderObjectImp {
        pub item: OnceCell<FavFolder>,
        pub busy: Cell<bool>,
        pub selected: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FavFolderObjectImp {
        type ParentType = glib::Object;
        type Type = super::FavFolderObject;
        const NAME: &'static str = "BilinuxFavFolderObject";

        fn new() -> Self {
            Self {
                item: OnceCell::new(),
                busy: Cell::new(false),
                selected: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for FavFolderObjectImp {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPS: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPS.get_or_init(row_properties)
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                BUSY => self.busy.get().to_value(),
                SELECTED => self.selected.get().to_value(),
                other => unreachable!("unknown property {other}"),
            }
        }
    }

    pub struct CollectedObjectImp {
        pub item: OnceCell<CollectedItem>,
        pub busy: Cell<bool>,
        pub selected: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CollectedObjectImp {
        type ParentType = glib::Object;
        type Type = super::CollectedObject;
        const NAME: &'static str = "BilinuxCollectedObject";

        fn new() -> Self {
            Self {
                item: OnceCell::new(),
                busy: Cell::new(false),
                selected: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for CollectedObjectImp {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPS: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPS.get_or_init(row_properties)
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                BUSY => self.busy.get().to_value(),
                SELECTED => self.selected.get().to_value(),
                other => unreachable!("unknown property {other}"),
            }
        }
    }
}

impl FavFolderObject {
    pub(crate) fn new(item: FavFolder) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("fav folder item set once");
        this
    }

    pub fn item(&self) -> &FavFolder {
        self.imp()
            .item
            .get()
            .expect("fav folder item set in constructor")
    }

    pub fn busy(&self) -> bool {
        self.imp().busy.get()
    }

    /// Notifies [`BUSY`] when the value changes.
    pub fn set_busy(&self, busy: bool) {
        if self.imp().busy.replace(busy) != busy {
            self.notify(BUSY);
        }
    }

    pub fn selected(&self) -> bool {
        self.imp().selected.get()
    }

    /// Notifies [`SELECTED`] when the value changes.
    pub fn set_selected(&self, selected: bool) {
        if self.imp().selected.replace(selected) != selected {
            self.notify(SELECTED);
        }
    }
}

impl CollectedObject {
    pub(crate) fn new(item: CollectedItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("collected item set once");
        this
    }

    pub fn item(&self) -> &CollectedItem {
        self.imp()
            .item
            .get()
            .expect("collected item set in constructor")
    }

    pub fn busy(&self) -> bool {
        self.imp().busy.get()
    }

    /// Notifies [`BUSY`] when the value changes.
    pub fn set_busy(&self, busy: bool) {
        if self.imp().busy.replace(busy) != busy {
            self.notify(BUSY);
        }
    }

    pub fn selected(&self) -> bool {
        self.imp().selected.get()
    }

    /// Notifies [`SELECTED`] when the value changes.
    pub fn set_selected(&self, selected: bool) {
        if self.imp().selected.replace(selected) != selected {
            self.notify(SELECTED);
        }
    }
}

fn count_text(count: i64) -> String {
    format_views(u64::try_from(count).unwrap_or(0))
}

fn updated_text(mtime: i64, now: i64, utc_offset: i64) -> Option<String> {
    format_card_pubdate(mtime, now, utc_offset).map(|date| format!("更新于 {date}"))
}

/// Caption line 1 of a created folder, 「N 个内容 · 公开」 or
/// 「N 个内容 · 私密」, and whether it is private (the row then leads the
/// line with a lock).
pub fn folder_sub1(folder: &FavFolder) -> (String, bool) {
    let private = !folder.is_public();
    let visibility = if private { "私密" } else { "公开" };
    (
        format!("{} 个内容 · {visibility}", count_text(folder.media_count)),
        private,
    )
}

/// Caption line 2 of a created folder: 「默认收藏夹」, else 「更新于 …」.
/// Empty (the row hides the line) when the folder has no update time.
pub fn folder_sub2(folder: &FavFolder, now: i64, utc_offset: i64) -> String {
    if folder.is_default() {
        return "默认收藏夹".to_owned();
    }
    updated_text(folder.mtime, now, utc_offset).unwrap_or_default()
}

/// 「收藏夹」 / 「合集」: the type badge on a subscription's cover.
pub fn collected_kind_label(kind: CollectedKind) -> &'static str {
    match kind {
        CollectedKind::Folder => "收藏夹",
        CollectedKind::Season => "合集",
    }
}

/// Row title of a subscription. The server lists entries without a title
/// (they still have to be removable): those show their type name.
pub fn collected_title(item: &CollectedItem) -> &str {
    if item.title.trim().is_empty() {
        collected_kind_label(item.kind)
    } else {
        &item.title
    }
}

/// Caption line 2 of a subscription: 「N 个内容 · 更新于 …」 for a folder,
/// 「N 个视频 · 更新于 …」 for a season (no date without an update time),
/// and only 「已失效」 for one that is no longer available.
pub fn collected_sub2(item: &CollectedItem, now: i64, utc_offset: i64) -> String {
    if item.invalid {
        return "已失效".to_owned();
    }
    let unit = match item.kind {
        CollectedKind::Folder => "个内容",
        CollectedKind::Season => "个视频",
    };
    let count = format!("{} {unit}", count_text(item.media_count));
    match updated_text(item.mtime, now, utc_offset) {
        Some(updated) => format!("{count} · {updated}"),
        None => count,
    }
}

/// A created-folder row's overflow menu: native `GtkPopoverMenu` with two
/// sections (「重命名」 / 「删除」). The list factory builds one per recycled
/// row and attaches `button` with [`LibraryRow::set_custom_tail`];
/// [`sync_folder_menu`] keeps button visibility, sensitivity and `delete`
/// availability in step with the bound folder.
pub struct FolderRowMenu {
    pub button: gtk4::MenuButton,
    pub rename: gio::SimpleAction,
    pub delete: gio::SimpleAction,
}

pub fn folder_row_menu() -> FolderRowMenu {
    let group = gio::SimpleActionGroup::new();
    let rename = gio::SimpleAction::new("rename", None);
    let delete = gio::SimpleAction::new("delete", None);
    delete.set_enabled(false);
    group.add_action(&rename);
    group.add_action(&delete);

    let rename_section = gio::Menu::new();
    rename_section.append(Some("重命名"), Some("folder.rename"));
    let delete_section = gio::Menu::new();
    let delete_item = gio::MenuItem::new(Some("删除"), Some("folder.delete"));
    delete_item.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
    delete_section.append_item(&delete_item);
    let menu = gio::Menu::new();
    menu.append_section(None, &rename_section);
    menu.append_section(None, &delete_section);

    let button = theme::menu_button(&menu);
    button.set_icon_name(crate::icons::MORE_VERT);
    button.set_tooltip_text(Some("更多"));
    button.add_css_class("flat");
    button.add_css_class(theme::FAV_SIDEBAR_ACTION);
    button.insert_action_group("folder", Some(&group));
    FolderRowMenu {
        button,
        rename,
        delete,
    }
}

/// Put the row's overflow menu in step with `obj`: hidden for a folder
/// without an id, greyed out while a write is in flight, and disabling
/// `folder.delete` (hiding the delete section & separator) for the default
/// folder.
pub fn sync_folder_menu(row: &FavFolderRow, obj: &FavFolderObject, delete: &gio::SimpleAction) {
    let Some(button) = row.custom_tail() else {
        return;
    };
    let folder = obj.item();
    let valid = folder.id > 0;
    button.set_visible(valid);
    button.set_sensitive(!obj.busy());
    delete.set_enabled(valid && !folder.is_default());
}

pub const OVERVIEW_COVER_W: i32 = 160;
pub const OVERVIEW_COVER_H: i32 = 90;
pub const COMPACT_COVER_W: i32 = 72;
pub const COMPACT_COVER_H: i32 = 40;
const OVERVIEW_RADIUS: f32 = 10.0;
const COMPACT_RADIUS: f32 = 6.0;
const OVERVIEW_COVER_MARGIN_V: i32 = 2;
const COMPACT_COVER_MARGIN_V: i32 = 0;
const OVERVIEW_BADGE_MARGIN: i32 = 6;
const COMPACT_BADGE_MARGIN: i32 = 3;
const OVERVIEW_ROW_SPACING: i32 = 12;
const COMPACT_ROW_SPACING: i32 = 10;
const OVERVIEW_TEXT_SPACING: i32 = 4;
const COMPACT_TEXT_SPACING: i32 = 2;

mod row_imp {
    use super::*;

    pub struct FavFolderRow {
        pub(super) cover_overlay: gtk4::Overlay,
        pub(super) cover: CoverPicture,
        pub(super) type_badge: gtk4::Label,
        pub(super) text_box: gtk4::Box,
        pub(super) title: gtk4::Label,
        pub(super) sub1_line: gtk4::Box,
        pub(super) sub1_icon: gtk4::Image,
        pub(super) sub1: gtk4::Label,
        pub(super) sub2: gtk4::Label,
        pub(super) action_btn: gtk4::Button,
        pub(super) custom_tail: RefCell<Option<gtk4::Widget>>,
        pub(super) request_url: RefCell<Option<String>>,
        pub(super) compact: Cell<bool>,
        pub(super) overview_sub1: RefCell<String>,
        pub(super) compact_sub1: RefCell<String>,
        pub(super) has_sub2: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FavFolderRow {
        type ParentType = gtk4::Box;
        type Type = super::FavFolderRow;
        const NAME: &'static str = "BilinuxFavFolderRow";

        fn new() -> Self {
            let cover = CoverPicture::new();
            cover.set_fixed_size(OVERVIEW_COVER_W, OVERVIEW_COVER_H);
            cover.set_radius(OVERVIEW_RADIUS);
            cover.set_hexpand(false);
            cover.set_vexpand(false);
            cover.add_css_class("bilinux-cover");

            let type_badge = gtk4::Label::builder()
                .css_classes(["bilinux-duration", theme::LIBRARY_TYPE_BADGE])
                .halign(gtk4::Align::Start)
                .valign(gtk4::Align::End)
                .margin_start(OVERVIEW_BADGE_MARGIN)
                .margin_bottom(OVERVIEW_BADGE_MARGIN)
                .visible(false)
                .build();

            let cover_overlay = gtk4::Overlay::new();
            cover_overlay.set_size_request(OVERVIEW_COVER_W, OVERVIEW_COVER_H);
            cover_overlay.set_margin_top(OVERVIEW_COVER_MARGIN_V);
            cover_overlay.set_margin_bottom(OVERVIEW_COVER_MARGIN_V);
            cover_overlay.set_hexpand(false);
            cover_overlay.set_vexpand(false);
            cover_overlay.set_valign(gtk4::Align::Center);
            cover_overlay.set_child(Some(&cover));
            cover_overlay.add_css_class(theme::LIBRARY_COVER_WRAP);
            cover_overlay.set_overflow(gtk4::Overflow::Hidden);
            cover_overlay.add_overlay(&type_badge);

            let title = gtk4::Label::builder()
                .wrap(true)
                .lines(2)
                .ellipsize(gtk4::pango::EllipsizeMode::End)
                .xalign(0.0)
                .hexpand(true)
                .css_classes([theme::FAV_SIDEBAR_TITLE])
                .build();

            let sub1_icon = gtk4::Image::builder()
                .pixel_size(12)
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

            let text_box = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .spacing(OVERVIEW_TEXT_SPACING)
                .valign(gtk4::Align::Center)
                .hexpand(true)
                .build();
            text_box.append(&title);
            text_box.append(&sub1_line);
            text_box.append(&sub2);

            let action_btn = gtk4::Button::builder()
                .css_classes(["flat", theme::FAV_SIDEBAR_ACTION])
                .valign(gtk4::Align::Center)
                .visible(false)
                .build();

            Self {
                cover_overlay,
                cover,
                type_badge,
                text_box,
                title,
                sub1_line,
                sub1_icon,
                sub1,
                sub2,
                action_btn,
                custom_tail: RefCell::new(None),
                request_url: RefCell::new(None),
                compact: Cell::new(false),
                overview_sub1: RefCell::new(String::new()),
                compact_sub1: RefCell::new(String::new()),
                has_sub2: Cell::new(false),
            }
        }
    }

    impl ObjectImpl for FavFolderRow {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: OnceLock<Vec<glib::subclass::Signal>> = OnceLock::new();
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
            let obj = self.obj();
            obj.set_orientation(gtk4::Orientation::Horizontal);
            obj.set_spacing(OVERVIEW_ROW_SPACING);
            obj.add_css_class(theme::FAV_SIDEBAR_ROW);

            let weak = obj.downgrade();
            self.action_btn.connect_clicked(move |_| {
                if let Some(row) = weak.upgrade() {
                    row.emit_by_name::<()>("action-clicked", &[]);
                }
            });

            obj.append(&self.cover_overlay);
            obj.append(&self.text_box);
            obj.append(&self.action_btn);
        }
    }

    impl WidgetImpl for FavFolderRow {}
    impl BoxImpl for FavFolderRow {}
}

glib::wrapper! {
    /// Unified morphable folder / subscription row: smoothly interpolates
    /// between centered overview (160×90 cover, 106 px height, 2 captions)
    /// and compact split sidebar (72×40 cover, 56 px min height, 1 caption).
    pub struct FavFolderRow(ObjectSubclass<row_imp::FavFolderRow>)
        @extends gtk4::Box, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget, gtk4::Orientable;
}

impl Default for FavFolderRow {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
pub(crate) struct RowCaptions {
    pub sub1_line: gtk4::Box,
    pub sub1_icon: gtk4::Image,
    pub sub1: gtk4::Label,
    pub sub2: gtk4::Label,
    pub type_badge: gtk4::Label,
}

impl FavFolderRow {
    pub fn new() -> Self {
        glib::Object::new()
    }

    pub fn connect_action_clicked<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("action-clicked", false, move |values| {
            let row = values[0].get::<Self>().expect("FavFolderRow sender");
            f(&row);
            None
        })
    }

    /// Switch between centered overview (160×90 cover, 106 px height, 2 captions)
    /// and compact split sidebar (72×40 cover, 56 px min height, 1 caption).
    pub fn set_compact(&self, compact: bool) {
        if self.imp().compact.replace(compact) != compact {
            self.sync_mode();
        }
    }

    #[cfg(test)]
    pub(crate) fn is_compact(&self) -> bool {
        self.imp().compact.get()
    }

    fn sync_mode(&self) {
        let imp = self.imp();
        let compact = imp.compact.get();
        let (cw, ch, radius, margin_v, badge_m, row_sp, text_sp) = if compact {
            (
                COMPACT_COVER_W,
                COMPACT_COVER_H,
                COMPACT_RADIUS,
                COMPACT_COVER_MARGIN_V,
                COMPACT_BADGE_MARGIN,
                COMPACT_ROW_SPACING,
                COMPACT_TEXT_SPACING,
            )
        } else {
            (
                OVERVIEW_COVER_W,
                OVERVIEW_COVER_H,
                OVERVIEW_RADIUS,
                OVERVIEW_COVER_MARGIN_V,
                OVERVIEW_BADGE_MARGIN,
                OVERVIEW_ROW_SPACING,
                OVERVIEW_TEXT_SPACING,
            )
        };

        if imp.cover_overlay.size_request() != (cw, ch) {
            imp.cover.set_fixed_size(cw, ch);
            imp.cover_overlay.set_size_request(cw, ch);
            imp.cover.set_radius(radius);
        }
        if imp.cover_overlay.margin_top() != margin_v {
            imp.cover_overlay.set_margin_top(margin_v);
            imp.cover_overlay.set_margin_bottom(margin_v);
        }
        if imp.type_badge.margin_start() != badge_m {
            imp.type_badge.set_margin_start(badge_m);
            imp.type_badge.set_margin_bottom(badge_m);
        }
        if self.spacing() != row_sp {
            self.set_spacing(row_sp);
        }
        if imp.text_box.spacing() != text_sp {
            imp.text_box.set_spacing(text_sp);
        }

        if compact {
            if imp.sub2.is_visible() {
                imp.sub2.set_visible(false);
            }
            let text = imp.compact_sub1.borrow();
            if imp.sub1.label().as_str() != text.as_str() {
                imp.sub1.set_label(&text);
            }
            let visible = !text.is_empty();
            if imp.sub1_line.is_visible() != visible {
                imp.sub1_line.set_visible(visible);
            }
        } else {
            let text = imp.overview_sub1.borrow();
            if imp.sub1.label().as_str() != text.as_str() {
                imp.sub1.set_label(&text);
            }
            let visible = !text.is_empty();
            if imp.sub1_line.is_visible() != visible {
                imp.sub1_line.set_visible(visible);
            }
            drop(text);
            let has_sub2 = imp.has_sub2.get();
            if imp.sub2.is_visible() != has_sub2 {
                imp.sub2.set_visible(has_sub2);
            }
        }
    }

    pub fn custom_tail(&self) -> Option<gtk4::Widget> {
        self.imp().custom_tail.borrow().clone()
    }

    pub fn set_custom_tail(&self, widget: Option<&gtk4::Widget>) {
        let imp = self.imp();
        if let Some(prev) = imp.custom_tail.borrow_mut().take() {
            self.remove(&prev);
        }
        if let Some(widget) = widget {
            widget.set_valign(gtk4::Align::Center);
            imp.action_btn.set_visible(false);
            self.append(widget);
            *imp.custom_tail.borrow_mut() = Some(widget.clone());
        }
    }

    pub fn set_selected(&self, selected: bool) {
        if selected {
            self.add_css_class(theme::FAV_SIDEBAR_SELECTED);
        } else {
            self.remove_css_class(theme::FAV_SIDEBAR_SELECTED);
        }
    }

    pub fn set_action_busy(&self, busy: bool) {
        self.imp().action_btn.set_sensitive(!busy);
    }

    fn set_cover(&self, raw_cover: &str, cache: &Rc<CoverCache>) {
        let imp = self.imp();
        imp.cover.set_texture(None);
        if raw_cover.is_empty() {
            *imp.request_url.borrow_mut() = None;
            return;
        }
        let scale = self
            .native()
            .and_then(|n| n.surface())
            .map(|s| s.scale())
            .unwrap_or(1.0);
        let (rw, rh) = cover_size(OVERVIEW_COVER_W, scale);
        let url = bili_api::cover_url(raw_cover, rw, rh);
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

    pub fn bind_folder(
        &self,
        obj: &FavFolderObject,
        cache: &Rc<CoverCache>,
        now: i64,
        utc_offset: i64,
    ) {
        let imp = self.imp();
        let folder = obj.item();
        let (sub1, private) = folder_sub1(folder);
        let sub2 = folder_sub2(folder, now, utc_offset);
        imp.title.set_label(&folder.title);
        *imp.overview_sub1.borrow_mut() = sub1.clone();
        *imp.compact_sub1.borrow_mut() = sub1;
        match private {
            true => {
                imp.sub1_icon.set_icon_name(Some(PRIVATE_ICON));
                imp.sub1_icon.set_visible(true);
            }
            false => {
                imp.sub1_icon.clear();
                imp.sub1_icon.set_visible(false);
            }
        }
        imp.sub2.set_label(&sub2);
        imp.has_sub2.set(!sub2.is_empty());
        imp.type_badge.set_visible(false);
        imp.type_badge.remove_css_class(theme::DYN_BADGE_LIVE);
        self.remove_css_class(theme::LIBRARY_ROW_INVALID);
        self.set_selected(obj.selected());
        self.sync_mode();
        self.set_cover(&folder.cover, cache);
    }

    pub fn bind_collected(
        &self,
        obj: &CollectedObject,
        cache: &Rc<CoverCache>,
        now: i64,
        utc_offset: i64,
    ) {
        let imp = self.imp();
        let item = obj.item();
        let owner = item.upper_name.trim();
        let overview_sub1 = owner.to_owned();
        let sub2 = collected_sub2(item, now, utc_offset);
        let compact_sub1 = if item.invalid {
            "已失效".to_owned()
        } else {
            let unit = match item.kind {
                CollectedKind::Folder => "个内容",
                CollectedKind::Season => "个视频",
            };
            let count = format!("{} {unit}", count_text(item.media_count));
            if owner.is_empty() {
                count
            } else {
                format!("{owner} · {count}")
            }
        };

        imp.title.set_label(collected_title(item));
        imp.sub1_icon.clear();
        imp.sub1_icon.set_visible(false);
        *imp.overview_sub1.borrow_mut() = overview_sub1;
        *imp.compact_sub1.borrow_mut() = compact_sub1;
        imp.sub2.set_label(&sub2);
        imp.has_sub2.set(!sub2.is_empty());
        if item.invalid {
            self.add_css_class(theme::LIBRARY_ROW_INVALID);
        } else {
            self.remove_css_class(theme::LIBRARY_ROW_INVALID);
        }
        imp.type_badge.set_label(collected_kind_label(item.kind));
        imp.type_badge.set_visible(true);
        if item.kind == CollectedKind::Season {
            imp.type_badge.add_css_class(theme::DYN_BADGE_LIVE);
        } else {
            imp.type_badge.remove_css_class(theme::DYN_BADGE_LIVE);
        }
        if imp.custom_tail.borrow().is_none() {
            imp.action_btn.set_icon_name(crate::icons::STAR_FILL);
            imp.action_btn.set_tooltip_text(Some("取消订阅"));
            imp.action_btn.set_visible(true);
            imp.action_btn.set_sensitive(!obj.busy());
        }
        self.set_selected(obj.selected());
        self.sync_mode();
        self.set_cover(&item.cover, cache);
    }

    pub fn unbind(&self) {
        let imp = self.imp();
        *imp.request_url.borrow_mut() = None;
        imp.cover.set_texture(None);
        imp.title.set_label("");
        imp.overview_sub1.borrow_mut().clear();
        imp.compact_sub1.borrow_mut().clear();
        imp.has_sub2.set(false);
        imp.sub1.set_label("");
        imp.sub1_icon.clear();
        imp.sub1_icon.set_visible(false);
        imp.sub2.set_label("");
        imp.sub2.set_visible(false);
        imp.type_badge.set_visible(false);
        imp.type_badge.remove_css_class(theme::DYN_BADGE_LIVE);
        imp.action_btn.set_visible(false);
        self.remove_css_class(theme::LIBRARY_ROW_INVALID);
        self.remove_css_class(theme::FAV_SIDEBAR_SELECTED);
    }

    #[cfg(test)]
    pub(crate) fn test_parts(&self) -> (gtk4::Label, gtk4::Label, gtk4::Button) {
        let imp = self.imp();
        (imp.title.clone(), imp.sub1.clone(), imp.action_btn.clone())
    }

    #[cfg(test)]
    pub(crate) fn test_captions(&self) -> RowCaptions {
        let imp = self.imp();
        RowCaptions {
            sub1_line: imp.sub1_line.clone(),
            sub1_icon: imp.sub1_icon.clone(),
            sub1: imp.sub1.clone(),
            sub2: imp.sub2.clone(),
            type_badge: imp.type_badge.clone(),
        }
    }

    #[cfg(test)]
    pub(crate) fn test_cover_size(&self) -> (i32, i32) {
        self.imp().cover_overlay.size_request()
    }
}

/// Centered delete confirm: filled red on 删除, secondary note below body.
pub(crate) fn present_folder_delete_confirm(
    parent: Option<&impl glib::object::IsA<gtk4::Window>>,
    folder_title: &str,
    on_delete: impl Fn() + 'static,
) {
    crate::confirm_dialog::present_confirm(
        parent,
        crate::confirm_dialog::ConfirmSpec {
            heading: "删除收藏夹",
            body: &format!("确定删除「{folder_title}」？夹内内容会一并删除。"),
            warning: Some(crate::confirm_dialog::IRREVERSIBLE_NOTE),
            confirm_id: "delete",
            confirm_label: "删除",
            tone: crate::confirm_dialog::ConfirmTone::DestructiveFill,
        },
        on_delete,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    const CST: i64 = 8 * 3600;
    /// 2023-11-15 06:13 in UTC+8.
    const MTIME: i64 = 1_700_000_000;
    const NOW: i64 = MTIME + 3 * 86_400;

    fn folder(attr: i64, media_count: i64, mtime: i64) -> FavFolder {
        FavFolder {
            id: 7,
            title: "测试夹".into(),
            intro: String::new(),
            cover: String::new(),
            media_count,
            attr,
            mtime,
        }
    }

    fn collected(kind: CollectedKind) -> CollectedItem {
        CollectedItem {
            kind,
            id: 9,
            title: "测试订阅".into(),
            cover: String::new(),
            intro: String::new(),
            upper_mid: 1000,
            upper_name: "测试UP".into(),
            upper_face: String::new(),
            media_count: 8,
            mtime: MTIME,
            invalid: false,
        }
    }

    #[test]
    fn folder_sub1_counts_and_marks_private() {
        // attr bit 0 is the privacy bit; bit 1 set means not the default.
        assert_eq!(
            folder_sub1(&folder(2, 42, 0)),
            ("42 个内容 · 公开".to_owned(), false)
        );
        assert_eq!(
            folder_sub1(&folder(3, 0, 0)),
            ("0 个内容 · 私密".to_owned(), true)
        );
        assert_eq!(
            folder_sub1(&folder(1, 15_200, 0)),
            ("1.5万 个内容 · 私密".to_owned(), true),
            "a private default folder"
        );
        assert_eq!(
            folder_sub1(&folder(2, -4, 0)).0,
            "0 个内容 · 公开",
            "a negative count clamps to 0"
        );
    }

    #[test]
    fn folder_sub2_default_updated_or_empty() {
        assert_eq!(
            folder_sub2(&folder(0, 1, MTIME), NOW, CST),
            "默认收藏夹",
            "the default folder says so even with an update time"
        );
        assert_eq!(folder_sub2(&folder(1, 1, 0), NOW, CST), "默认收藏夹");
        assert_eq!(folder_sub2(&folder(2, 1, MTIME), NOW, CST), "更新于 11-15");
        assert_eq!(
            folder_sub2(&folder(2, 1, MTIME), MTIME + 400 * 86_400, CST),
            "更新于 2023-11-15",
            "another year spells the year out"
        );
        assert_eq!(
            folder_sub2(&folder(2, 1, 0), NOW, CST),
            "",
            "no update time: the line is hidden"
        );
    }

    #[test]
    fn collected_title_falls_back_to_the_type_name() {
        let folder = collected(CollectedKind::Folder);
        assert_eq!(collected_title(&folder), "测试订阅");
        for blank in ["", "   "] {
            let mut item = collected(CollectedKind::Folder);
            item.title = blank.into();
            assert_eq!(collected_title(&item), "收藏夹");
            item.kind = CollectedKind::Season;
            assert_eq!(collected_title(&item), "合集");
        }
        assert_eq!(collected_kind_label(CollectedKind::Folder), "收藏夹");
        assert_eq!(collected_kind_label(CollectedKind::Season), "合集");
    }

    #[test]
    fn collected_sub2_words_the_count_by_kind() {
        assert_eq!(
            collected_sub2(&collected(CollectedKind::Folder), NOW, CST),
            "8 个内容 · 更新于 11-15"
        );
        assert_eq!(
            collected_sub2(&collected(CollectedKind::Season), NOW, CST),
            "8 个视频 · 更新于 11-15"
        );
        let mut big = collected(CollectedKind::Season);
        big.media_count = 12_000;
        assert_eq!(
            collected_sub2(&big, NOW, CST),
            "1.2万 个视频 · 更新于 11-15"
        );
    }

    #[test]
    fn collected_sub2_without_update_time_or_invalid() {
        for kind in [CollectedKind::Folder, CollectedKind::Season] {
            let mut item = collected(kind);
            item.mtime = 0;
            let unit = if kind == CollectedKind::Folder {
                "个内容"
            } else {
                "个视频"
            };
            assert_eq!(collected_sub2(&item, NOW, CST), format!("8 {unit}"));

            // An invalid season comes back with every other field zeroed.
            item.invalid = true;
            item.media_count = 0;
            assert_eq!(collected_sub2(&item, NOW, CST), "已失效");
            item.mtime = MTIME;
            item.media_count = 8;
            assert_eq!(
                collected_sub2(&item, NOW, CST),
                "已失效",
                "an invalid folder keeps its fields but shows only this"
            );
        }
    }

    #[test]
    fn busy_notifies_only_on_change() {
        let notes = Rc::new(Cell::new(0u32));
        let obj = FavFolderObject::new(folder(2, 1, 0));
        {
            let notes = Rc::clone(&notes);
            obj.connect_notify_local(Some(BUSY), move |_, _| notes.set(notes.get() + 1));
        }
        assert!(!obj.busy());
        obj.set_busy(false);
        assert_eq!(notes.get(), 0);
        obj.set_busy(true);
        obj.set_busy(true);
        assert!(obj.busy());
        assert!(obj.property::<bool>(BUSY));
        assert_eq!(notes.get(), 1);
        obj.set_busy(false);
        assert_eq!(notes.get(), 2);

        let notes = Rc::new(Cell::new(0u32));
        let obj = CollectedObject::new(collected(CollectedKind::Season));
        {
            let notes = Rc::clone(&notes);
            obj.connect_notify_local(Some(BUSY), move |_, _| notes.set(notes.get() + 1));
        }
        obj.set_busy(true);
        obj.set_busy(true);
        assert!(obj.property::<bool>(BUSY));
        obj.set_busy(false);
        assert!(!obj.busy());
        assert_eq!(notes.get(), 2);

        let sel_notes = Rc::new(Cell::new(0u32));
        let folder_obj = FavFolderObject::new(folder(2, 1, 0));
        {
            let sel_notes = Rc::clone(&sel_notes);
            folder_obj.connect_notify_local(Some(SELECTED), move |_, _| {
                sel_notes.set(sel_notes.get() + 1)
            });
        }
        assert!(!folder_obj.selected());
        folder_obj.set_selected(false);
        assert_eq!(sel_notes.get(), 0);
        folder_obj.set_selected(true);
        folder_obj.set_selected(true);
        assert!(folder_obj.selected());
        assert!(folder_obj.property::<bool>(SELECTED));
        assert_eq!(sel_notes.get(), 1);
        folder_obj.set_selected(false);
        assert_eq!(sel_notes.get(), 2);
    }
}
