//! Favourite-folder contents: static 880-clamped header (cover, creator,
//! intro, count, public/private, sort dropdown, 「播放全部」), 520-clamped
//! SearchBar, and a virtualized `ListView` of 106 px [`LibraryRow`] items.
//!
//! Someone else's folder (opened from a dynamic card) stays read-only:
//! the HeaderBar「更多」menu, batch mode, and row unfav buttons remain
//! hidden until `data.info.upper_mid` matches the logged-in mid.
//! Own folders support multi-select batch copy / move / delete and cleaning
//! all expired items.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use bili_api::{
    Client, FAV_PS, FavFolderInfo, FavOrder, FavResourceItem, FavResourceKey, FavResourcePage,
};
use gtk4::gdk;
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::appearance::{self, AppearanceState, FavViewMode};
use crate::cover_cache::CoverCache;
use crate::fav_dialogs;
use crate::feed_model::{
    GRID_MARGIN, ScrollTrigger, content_shorter_than_viewport, cover_size, format_views,
};
use crate::play_queue::{self, PlayQueue, QUEUE_MAX};
use crate::runtime;
use crate::subscribe_button::{OnSubscriptionChanged, SubTarget, SubscribeButton};
use crate::tab_open::TabOpenHooks;
use crate::theme;
use crate::vod::{self, VodRequest};
use crate::widgets::cover_picture::CoverPicture;
use crate::widgets::creator_button::CreatorButton;
use crate::widgets::fav_card::{FavGridCard, FavObject, bind_fav_row};
use crate::widgets::fav_folder_card::present_folder_delete_confirm;
use crate::widgets::filter_bar::style_dropdown;
use crate::widgets::library_row::LibraryRow;
use crate::widgets::stats_row::local_now;

const CLAMP_MAX: i32 = 880;
const HEADER_CLAMP_MAX: i32 = 1200;
const HEADER_COVER_W: i32 = 176;
const HEADER_COVER_H: i32 = 110;
const MAX_EMPTY_BATCHES: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FavTicket {
    pub generation: u32,
    pub page: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FavPhase {
    Idle,
    Loading,
    Failed,
}

/// Pagination state machine. Past-the-end requests are never sent
/// (`count` math when idle, `has_more` when searching, and `end`).
#[derive(Debug)]
pub struct FavModel {
    phase: FavPhase,
    next_page: u32,
    generation: u32,
    seen: HashSet<i64>,
    total: Option<i64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
    keyword: String,
    order: FavOrder,
}

impl Default for FavModel {
    fn default() -> Self {
        Self::new()
    }
}

impl FavModel {
    pub fn new() -> Self {
        Self {
            phase: FavPhase::Idle,
            next_page: 1,
            generation: 0,
            seen: HashSet::new(),
            total: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
            keyword: String::new(),
            order: FavOrder::default(),
        }
    }

    pub fn keyword(&self) -> &str {
        &self.keyword
    }

    pub fn order(&self) -> FavOrder {
        self.order
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    pub fn set_order(&mut self, order: FavOrder) {
        self.order = order;
    }

    pub fn set_keyword(&mut self, keyword: &str) {
        self.keyword = keyword.trim().to_string();
    }

    fn searching(&self) -> bool {
        !self.keyword.is_empty()
    }

    fn past_last_page(&self) -> bool {
        if self.searching() {
            return false;
        }
        self.total.is_some_and(|t| {
            let t = u64::try_from(t.max(0)).unwrap_or(0);
            u64::from(self.next_page.saturating_sub(1)) * u64::from(FAV_PS) >= t
        })
    }

    pub fn begin_load(&mut self) -> Option<FavTicket> {
        if self.phase == FavPhase::Loading || self.end {
            return None;
        }
        if self.past_last_page() {
            self.end = true;
            return None;
        }
        self.phase = FavPhase::Loading;
        Some(FavTicket {
            generation: self.generation,
            page: self.next_page,
        })
    }

    pub fn loaded(
        &mut self,
        ticket: FavTicket,
        page: FavResourcePage,
    ) -> Option<Vec<FavResourceItem>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = FavPhase::Idle;
        self.total = Some(page.count);
        self.next_page = self.next_page.saturating_add(1);
        let server_empty = page.items.is_empty();
        let mut fresh = Vec::new();
        for item in page.items {
            if item.aid > 0 {
                if self.seen.insert(item.aid) {
                    fresh.push(item);
                }
            } else {
                fresh.push(item);
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        let streak_end = server_empty || self.empty_streak >= MAX_EMPTY_BATCHES;
        self.end = if self.searching() {
            !page.has_more || streak_end
        } else {
            let total = u64::try_from(page.count.max(0)).unwrap_or(0);
            let last = u64::from(ticket.page) * u64::from(FAV_PS) >= total;
            last || streak_end
        };
        Some(fresh)
    }

    pub fn failed(&mut self, ticket: FavTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = FavPhase::Failed;
        true
    }

    pub fn restart(&mut self) {
        self.phase = FavPhase::Idle;
        self.next_page = 1;
        self.generation = self.generation.wrapping_add(1);
        self.seen.clear();
        self.total = None;
        self.end = false;
        self.empty_streak = 0;
        self.scroll = ScrollTrigger::new();
    }

    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    pub fn can_autofill(&self) -> bool {
        !self.end && self.phase != FavPhase::Loading && !self.past_last_page()
    }

    pub fn end(&self) -> bool {
        self.end
    }
}

/// Pure-Rust multi-select state machine keyed by `(aid, resource_type)`.
/// Survives scrolling pagination across pages; skips items with non-positive
/// `aid` or `resource_type`.
#[derive(Debug, Default)]
pub struct FavSelection {
    active: bool,
    selected: HashSet<(i64, i64)>,
}

impl FavSelection {
    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn count(&self) -> usize {
        self.selected.len()
    }

    pub fn contains(&self, aid: i64, resource_type: i64) -> bool {
        aid > 0 && resource_type > 0 && self.selected.contains(&(aid, resource_type))
    }

    pub fn enter(&mut self) -> bool {
        if self.active {
            return false;
        }
        self.active = true;
        true
    }

    pub fn exit(&mut self) -> bool {
        if !self.active && self.selected.is_empty() {
            return false;
        }
        self.active = false;
        self.selected.clear();
        true
    }

    pub fn toggle(&mut self, aid: i64, resource_type: i64) -> Option<bool> {
        if !self.active || aid <= 0 || resource_type <= 0 {
            return None;
        }
        let key = (aid, resource_type);
        let now_selected = if self.selected.remove(&key) {
            false
        } else {
            self.selected.insert(key);
            true
        };
        Some(now_selected)
    }

    pub fn select_all(&mut self, items: impl IntoIterator<Item = (i64, i64)>) {
        if !self.active {
            return;
        }
        for (aid, resource_type) in items {
            if aid > 0 && resource_type > 0 {
                self.selected.insert((aid, resource_type));
            }
        }
    }

    pub fn clear(&mut self) {
        self.selected.clear();
    }

    pub fn all_selected(&self, items: impl IntoIterator<Item = (i64, i64)>) -> bool {
        let mut any_valid = false;
        for (aid, resource_type) in items {
            if aid > 0 && resource_type > 0 {
                any_valid = true;
                if !self.selected.contains(&(aid, resource_type)) {
                    return false;
                }
            }
        }
        any_valid
    }

    pub fn remove_keys(&mut self, keys: &[FavResourceKey]) {
        for k in keys {
            self.selected.remove(&(k.id, k.resource_type));
        }
    }

    pub fn keys_in_order(
        &self,
        items: impl IntoIterator<Item = (i64, i64)>,
    ) -> Vec<FavResourceKey> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (id, resource_type) in items {
            if id > 0
                && resource_type > 0
                && self.selected.contains(&(id, resource_type))
                && seen.insert((id, resource_type))
            {
                out.push(FavResourceKey { id, resource_type });
            }
        }
        out
    }
}

type OnRemove = Rc<dyn Fn(&FavObject)>;
pub type OnFolderEdited = Rc<dyn Fn(i64, String, String, i64)>;
pub type OnTitleChanged = Rc<dyn Fn(&str)>;

#[derive(Default)]
struct Handlers {
    open_prepared: Option<Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>>,
    open_space: Option<Rc<dyn Fn(i64, String)>>,
    on_folder_edited: Option<OnFolderEdited>,
    on_folder_deleted: Option<Rc<dyn Fn(i64)>>,
    on_title_changed: Option<OnTitleChanged>,
    on_remove: Option<OnRemove>,
}

/// Reusable favourite-folder contents view (header, search bar, batch bar,
/// and dual adaptive `GridView` / `ListView` sharing one `ListStore`).
///
/// Hosted either by the standalone [`FavPage`] shell (external/read-only
/// links) or embedded inside `FavFoldersPage`'s split view.
pub struct FavContentView {
    root: gtk4::Box,
    toasts: adw::ToastOverlay,
    client: Client,
    cache: Rc<CoverCache>,
    media_id: i64,
    own_mid: i64,
    writable: Rc<Cell<bool>>,
    model: RefCell<FavModel>,
    pending_removes: Rc<RefCell<HashSet<i64>>>,
    selection: RefCell<FavSelection>,
    selecting_flag: Rc<Cell<bool>>,
    handlers: Rc<RefCell<Handlers>>,
    opening: Cell<bool>,
    writing: Cell<bool>,
    title: RefCell<String>,
    view_toggle_btn: gtk4::Button,
    search_btn: gtk4::ToggleButton,
    more_btn: gtk4::MenuButton,
    actions: gio::SimpleActionGroup,
    batch_action: gio::SimpleAction,
    edit_action: gio::SimpleAction,
    clean_action: gio::SimpleAction,
    search_bar: gtk4::SearchBar,
    search_entry: gtk4::SearchEntry,
    batch_bar: gtk4::Box,
    batch_cancel_btn: gtk4::Button,
    batch_count_label: gtk4::Label,
    batch_select_all_btn: gtk4::Button,
    batch_copy_btn: gtk4::Button,
    batch_move_btn: gtk4::Button,
    batch_del_btn: gtk4::Button,
    header_wrap: gtk4::Box,
    header_cover: CoverPicture,
    header_title: gtk4::Label,
    header_creator: Rc<CreatorButton>,
    header_intro: gtk4::Label,
    header_meta: gtk4::Label,
    header_cover_url: RefCell<Option<String>>,
    header_filled: Cell<bool>,
    header_info: RefCell<Option<FavFolderInfo>>,
    order_drop: gtk4::DropDown,
    play_all_btn: gtk4::Button,
    play_all_toast: RefCell<Option<adw::Toast>>,
    /// 「订阅」 / 「已订阅」 before 「播放全部」: someone else's folder only.
    subscribe: Rc<SubscribeButton>,
    /// The first `data.info` set (or hid) the subscribe button; later
    /// pages and searches leave it alone.
    subscribe_set: Cell<bool>,
    stack: gtk4::Stack,
    grid_view: gtk4::GridView,
    list_view: gtk4::ListView,
    status: adw::StatusPage,
    status_spinner: gtk4::Spinner,
    retry_btn: gtk4::Button,
    items: gio::ListStore,
    grid_vadj: gtk4::Adjustment,
    list_vadj: gtk4::Adjustment,
    view_mode: Cell<FavViewMode>,
}

impl Drop for FavContentView {
    fn drop(&mut self) {
        if let Some(toast) = self.play_all_toast.get_mut().take() {
            toast.dismiss();
        }
    }
}

impl FavContentView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        media_id: i64,
        title: &str,
        own_mid: i64,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        let view = Self::build(client, cache, toasts, media_id, title, own_mid, tab_open);
        view.load_page();
        view
    }

    #[cfg(test)]
    pub(crate) fn new_offline(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        media_id: i64,
        title: &str,
        own_mid: i64,
    ) -> Rc<Self> {
        Self::build(client, cache, toasts, media_id, title, own_mid, None)
    }

    fn build(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        media_id: i64,
        title: &str,
        own_mid: i64,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        theme::install();
        crate::pages::home::install_css();

        let heading = if title.is_empty() { "收藏夹" } else { title };
        let initial_mode = AppearanceState::get().fav_view_mode();

        let view_toggle_btn = gtk4::Button::builder()
            .css_classes(["flat", theme::ICON_BTN])
            .build();
        sync_view_toggle_button(&view_toggle_btn, initial_mode);

        let search_btn = gtk4::ToggleButton::builder()
            .icon_name(crate::icons::SEARCH)
            .css_classes(["flat", theme::ICON_BTN])
            .tooltip_text("搜索")
            .build();
        let menu = gio::Menu::new();
        menu.append(Some("批量管理"), Some("fav.batch"));
        menu.append(Some("编辑收藏夹"), Some("fav.edit"));
        menu.append(Some("清除失效内容"), Some("fav.clean"));
        let more_btn = theme::menu_button(&menu);
        more_btn.set_icon_name(crate::icons::MENU);
        more_btn.add_css_class("flat");
        more_btn.add_css_class(theme::ICON_BTN);
        more_btn.set_tooltip_text(Some("更多"));
        more_btn.set_visible(false);

        let search_entry = crate::widgets::search_entry::new("搜索收藏");
        let search_clamp = crate::widgets::search_entry::clamp(&search_entry);
        let search_bar = gtk4::SearchBar::builder()
            .show_close_button(true)
            .css_classes([theme::LIBRARY_SEARCHBAR])
            .child(&search_clamp)
            .build();
        search_bar.connect_entry(&search_entry);

        let batch = build_batch_bar();

        let folder_header = build_folder_header();
        let subscribe =
            SubscribeButton::new(client.clone(), toasts.clone(), SubTarget::Folder(media_id));
        folder_header
            .controls
            .insert_child_after(subscribe.widget(), Some(&folder_header.spacer));
        let items = gio::ListStore::new::<FavObject>();
        let handlers = Rc::new(RefCell::new(Handlers::default()));
        let writable = Rc::new(Cell::new(false));
        let selecting_flag = Rc::new(Cell::new(false));

        let grid_view = build_fav_grid(
            &items,
            &cache,
            &handlers,
            &writable,
            &selecting_flag,
            tab_open.clone(),
        );
        let grid_scroll = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&grid_scroll);
        grid_scroll.set_child(Some(&grid_view));
        grid_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        grid_scroll.set_vexpand(true);
        let grid_vadj = grid_scroll.vadjustment();

        let list_view = build_fav_list(
            &items,
            &cache,
            &handlers,
            &writable,
            &selecting_flag,
            tab_open,
        );
        let list_clamp = adw::ClampScrollable::builder()
            .maximum_size(CLAMP_MAX)
            .tightening_threshold(CLAMP_MAX)
            .child(&list_view)
            .build();
        let list_scroll = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&list_scroll);
        list_scroll.set_child(Some(&list_clamp));
        list_scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        list_scroll.set_vexpand(true);
        let list_vadj = list_scroll.vadjustment();

        let status_spinner = gtk4::Spinner::new();
        status_spinner.set_size_request(32, 32);
        let retry_btn = gtk4::Button::builder()
            .label("重试")
            .css_classes([theme::STATUS_PILL])
            .build();
        let status = adw::StatusPage::builder()
            .title("加载中")
            .child(&status_spinner)
            .build();
        status.add_css_class(theme::STATUS_PAGE);

        let stack = gtk4::Stack::new();
        stack.set_transition_type(gtk4::StackTransitionType::None);
        stack.add_named(&grid_scroll, Some("grid"));
        stack.add_named(&list_scroll, Some("list"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");
        stack.set_vexpand(true);
        stack.set_hexpand(true);

        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.append(&search_bar);
        root.append(&batch.wrap);
        root.append(&folder_header.wrap);
        root.append(&stack);

        let batch_action = gio::SimpleAction::new("batch", None);
        let edit_action = gio::SimpleAction::new("edit", None);
        let clean_action = gio::SimpleAction::new("clean", None);
        batch_action.set_enabled(false);
        edit_action.set_enabled(false);
        clean_action.set_enabled(false);
        let actions = gio::SimpleActionGroup::new();
        actions.add_action(&batch_action);
        actions.add_action(&edit_action);
        actions.add_action(&clean_action);

        let this = Rc::new(Self {
            root,
            toasts,
            client,
            cache,
            media_id,
            own_mid,
            writable,
            model: RefCell::new(FavModel::new()),
            pending_removes: Rc::default(),
            selection: RefCell::new(FavSelection::default()),
            selecting_flag: Rc::clone(&selecting_flag),
            handlers,
            opening: Cell::new(false),
            writing: Cell::new(false),
            title: RefCell::new(heading.to_owned()),
            view_toggle_btn,
            search_btn,
            more_btn,
            actions,
            batch_action,
            edit_action,
            clean_action,
            search_bar,
            search_entry,
            batch_bar: batch.wrap,
            batch_cancel_btn: batch.cancel_btn,
            batch_count_label: batch.count_label,
            batch_select_all_btn: batch.select_all_btn,
            batch_copy_btn: batch.copy_btn,
            batch_move_btn: batch.move_btn,
            batch_del_btn: batch.del_btn,
            header_wrap: folder_header.wrap,
            header_cover: folder_header.cover,
            header_title: folder_header.title,
            header_creator: folder_header.creator,
            header_intro: folder_header.intro,
            header_meta: folder_header.meta,
            header_cover_url: RefCell::new(None),
            header_filled: Cell::new(false),
            header_info: RefCell::new(None),
            order_drop: folder_header.order,
            play_all_btn: folder_header.play_all,
            play_all_toast: RefCell::new(None),
            subscribe,
            subscribe_set: Cell::new(false),
            stack,
            grid_view,
            list_view,
            status,
            status_spinner,
            retry_btn,
            items,
            grid_vadj,
            list_vadj,
            view_mode: Cell::new(initial_mode),
        });

        this.bind_widgets(selecting_flag);
        this
    }

    pub fn widget(&self) -> &gtk4::Box {
        &self.root
    }

    pub fn media_id(&self) -> i64 {
        self.media_id
    }

    pub fn title(&self) -> String {
        self.title.borrow().clone()
    }

    pub fn view_toggle_btn(&self) -> &gtk4::Button {
        &self.view_toggle_btn
    }

    pub fn search_btn(&self) -> &gtk4::ToggleButton {
        &self.search_btn
    }

    pub fn more_btn(&self) -> &gtk4::MenuButton {
        &self.more_btn
    }

    pub fn action_group(&self) -> &gio::SimpleActionGroup {
        &self.actions
    }

    pub fn search_bar(&self) -> &gtk4::SearchBar {
        &self.search_bar
    }

    pub fn handle_escape(&self) -> bool {
        if self.selection.borrow().is_active() && !self.writing.get() {
            self.exit_batch();
            return true;
        }
        false
    }

    /// Update the displayed title after the parent sidebar renamed this folder.
    pub fn sync_external_title(&self, title: &str) {
        let heading = if title.is_empty() { "收藏夹" } else { title };
        *self.title.borrow_mut() = heading.to_owned();
        if let Some(info) = self.header_info.borrow_mut().as_mut() {
            info.title = title.to_owned();
            self.header_title.set_label(title);
        }
        if let Some(cb) = self.handlers.borrow().on_title_changed.clone() {
            cb(heading);
        }
    }

    pub fn sync_external_subscription(&self, subscribed: bool) {
        if shows_subscribe(
            self.header_info
                .borrow()
                .as_ref()
                .map_or(0, |i| i.upper_mid),
            self.own_mid,
        ) {
            self.subscribe.set_subscribed(subscribed);
        }
    }

    pub fn teardown(&self) {
        self.status_spinner.stop();
        self.search_bar
            .set_key_capture_widget(None::<&gtk4::Widget>);
        if let Some(toast) = self.play_all_toast.borrow_mut().take() {
            toast.dismiss();
        }
    }

    pub fn connect_prepared(&self, f: Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>) {
        self.handlers.borrow_mut().open_prepared = Some(f);
    }

    pub fn connect_open_space(&self, f: Rc<dyn Fn(i64, String)>) {
        self.handlers.borrow_mut().open_space = Some(f);
    }

    pub fn connect_folder_edited(&self, f: OnFolderEdited) {
        self.handlers.borrow_mut().on_folder_edited = Some(f);
    }

    pub fn connect_folder_deleted(&self, f: Rc<dyn Fn(i64)>) {
        self.handlers.borrow_mut().on_folder_deleted = Some(f);
    }

    pub fn connect_title_changed(&self, f: OnTitleChanged) {
        self.handlers.borrow_mut().on_title_changed = Some(f);
    }

    /// A subscribe / unsubscribe on this folder went through.
    pub fn connect_subscription_changed(&self, f: OnSubscriptionChanged) {
        self.subscribe.connect_changed(f);
    }

    fn toast(&self, message: &str) {
        crate::toasts::show(&self.toasts, message);
    }

    fn active_mode_name(&self) -> &'static str {
        match self.view_mode.get() {
            FavViewMode::Grid => "grid",
            FavViewMode::List => "list",
        }
    }

    fn active_vadj(&self) -> &gtk4::Adjustment {
        match self.view_mode.get() {
            FavViewMode::Grid => &self.grid_vadj,
            FavViewMode::List => &self.list_vadj,
        }
    }

    fn apply_view_mode(&self, mode: FavViewMode) {
        self.view_mode.set(mode);
        sync_view_toggle_button(&self.view_toggle_btn, mode);
        if self.items.n_items() > 0 {
            self.status_spinner.stop();
            self.stack.set_visible_child_name(self.active_mode_name());
        }
    }

    fn bind_widgets(self: &Rc<Self>, selecting_flag: Rc<Cell<bool>>) {
        {
            let this = Rc::downgrade(self);
            self.root.connect_map(move |_| {
                if let Some(this) = this.upgrade()
                    && this.stack.visible_child_name().as_deref() == Some("status")
                    && this
                        .status
                        .child()
                        .is_some_and(|child| child.is::<gtk4::Spinner>())
                {
                    this.status_spinner.start();
                }
            });
        }
        {
            let spinner = self.status_spinner.downgrade();
            self.root.connect_unmap(move |_| {
                if let Some(spinner) = spinner.upgrade() {
                    spinner.stop();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.view_toggle_btn.connect_clicked(move |_| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                let next = match this.view_mode.get() {
                    FavViewMode::Grid => FavViewMode::List,
                    FavViewMode::List => FavViewMode::Grid,
                };
                this.apply_view_mode(next);
                AppearanceState::get().set_fav_view_mode(next);
                if let Err(e) = appearance::save_fav_view_mode(&appearance::settings_path(), next) {
                    tracing::warn!(error = %e, "cannot save fav view mode");
                    this.toast(&format!("无法保存外观设置：{e}"));
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            AppearanceState::get().connect_fav_view_mode_while(&self.root, move |_, mode| {
                if let Some(this) = this.upgrade()
                    && this.view_mode.get() != mode
                {
                    this.apply_view_mode(mode);
                }
            });
        }
        {
            let this_weak = Rc::downgrade(self);
            self.handlers.borrow_mut().on_remove = Some(Rc::new(move |obj| {
                if let Some(this) = this_weak.upgrade() {
                    this.start_remove(obj);
                }
            }));
        }
        {
            let this_weak = Rc::downgrade(self);
            let selecting_flag = Rc::clone(&selecting_flag);
            self.list_view.connect_activate(move |_, pos| {
                if let Some(this) = this_weak.upgrade() {
                    this.on_row_activated(pos, &selecting_flag);
                }
            });
        }
        {
            let this_weak = Rc::downgrade(self);
            self.grid_view.connect_activate(move |_, pos| {
                if let Some(this) = this_weak.upgrade() {
                    this.on_row_activated(pos, &selecting_flag);
                }
            });
        }
        {
            let this_weak = Rc::downgrade(self);
            self.header_creator.connect_open_space(move |mid, name| {
                if let Some(this) = this_weak.upgrade()
                    && let Some(open) = this.handlers.borrow().open_space.clone()
                {
                    open(mid, name);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.retry_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.retry();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.batch_action.connect_activate(move |_, _| {
                if let Some(this) = this.upgrade() {
                    this.enter_batch();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.edit_action.connect_activate(move |_, _| {
                if let Some(this) = this.upgrade() {
                    this.prompt_edit();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.clean_action.connect_activate(move |_, _| {
                if let Some(this) = this.upgrade() {
                    this.prompt_clean_invalid();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.search_btn.connect_toggled(move |btn| {
                if let Some(this) = this.upgrade() {
                    if this.selection.borrow().is_active() || this.writing.get() {
                        btn.set_active(this.search_bar.is_search_mode());
                        return;
                    }
                    this.search_bar.set_search_mode(btn.is_active());
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.search_entry.connect_activate(move |entry| {
                if let Some(this) = this.upgrade() {
                    this.on_search_activate(&entry.text());
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.search_entry.connect_search_changed(move |entry| {
                if let Some(this) = this.upgrade() {
                    this.on_search_changed(&entry.text());
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.search_bar
                .connect_search_mode_enabled_notify(move |bar| {
                    if let Some(this) = this.upgrade() {
                        let enabled = bar.is_search_mode();
                        this.search_btn.set_active(enabled);
                        this.on_search_mode(enabled);
                    }
                });
        }
        {
            let this = Rc::downgrade(self);
            self.play_all_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.start_play_all();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.order_drop.connect_selected_notify(move |drop| {
                if let Some(this) = this.upgrade() {
                    this.on_order_changed(drop.selected());
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.batch_cancel_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.exit_batch();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.batch_select_all_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.toggle_select_all();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.batch_copy_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.prompt_batch_transfer(true);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.batch_move_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.prompt_batch_transfer(false);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.batch_del_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.prompt_batch_delete();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.grid_vadj.connect_value_changed(move |_| {
                if let Some(this) = this.upgrade()
                    && this.view_mode.get() == FavViewMode::Grid
                {
                    this.on_scroll();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.grid_vadj.connect_changed(move |_| {
                if let Some(this) = this.upgrade()
                    && this.view_mode.get() == FavViewMode::Grid
                {
                    this.autofill_if_short();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.list_vadj.connect_value_changed(move |_| {
                if let Some(this) = this.upgrade()
                    && this.view_mode.get() == FavViewMode::List
                {
                    this.on_scroll();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.list_vadj.connect_changed(move |_| {
                if let Some(this) = this.upgrade()
                    && this.view_mode.get() == FavViewMode::List
                {
                    this.autofill_if_short();
                }
            });
        }
    }

    fn on_row_activated(self: &Rc<Self>, pos: u32, selecting_flag: &Rc<Cell<bool>>) {
        let Some(obj) = self.items.item(pos).and_downcast::<FavObject>() else {
            return;
        };
        let item = obj.item().clone();
        if self.selection.borrow().is_active() {
            if self.writing.get() {
                return;
            }
            let Some(now_selected) = self
                .selection
                .borrow_mut()
                .toggle(item.aid, item.resource_type)
            else {
                self.toast("该条目不支持批量操作");
                return;
            };
            selecting_flag.set(true);
            self.rebind_row(pos, |fresh| fresh.set_selected(now_selected));
            self.sync_controls();
            return;
        }
        if item.invalid {
            return;
        }
        self.start_open(&item);
    }

    fn active_items_widget(&self) -> &gtk4::Widget {
        match self.view_mode.get() {
            FavViewMode::Grid => self.grid_view.upcast_ref(),
            FavViewMode::List => self.list_view.upcast_ref(),
        }
    }

    fn focus_in_list(&self) -> bool {
        let target = self.active_items_widget();
        target
            .root()
            .and_then(|root| gtk4::prelude::RootExt::focus(&root))
            .is_some_and(|focus| {
                focus.is_mapped() && (&focus == target || focus.is_ancestor(target))
            })
    }

    /// Replace one item with a fresh `FavObject` via `splice` so `GridView` /
    /// `ListView` always triggers `bind` and updates visible items immediately.
    fn rebind_row(&self, pos: u32, mutate: impl FnOnce(&FavObject)) {
        let Some(obj) = self.items.item(pos).and_downcast::<FavObject>() else {
            return;
        };
        let fresh = obj.clone_with_state();
        mutate(&fresh);
        let had_focus = self.focus_in_list();
        self.items.splice(pos, 1, &[fresh]);
        if had_focus && !self.focus_in_list() {
            match self.view_mode.get() {
                FavViewMode::Grid => {
                    self.grid_view
                        .scroll_to(pos, gtk4::ListScrollFlags::FOCUS, None);
                }
                FavViewMode::List => {
                    self.list_view
                        .scroll_to(pos, gtk4::ListScrollFlags::FOCUS, None);
                }
            }
        }
    }

    /// Replace every item with a fresh `FavObject` in one `splice` so
    /// `GridView` / `ListView` rebinds every visible item immediately.
    fn rebind_all_rows(&self, sync_selection: bool) {
        let n = self.items.n_items();
        if n == 0 {
            return;
        }
        let sel = sync_selection.then(|| self.selection.borrow());
        let mut replacement = Vec::with_capacity(n as usize);
        for i in 0..n {
            if let Some(obj) = self.items.item(i).and_downcast::<FavObject>() {
                let fresh = obj.clone_with_state();
                if let Some(sel) = sel.as_deref() {
                    let item = fresh.item();
                    fresh.set_selected(
                        sel.is_active() && sel.contains(item.aid, item.resource_type),
                    );
                }
                replacement.push(fresh);
            }
        }
        drop(sel);
        let had_focus = self.focus_in_list();
        self.items.splice(0, n, &replacement);
        if had_focus && !self.focus_in_list() && !self.active_items_widget().grab_focus() {
            self.park_focus_fallback();
        }
    }

    fn item_keys(&self) -> Vec<(i64, i64)> {
        let mut keys = Vec::with_capacity(self.items.n_items() as usize);
        for i in 0..self.items.n_items() {
            if let Some(obj) = self.items.item(i).and_downcast::<FavObject>() {
                let item = obj.item();
                keys.push((item.aid, item.resource_type));
            }
        }
        keys
    }

    fn refresh_all_rows(&self) {
        self.rebind_all_rows(true);
    }

    /// Synchronize HeaderBar, More menu, search, sort, play-all, and batch-bar
    /// sensitivity/visibility against `writable`, `writing`, and `selection`.
    fn sync_controls(&self) {
        let writable = self.writable.get();
        let writing = self.writing.get();
        let selecting = self.selection.borrow().is_active();
        let n_items = self.items.n_items();

        self.more_btn.set_visible(writable);
        self.more_btn
            .set_sensitive(writable && !writing && !selecting);
        self.batch_action
            .set_enabled(writable && !writing && !selecting && n_items > 0);
        self.edit_action
            .set_enabled(writable && !writing && !selecting);
        self.clean_action
            .set_enabled(writable && !writing && !selecting);

        self.order_drop.set_sensitive(!writing && !selecting);
        self.play_all_btn
            .set_sensitive(!writing && !selecting && !self.opening.get());
        self.search_btn.set_sensitive(!writing && !selecting);
        self.search_entry.set_sensitive(!writing && !selecting);

        self.batch_bar.set_visible(writable && selecting);
        if writable && selecting {
            let count = self.selection.borrow().count();
            let keys = self.item_keys();
            let any_valid = keys.iter().any(|&(aid, rt)| aid > 0 && rt > 0);
            let all_sel = self.selection.borrow().all_selected(keys);
            self.batch_count_label
                .set_label(&format!("已选 {count} 项"));
            self.batch_select_all_btn
                .set_label(if all_sel { "取消全选" } else { "全选" });
            self.batch_select_all_btn
                .set_sensitive(!writing && any_valid);
            self.batch_cancel_btn.set_sensitive(!writing);
            self.batch_copy_btn.set_sensitive(!writing && count > 0);
            self.batch_move_btn.set_sensitive(!writing && count > 0);
            self.batch_del_btn.set_sensitive(!writing && count > 0);
        }
    }

    fn set_list_selecting_flag(&self, active: bool) {
        if let Some(flag) = self.list_view_selecting_flag() {
            flag.set(active);
        }
    }

    fn list_view_selecting_flag(&self) -> Option<Rc<Cell<bool>>> {
        Some(Rc::clone(&self.selecting_flag))
    }

    fn enter_batch(&self) {
        if !self.writable.get() || self.writing.get() || self.items.n_items() == 0 {
            return;
        }
        if self.selection.borrow_mut().enter() {
            self.set_list_selecting_flag(true);
            self.refresh_all_rows();
            self.sync_controls();
        }
    }

    fn exit_batch(&self) {
        if self.selection.borrow_mut().exit() {
            self.set_list_selecting_flag(false);
            self.refresh_all_rows();
            self.sync_controls();
        }
    }

    fn toggle_select_all(&self) {
        if !self.selection.borrow().is_active() || self.writing.get() {
            return;
        }
        let keys = self.item_keys();
        {
            let mut sel = self.selection.borrow_mut();
            if sel.all_selected(keys.iter().copied()) {
                sel.clear();
            } else {
                sel.select_all(keys);
            }
        }
        self.refresh_all_rows();
        self.sync_controls();
    }

    fn selected_keys_in_order(&self) -> Vec<FavResourceKey> {
        let keys = self.item_keys();
        self.selection.borrow().keys_in_order(keys)
    }

    fn prompt_batch_transfer(self: &Rc<Self>, is_copy: bool) {
        if !self.writable.get() || self.writing.get() {
            return;
        }
        let selected = self.selected_keys_in_order();
        if selected.is_empty() {
            return;
        }
        let this = Rc::downgrade(self);
        let selected_count = selected.len();
        fav_dialogs::present_target_folder_dialog(
            self.window().as_ref(),
            self.client.clone(),
            self.media_id,
            selected_count,
            is_copy,
            move |tar_media_id| {
                if let Some(this) = this.upgrade() {
                    this.start_batch_transfer(is_copy, tar_media_id, selected.clone());
                }
            },
        );
    }

    fn start_batch_transfer(
        self: &Rc<Self>,
        is_copy: bool,
        tar_media_id: i64,
        keys: Vec<FavResourceKey>,
    ) {
        if !self.writable.get()
            || self.writing.get()
            || self.media_id <= 0
            || tar_media_id <= 0
            || tar_media_id == self.media_id
            || keys.is_empty()
        {
            return;
        }
        self.writing.set(true);
        self.sync_controls();
        let client = self.client.clone();
        let src_media_id = self.media_id;
        let keys_for_req = keys.clone();
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move {
                if is_copy {
                    client
                        .fav_resources_copy(src_media_id, tar_media_id, &keys_for_req)
                        .await
                } else {
                    client
                        .fav_resources_move(src_media_id, tar_media_id, &keys_for_req)
                        .await
                }
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.writing.set(false);
            match result {
                Ok(Ok(())) => {
                    let count = keys.len();
                    if !is_copy {
                        this.apply_removed_keys(&keys);
                    }
                    this.exit_batch();
                    this.sync_controls();
                    let msg = if is_copy {
                        format!("已复制 {count} 项")
                    } else {
                        format!("已移动 {count} 项")
                    };
                    this.toast(&msg);
                }
                Ok(Err(e)) => {
                    this.sync_controls();
                    this.toast(&fav_error_message(&e));
                }
                Err(e) => {
                    this.sync_controls();
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "fav transfer join failed");
                }
            }
        });
    }

    fn prompt_batch_delete(self: &Rc<Self>) {
        if !self.writable.get() || self.writing.get() {
            return;
        }
        let selected = self.selected_keys_in_order();
        if selected.is_empty() {
            return;
        }
        let this = Rc::downgrade(self);
        fav_dialogs::present_batch_delete_confirm(
            self.window().as_ref(),
            selected.len(),
            move || {
                if let Some(this) = this.upgrade() {
                    this.start_batch_delete(selected.clone());
                }
            },
        );
    }

    fn start_batch_delete(self: &Rc<Self>, keys: Vec<FavResourceKey>) {
        if !self.writable.get() || self.writing.get() || self.media_id <= 0 || keys.is_empty() {
            return;
        }
        self.writing.set(true);
        self.sync_controls();
        let client = self.client.clone();
        let media_id = self.media_id;
        let keys_for_req = keys.clone();
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move {
                client
                    .fav_resources_batch_del(media_id, &keys_for_req)
                    .await
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.writing.set(false);
            match result {
                Ok(Ok(())) => {
                    let count = keys.len();
                    this.apply_removed_keys(&keys);
                    this.exit_batch();
                    this.sync_controls();
                    this.toast(&format!("已移除 {count} 项"));
                }
                Ok(Err(e)) => {
                    this.sync_controls();
                    this.toast(&fav_error_message(&e));
                }
                Err(e) => {
                    this.sync_controls();
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "fav batch del join failed");
                }
            }
        });
    }

    fn prompt_clean_invalid(self: &Rc<Self>) {
        if !self.writable.get() || self.writing.get() || self.media_id <= 0 {
            return;
        }
        let this = Rc::downgrade(self);
        fav_dialogs::present_clean_invalid_confirm(self.window().as_ref(), move || {
            if let Some(this) = this.upgrade() {
                this.start_clean_invalid();
            }
        });
    }

    fn start_clean_invalid(self: &Rc<Self>) {
        if !self.writable.get() || self.writing.get() || self.media_id <= 0 {
            return;
        }
        self.writing.set(true);
        self.sync_controls();
        let client = self.client.clone();
        let media_id = self.media_id;
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result =
                runtime::spawn(async move { client.fav_resources_clean(media_id).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.writing.set(false);
            match result {
                Ok(Ok(())) => {
                    this.toast("已清除失效内容");
                    this.header_filled.set(false);
                    this.model.borrow_mut().restart();
                    this.reload_list();
                    this.sync_controls();
                }
                Ok(Err(e)) => {
                    this.sync_controls();
                    this.toast(&fav_error_message(&e));
                }
                Err(e) => {
                    this.sync_controls();
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "fav clean join failed");
                }
            }
        });
    }

    fn apply_removed_keys(self: &Rc<Self>, keys: &[FavResourceKey]) {
        let key_set: HashSet<(i64, i64)> = keys.iter().map(|k| (k.id, k.resource_type)).collect();
        self.selection.borrow_mut().remove_keys(keys);
        let mut removed = 0i64;
        for i in (0..self.items.n_items()).rev() {
            if let Some(obj) = self.items.item(i).and_downcast::<FavObject>() {
                let item = obj.item();
                if key_set.contains(&(item.aid, item.resource_type)) {
                    self.items.remove(i);
                    removed += 1;
                }
            }
        }
        self.decrement_header_count(removed);
        if self.items.n_items() == 0 {
            if self.model.borrow().end() {
                self.show_status_empty();
            } else {
                self.load_page();
            }
        }
    }

    fn increment_header_count(&self, delta: u64) {
        let updated = {
            let mut info = self.header_info.borrow_mut();
            let Some(info) = info.as_mut() else {
                return;
            };
            info.media_count = info
                .media_count
                .saturating_add(i64::try_from(delta).unwrap_or(i64::MAX));
            info.clone()
        };
        self.update_header_text(&updated);
    }

    fn decrement_header_count(&self, delta: i64) {
        if delta <= 0 {
            return;
        }
        let updated = {
            let mut info_ref = self.header_info.borrow_mut();
            let Some(info) = info_ref.as_mut() else {
                return;
            };
            info.media_count = (info.media_count - delta).max(0);
            info.clone()
        };
        self.update_header_text(&updated);
    }

    fn on_order_changed(self: &Rc<Self>, selected: u32) {
        if self.selection.borrow().is_active() {
            return;
        }
        let Some(order) = usize::try_from(selected)
            .ok()
            .and_then(|i| FavOrder::ALL.get(i).copied())
        else {
            return;
        };
        {
            let mut model = self.model.borrow_mut();
            if model.order() == order {
                return;
            }
            model.set_order(order);
            model.restart();
        }
        self.reload_list();
    }

    fn retry(self: &Rc<Self>) {
        self.model.borrow_mut().restart();
        self.reload_list();
    }

    fn on_search_activate(self: &Rc<Self>, text: &str) {
        if self.selection.borrow().is_active() {
            return;
        }
        let keyword = text.trim();
        if keyword.is_empty() {
            self.clear_search();
            return;
        }
        self.apply_search(keyword);
    }

    fn on_search_changed(self: &Rc<Self>, text: &str) {
        if self.selection.borrow().is_active() || !text.trim().is_empty() {
            return;
        }
        self.clear_search();
    }

    fn on_search_mode(self: &Rc<Self>, enabled: bool) {
        if enabled || self.selection.borrow().is_active() {
            return;
        }
        self.clear_search();
    }

    fn apply_search(self: &Rc<Self>, keyword: &str) {
        {
            let mut model = self.model.borrow_mut();
            model.set_keyword(keyword);
            model.restart();
        }
        self.reload_list();
    }

    fn clear_search(self: &Rc<Self>) {
        if self.model.borrow().keyword().is_empty() {
            return;
        }
        self.apply_search("");
    }

    fn park_focus_before_reload(&self) {
        let Some(win) = self.window() else {
            return;
        };
        let Some(focus) = gtk4::prelude::GtkWindowExt::focus(&win) else {
            return;
        };
        let items_widget = self.active_items_widget();
        if &focus != items_widget && !focus.is_ancestor(items_widget) {
            return;
        }
        self.park_focus_fallback();
    }

    fn park_focus_fallback(&self) {
        if self.search_bar.is_search_mode() && self.search_entry.is_sensitive() {
            self.search_entry.grab_focus();
        } else if self.header_wrap.is_visible() && self.order_drop.is_sensitive() {
            self.order_drop.grab_focus();
        } else {
            self.search_btn.grab_focus();
        }
    }

    pub fn refresh(self: &Rc<Self>) {
        if self.opening.get()
            || self.writing.get()
            || self.selection.borrow().is_active()
            || self.subscribe.model().busy()
            || !self.pending_removes.borrow().is_empty()
        {
            return;
        }
        self.retry();
    }

    fn reload_list(self: &Rc<Self>) {
        self.park_focus_before_reload();
        self.items.remove_all();
        self.grid_vadj.set_value(0.0);
        self.list_vadj.set_value(0.0);
        self.sync_controls();
        self.load_page();
    }

    fn load_page(self: &Rc<Self>) {
        let Some(ticket) = self.model.borrow_mut().begin_load() else {
            return;
        };
        if self.items.n_items() == 0 {
            self.show_status_loading();
        }
        let client = self.client.clone();
        let media_id = self.media_id;
        let (keyword, order) = {
            let model = self.model.borrow();
            (model.keyword().to_owned(), model.order())
        };
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                client
                    .fav_resources(media_id, ticket.page, &keyword, order)
                    .await
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_loaded(ticket, page),
                Ok(Err(ref e)) => this.on_failed(ticket, &fav_error_message(e)),
                Err(e) => this.on_failed(ticket, &format!("fav join: {e}")),
            }
        });
    }

    fn on_loaded(self: &Rc<Self>, ticket: FavTicket, page: FavResourcePage) {
        let info = page.info.clone();
        let Some(fresh) = self.model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        self.apply_info(info);
        {
            let sel = self.selection.borrow();
            let active = sel.is_active();
            for item in fresh {
                let obj = FavObject::new(item);
                let data = obj.item();
                obj.set_selected(active && sel.contains(data.aid, data.resource_type));
                self.items.append(&obj);
            }
        }
        self.sync_controls();
        if self.items.n_items() > 0 {
            self.status_spinner.stop();
            self.stack.set_visible_child_name(self.active_mode_name());
        } else if self.model.borrow().end() {
            self.show_status_empty();
            return;
        }
        if self.model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short();
                }
            });
        }
    }

    fn on_failed(self: &Rc<Self>, ticket: FavTicket, message: &str) {
        if !self.model.borrow_mut().failed(ticket) {
            return;
        }
        if self.items.n_items() == 0 {
            self.show_status_failed(message);
        } else {
            self.toast(message);
        }
    }

    fn on_scroll(self: &Rc<Self>) {
        let adj = self.active_vadj();
        let should_load =
            self.model
                .borrow_mut()
                .scroll_should_load(adj.upper(), adj.value(), adj.page_size());
        if should_load {
            self.load_page();
        }
    }

    fn autofill_if_short(self: &Rc<Self>) {
        let adj = self.active_vadj();
        let fill = self.model.borrow().can_autofill()
            && content_shorter_than_viewport(adj.upper(), adj.page_size());
        if fill {
            self.load_page();
        }
    }

    fn start_open(self: &Rc<Self>, item: &FavResourceItem) {
        if !item.playable() {
            self.toast("暂不支持");
            return;
        }
        if self.opening.replace(true) {
            return;
        }
        self.launch(item.input.clone(), None);
    }

    fn start_play_all(self: &Rc<Self>) {
        if self.writing.get() || self.selection.borrow().is_active() || self.opening.replace(true) {
            return;
        }
        self.play_all_btn.set_sensitive(false);
        *self.play_all_toast.borrow_mut() = Some(crate::toasts::show_persistent(
            &self.toasts,
            "正在准备播放列表…",
        ));
        let (generation, keyword, order) = {
            let model = self.model.borrow();
            (
                model.generation(),
                model.keyword().to_owned(),
                model.order(),
            )
        };
        let client = self.client.clone();
        let media_id = self.media_id;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(
                    async move { collect_fav(&client, media_id, &keyword, order).await },
                )
                .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            let items = match result {
                Ok(Ok(items)) => items,
                Ok(Err(e)) => {
                    this.end_open();
                    this.toast(&fav_error_message(&e));
                    return;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "fav play-all join failed");
                    this.end_open();
                    this.toast("后台任务失败");
                    return;
                }
            };
            if this.model.borrow().generation() != generation {
                tracing::debug!("fav play-all: view changed, queue dropped");
                this.end_open();
                return;
            }
            let title = format!("收藏夹：{}", this.title());
            let Some(queue) = PlayQueue::new(&title, play_queue::from_fav(&items)) else {
                this.end_open();
                this.toast("没有可播放的视频");
                return;
            };
            tracing::debug!(items = queue.items.len(), "fav play-all queue built");
            let first = queue.items[0].bvid.clone();
            this.launch(first, Some((queue, generation)));
        });
    }

    fn launch(self: &Rc<Self>, input: String, queue: Option<(PlayQueue, u32)>) {
        let req = VodRequest::in_app(input);
        let this = Rc::downgrade(self);
        crate::open_timing::begin();
        let client = self.client.clone();
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { vod::prepare_on(client, &req).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.end_open();
            let queue = match queue {
                Some((_, generation)) if this.model.borrow().generation() != generation => {
                    tracing::debug!("play-all: view changed while preparing, queue dropped");
                    return;
                }
                Some((queue, _)) => Some(queue),
                None => None,
            };
            let handler = this.handlers.borrow().open_prepared.clone();
            match (result, handler) {
                (Ok(Ok(mut prepared)), Some(open)) => {
                    prepared.queue = queue;
                    if let Err(e) = open(prepared) {
                        tracing::error!(error = %e, "cannot open player page");
                        this.toast(&format!("{e:#}"));
                    }
                }
                (Ok(Ok(_)), None) => tracing::error!("shell did not connect open_prepared"),
                (Ok(Err(e)), _) => {
                    tracing::warn!(error = %e, "vod prepare failed");
                    this.toast(&format!("{e:#}"));
                }
                (Err(e), _) => {
                    tracing::warn!(error = %e, "vod prepare join failed");
                    this.toast("后台任务失败");
                }
            }
        });
    }

    fn end_open(&self) {
        self.opening.set(false);
        if let Some(toast) = self.play_all_toast.borrow_mut().take() {
            toast.dismiss();
        }
        self.sync_controls();
    }

    fn start_remove(self: &Rc<Self>, obj: &FavObject) {
        let aid = obj.item().aid;
        let resource_type = obj.item().resource_type;
        if aid <= 0
            || resource_type <= 0
            || !self.writable.get()
            || self.selection.borrow().is_active()
            || self.writing.get()
            || obj.busy()
            || self.pending_removes.borrow().contains(&aid)
        {
            return;
        }
        let Some(orig_idx) = (0..self.items.n_items()).find(|&i| {
            self.items
                .item(i)
                .and_downcast::<FavObject>()
                .is_some_and(|x| x.item().aid == aid)
        }) else {
            return;
        };
        let snapshot = obj.clone_with_state();
        snapshot.set_busy(false);
        let generation = self.model.borrow().generation();
        self.park_focus_before_reload();
        self.items.remove(orig_idx);
        self.decrement_header_count(1);
        self.sync_controls();
        self.pending_removes.borrow_mut().insert(aid);
        let pending = crate::toasts::PendingRemoval::new(&self.pending_removes, aid);
        if self.items.n_items() == 0 {
            if self.model.borrow().end() {
                self.show_status_empty();
            } else {
                self.load_page();
            }
        }
        let page = Rc::downgrade(self);
        let on_undo = {
            let page = page.clone();
            let snapshot = snapshot.clone();
            let pending = Rc::clone(&pending);
            move || {
                pending.finish();
                if let Some(page) = page.upgrade() {
                    page.restore_removed(orig_idx, &snapshot, generation);
                }
            }
        };
        let client = self.client.clone();
        let media_id = self.media_id;
        let overlay = self.toasts.downgrade();
        let on_commit = move || {
            let task = runtime::spawn(async move {
                client.fav_resources_del(media_id, aid, resource_type).await
            });
            runtime::spawn_for_identity(async move {
                let message = match task.await {
                    Ok(Ok(())) => {
                        pending.finish();
                        return;
                    }
                    Ok(Err(e)) => fav_error_message(&e),
                    Err(_) => "后台任务失败".to_owned(),
                };
                pending.finish();
                if let Some(page) = page.upgrade() {
                    page.restore_removed(orig_idx, &snapshot, generation);
                    page.toast(&message);
                } else if let Some(overlay) = overlay.upgrade() {
                    crate::toasts::show(&overlay, &message);
                }
            });
        };
        crate::toasts::show_with_undo(&self.toasts, "已移出收藏夹", "撤销", on_undo, on_commit);
    }

    fn restore_removed(&self, orig_idx: u32, obj: &FavObject, generation: u32) {
        if self.model.borrow().generation() != generation
            || (0..self.items.n_items()).any(|i| {
                self.items
                    .item(i)
                    .and_downcast::<FavObject>()
                    .is_some_and(|x| x.item().aid == obj.item().aid)
            })
        {
            return;
        }
        let fresh = obj.clone_with_state();
        let selection = self.selection.borrow();
        fresh.set_selected(
            selection.is_active() && selection.contains(obj.item().aid, obj.item().resource_type),
        );
        drop(selection);
        self.items
            .insert(orig_idx.min(self.items.n_items()), &fresh);
        self.increment_header_count(1);
        self.sync_controls();
        self.status_spinner.stop();
        self.stack.set_visible_child_name("list");
    }

    #[cfg(test)]
    fn set_item_busy_by_aid(&self, aid: i64, busy: bool) {
        if let Some(i) = (0..self.items.n_items()).find(|&i| {
            self.items
                .item(i)
                .and_downcast::<FavObject>()
                .is_some_and(|obj| obj.item().aid == aid)
        }) {
            self.rebind_row(i, |fresh| fresh.set_busy(busy));
        }
    }

    fn apply_info(self: &Rc<Self>, info: Option<FavFolderInfo>) {
        let Some(info) = info else {
            return;
        };
        if !self.subscribe_set.replace(true) && shows_subscribe(info.upper_mid, self.own_mid) {
            self.subscribe.set_subscribed(info.subscribed);
        }
        let current_title = self
            .header_info
            .borrow()
            .as_ref()
            .map(|cur| cur.title.as_str().to_owned())
            .unwrap_or_default();
        if !later_info_replaces_header(self.header_filled.get(), &current_title, &info.title) {
            return;
        }
        self.header_filled.set(true);
        *self.header_info.borrow_mut() = Some(info.clone());
        self.update_header_text(&info);
        self.header_creator.set_creator(
            info.upper_mid,
            &info.upper_name,
            &info.upper_face,
            &self.cache,
        );
        self.bind_header_cover(&info.cover);
        self.header_wrap.set_visible(true);
        self.set_writable(is_own(info.upper_mid, self.own_mid));
    }

    fn set_writable(&self, writable: bool) {
        if !writable && self.selection.borrow().is_active() {
            self.exit_batch();
        }
        let changed = self.writable.replace(writable) != writable;
        self.sync_controls();
        if changed {
            self.rebind_all_rows(false);
        }
    }

    fn update_header_text(&self, info: &FavFolderInfo) {
        let heading = if info.title.is_empty() {
            "收藏夹"
        } else {
            info.title.as_str()
        };
        *self.title.borrow_mut() = heading.to_owned();
        if let Some(cb) = self.handlers.borrow().on_title_changed.clone() {
            cb(heading);
        }
        self.header_title.set_label(&info.title);
        let intro = info.intro.trim();
        if intro.is_empty() {
            self.header_intro.set_label("");
            self.header_intro.set_visible(false);
        } else {
            self.header_intro.set_label(intro);
            self.header_intro.set_visible(true);
        }
        let visibility = if info.is_public() { "公开" } else { "私密" };
        self.header_meta.set_label(&format!(
            "共{}条视频 · {visibility}",
            format_views(info.media_count.max(0) as u64)
        ));
    }

    fn bind_header_cover(self: &Rc<Self>, cover: &str) {
        self.header_cover.set_texture(None);
        if cover.is_empty() {
            *self.header_cover_url.borrow_mut() = None;
            return;
        }
        let scale = crate::cover_cache::widget_scale(&self.header_cover);
        let (rw, rh) = cover_size(HEADER_COVER_W, scale);
        let url = bili_api::cover_url(cover, rw, rh);
        *self.header_cover_url.borrow_mut() = Some(url.clone());
        let this = Rc::downgrade(self);
        let guard = url.clone();
        self.cache.request_once(&url, move |texture| {
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.header_cover_url.borrow().as_deref() != Some(guard.as_str()) {
                return;
            }
            if let Some(texture) = texture {
                this.header_cover.set_texture(Some(texture));
            }
        });
    }

    fn window(&self) -> Option<gtk4::Window> {
        self.root.root().and_downcast::<gtk4::Window>()
    }

    fn prompt_edit(self: &Rc<Self>) {
        if self.writing.get() || !self.writable.get() || self.selection.borrow().is_active() {
            return;
        }
        let Some(info) = self.header_info.borrow().clone() else {
            return;
        };
        let this_save = Rc::downgrade(self);
        let this_del = Rc::downgrade(self);
        fav_dialogs::present_edit_folder_dialog(
            self.window().as_ref(),
            &info,
            move |title, intro, privacy| {
                if let Some(this) = this_save.upgrade() {
                    this.start_save(title, intro, privacy);
                }
            },
            move || {
                if let Some(this) = this_del.upgrade() {
                    this.prompt_delete_folder();
                }
            },
        );
    }

    fn start_save(self: &Rc<Self>, title: String, intro: String, privacy: i64) {
        if self.media_id <= 0
            || title.trim().is_empty()
            || self.writing.get()
            || !self.writable.get()
        {
            return;
        }
        if privacy != 0 && privacy != 1 {
            return;
        }
        let Some(cover) = self
            .header_info
            .borrow()
            .as_ref()
            .map(|info| info.cover.clone())
        else {
            return;
        };
        self.writing.set(true);
        self.sync_controls();
        let client = self.client.clone();
        let media_id = self.media_id;
        let this = Rc::downgrade(self);
        let title_for_req = title.clone();
        let intro_for_req = intro.clone();
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move {
                client
                    .fav_folder_edit(media_id, &title_for_req, &intro_for_req, &cover, privacy)
                    .await
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.writing.set(false);
            this.sync_controls();
            match result {
                Ok(Ok(())) => this.apply_edit(title, intro, privacy),
                Ok(Err(e)) => this.toast(&fav_error_message(&e)),
                Err(e) => {
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "fav folder edit join failed");
                }
            }
        });
    }

    fn apply_edit(&self, title: String, intro: String, privacy: i64) {
        let Some(mut info) = self.header_info.borrow().clone() else {
            return;
        };
        info.title = title.clone();
        info.intro = intro.clone();
        info.attr = attr_with_privacy(info.attr, privacy);
        self.update_header_text(&info);
        *self.header_info.borrow_mut() = Some(info);
        if let Some(cb) = self.handlers.borrow().on_folder_edited.clone() {
            cb(self.media_id, title, intro, privacy);
        }
    }

    fn prompt_delete_folder(self: &Rc<Self>) {
        if self.writing.get() {
            return;
        }
        let Some(info) = self.header_info.borrow().clone() else {
            return;
        };
        if info.is_default() || self.media_id <= 0 {
            return;
        }
        let this = Rc::downgrade(self);
        present_folder_delete_confirm(self.window().as_ref(), &info.title, move || {
            if let Some(this) = this.upgrade() {
                this.start_delete_folder();
            }
        });
    }

    fn start_delete_folder(self: &Rc<Self>) {
        if self.media_id <= 0 || self.writing.get() || !self.writable.get() {
            return;
        }
        if self
            .header_info
            .borrow()
            .as_ref()
            .is_some_and(FavFolderInfo::is_default)
        {
            return;
        }
        self.writing.set(true);
        self.sync_controls();
        let client = self.client.clone();
        let media_id = self.media_id;
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move { client.fav_folder_del(media_id).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(())) => {
                    let cb = this.handlers.borrow().on_folder_deleted.clone();
                    if let Some(cb) = cb {
                        cb(media_id);
                    } else {
                        tracing::error!("shell did not connect on_folder_deleted");
                        this.writing.set(false);
                        this.sync_controls();
                    }
                }
                Ok(Err(e)) => {
                    this.writing.set(false);
                    this.sync_controls();
                    this.toast(&fav_error_message(&e));
                }
                Err(e) => {
                    this.writing.set(false);
                    this.sync_controls();
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "fav folder del join failed");
                }
            }
        });
    }

    fn show_status_loading(&self) {
        self.retry_btn.set_visible(false);
        self.status.set_icon_name(None);
        self.status.set_title("加载中");
        self.status.set_description(None);
        self.status.set_child(Some(&self.status_spinner));
        if self.root.is_mapped() {
            self.status_spinner.start();
        } else {
            self.status_spinner.stop();
        }
        self.stack.set_visible_child_name("status");
    }

    fn show_status_failed(&self, message: &str) {
        self.status_spinner.stop();
        self.status.set_icon_name(Some(crate::icons::CLOUD_OFF));
        self.status.set_title("加载失败");
        self.status.set_description(Some(message));
        self.status.set_child(Some(&self.retry_btn));
        self.retry_btn.set_visible(true);
        self.stack.set_visible_child_name("status");
    }

    fn show_status_empty(&self) {
        self.status_spinner.stop();
        let title = if self.model.borrow().keyword().is_empty() {
            "这个收藏夹还没有内容"
        } else {
            "没有匹配的视频"
        };
        self.status.set_icon_name(Some(crate::icons::FOLDER));
        self.status.set_title(title);
        self.status.set_description(None);
        self.status.set_child(Some(&self.retry_btn));
        self.retry_btn.set_visible(true);
        self.stack.set_visible_child_name("status");
    }
}

struct BatchBar {
    wrap: gtk4::Box,
    cancel_btn: gtk4::Button,
    count_label: gtk4::Label,
    select_all_btn: gtk4::Button,
    copy_btn: gtk4::Button,
    move_btn: gtk4::Button,
    del_btn: gtk4::Button,
}

fn build_batch_bar() -> BatchBar {
    let cancel_btn = gtk4::Button::builder()
        .label("取消")
        .css_classes(["flat"])
        .build();
    let count_label = gtk4::Label::builder()
        .label("已选 0 项")
        .css_classes(["heading"])
        .build();
    let spacer = gtk4::Box::builder().hexpand(true).build();
    let select_all_btn = gtk4::Button::builder()
        .label("全选")
        .css_classes(["flat"])
        .build();
    let copy_btn = gtk4::Button::builder()
        .label("复制")
        .css_classes(["flat"])
        .sensitive(false)
        .build();
    let move_btn = gtk4::Button::builder()
        .label("移动")
        .css_classes(["flat"])
        .sensitive(false)
        .build();
    let del_label = gtk4::Label::builder()
        .label("删除")
        .css_classes([theme::DESTRUCTIVE_LABEL])
        .build();
    let del_btn = gtk4::Button::builder()
        .child(&del_label)
        .css_classes(["flat", theme::DESTRUCTIVE_ITEM])
        .sensitive(false)
        .build();

    let row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .build();
    row.append(&cancel_btn);
    row.append(&count_label);
    row.append(&spacer);
    row.append(&select_all_btn);
    row.append(&copy_btn);
    row.append(&move_btn);
    row.append(&del_btn);

    let clamp = adw::Clamp::builder()
        .maximum_size(HEADER_CLAMP_MAX)
        .tightening_threshold(HEADER_CLAMP_MAX)
        .child(&row)
        .build();
    let wrap = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .css_classes([theme::FAV_BATCH_BAR])
        .visible(false)
        .build();
    wrap.append(&clamp);

    BatchBar {
        wrap,
        cancel_btn,
        count_label,
        select_all_btn,
        copy_btn,
        move_btn,
        del_btn,
    }
}

struct FolderHeader {
    wrap: gtk4::Box,
    cover: CoverPicture,
    title: gtk4::Label,
    creator: Rc<CreatorButton>,
    intro: gtk4::Label,
    meta: gtk4::Label,
    order: gtk4::DropDown,
    spacer: gtk4::Box,
    play_all: gtk4::Button,
    /// `[order] [spacer] [subscribe] [play_all]`.
    controls: gtk4::Box,
}

fn build_folder_header() -> FolderHeader {
    let cover = CoverPicture::new();
    cover.set_fixed_size(HEADER_COVER_W, HEADER_COVER_H);
    cover.set_radius(10.0);
    cover.set_hexpand(false);
    cover.set_vexpand(false);
    cover.set_valign(gtk4::Align::Start);
    cover.add_css_class("bilinux-cover");

    let title = gtk4::Label::builder()
        .wrap(true)
        .lines(2)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .xalign(0.0)
        .hexpand(true)
        .css_classes([theme::FAV_HEADER_TITLE])
        .build();
    let creator = CreatorButton::new();
    let intro = gtk4::Label::builder()
        .wrap(true)
        .lines(2)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["caption", "dim-label"])
        .visible(false)
        .build();
    let meta = gtk4::Label::builder()
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .xalign(0.0)
        .single_line_mode(true)
        .hexpand(true)
        .css_classes(["caption", "dim-label"])
        .build();

    let lines = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(6)
        .valign(gtk4::Align::Start)
        .hexpand(true)
        .build();
    let labels: Vec<&str> = FavOrder::ALL.iter().map(|o| o.label()).collect();
    let order = gtk4::DropDown::from_strings(&labels);
    order.set_tooltip_text(Some("排序"));
    order.set_halign(gtk4::Align::Start);
    style_dropdown(&order);
    let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let controls = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .margin_top(12)
        .build();
    controls.append(&order);
    controls.append(&spacer);
    let play_all = gtk4::Button::builder()
        .label("播放全部")
        .css_classes(["pill", "suggested-action"])
        .valign(gtk4::Align::Center)
        .build();
    controls.append(&play_all);

    lines.append(&title);
    lines.append(creator.widget());
    lines.append(&intro);
    lines.append(&meta);
    lines.append(&controls);

    let row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(16)
        .margin_top(16)
        .margin_bottom(12)
        .margin_start(16)
        .margin_end(16)
        .build();
    row.append(&cover);
    row.append(&lines);

    let clamp = adw::Clamp::builder()
        .maximum_size(HEADER_CLAMP_MAX)
        .tightening_threshold(HEADER_CLAMP_MAX)
        .child(&row)
        .build();

    let wrap = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .visible(false)
        .build();
    wrap.append(&clamp);
    wrap.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

    FolderHeader {
        wrap,
        cover,
        title,
        creator,
        intro,
        meta,
        order,
        spacer,
        play_all,
        controls,
    }
}

fn later_info_replaces_header(filled: bool, current_title: &str, new_title: &str) -> bool {
    if !filled {
        return true;
    }
    current_title.is_empty() && !new_title.is_empty()
}

fn is_own(upper_mid: i64, own_mid: i64) -> bool {
    own_mid > 0 && upper_mid > 0 && upper_mid == own_mid
}

/// The subscribe button is for a folder whose owner is known and is not
/// the logged-in user (never for one's own folder or when logged out).
fn shows_subscribe(upper_mid: i64, own_mid: i64) -> bool {
    own_mid > 0 && upper_mid > 0 && upper_mid != own_mid
}

fn attr_with_privacy(attr: i64, privacy: i64) -> i64 {
    (attr & !1) | privacy
}

async fn collect_fav(
    client: &Client,
    media_id: i64,
    keyword: &str,
    order: FavOrder,
) -> bili_api::Result<Vec<FavResourceItem>> {
    let mut model = FavModel::new();
    model.set_keyword(keyword);
    model.set_order(order);
    let mut out = Vec::new();
    let mut queueable = 0usize;
    while let Some(ticket) = model.begin_load() {
        let page = client
            .fav_resources(media_id, ticket.page, model.keyword(), order)
            .await?;
        let Some(fresh) = model.loaded(ticket, page) else {
            break;
        };
        queueable += fresh
            .iter()
            .filter(|item| play_queue::fav_queueable(item))
            .count();
        out.extend(fresh);
        if queueable > QUEUE_MAX {
            break;
        }
    }
    Ok(out)
}

fn fav_error_message(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::CsrfInvalid { .. } => "登录已过期，请重新登录".to_owned(),
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        bili_api::Error::NotLoggedIn => "请先登录".to_owned(),
        e => e.to_string(),
    }
}

/// Standalone navigation page wrapping [`FavContentView`] (used for
/// someone else's folder opened from a dynamic card or external link).
pub struct FavPage {
    nav_page: adw::NavigationPage,
    content: Rc<FavContentView>,
}

impl FavPage {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        media_id: i64,
        title: &str,
        own_mid: i64,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        let content =
            FavContentView::new(client, cache, toasts, media_id, title, own_mid, tab_open);
        Self::wrap(content)
    }

    #[cfg(test)]
    pub(crate) fn new_offline(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        media_id: i64,
        title: &str,
        own_mid: i64,
    ) -> Rc<Self> {
        let content = FavContentView::new_offline(client, cache, toasts, media_id, title, own_mid);
        Self::wrap(content)
    }

    fn wrap(content: Rc<FavContentView>) -> Rc<Self> {
        let header = crate::widgets::page_chrome::header_bar();
        let heading = content.title();
        let title_label = gtk4::Label::new(Some(&heading));
        header.set_title_widget(Some(&title_label));
        header.pack_end(content.more_btn());
        header.pack_end(content.search_btn());
        header.pack_end(content.view_toggle_btn());

        let toolbar =
            crate::widgets::page_chrome::page_toolbar(&header, &[], content.widget().upcast_ref());
        let nav_page = adw::NavigationPage::with_tag(&toolbar, &heading, "fav");
        content.search_bar().set_key_capture_widget(Some(&nav_page));
        nav_page.insert_action_group("fav", Some(content.action_group()));

        {
            let title_weak = title_label.downgrade();
            let page_weak = nav_page.downgrade();
            content.connect_title_changed(Rc::new(move |text| {
                if let Some(lbl) = title_weak.upgrade() {
                    lbl.set_label(text);
                }
                if let Some(page) = page_weak.upgrade() {
                    page.set_title(text);
                }
            }));
        }
        {
            let content_weak = Rc::downgrade(&content);
            let key_ctrl = gtk4::EventControllerKey::new();
            key_ctrl.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape
                    && let Some(content) = content_weak.upgrade()
                    && content.handle_escape()
                {
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
            nav_page.add_controller(key_ctrl);
        }

        Rc::new(Self { nav_page, content })
    }

    pub fn refresh(&self) {
        self.content.refresh();
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    pub fn teardown(&self) {
        self.content.teardown();
    }

    pub fn connect_prepared(&self, f: Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>) {
        self.content.connect_prepared(f);
    }

    pub fn connect_open_space(&self, f: Rc<dyn Fn(i64, String)>) {
        self.content.connect_open_space(f);
    }

    pub fn connect_folder_deleted(&self, f: Rc<dyn Fn(i64)>) {
        self.content.connect_folder_deleted(f);
    }

    pub fn connect_subscription_changed(&self, f: OnSubscriptionChanged) {
        self.content.connect_subscription_changed(f);
    }
}

fn sync_view_toggle_button(btn: &gtk4::Button, mode: FavViewMode) {
    match mode {
        FavViewMode::Grid => {
            btn.set_icon_name(crate::icons::PLAYLIST);
            btn.set_tooltip_text(Some("切换为列表视图"));
        }
        FavViewMode::List => {
            btn.set_icon_name(crate::icons::GRID);
            btn.set_tooltip_text(Some("切换为网格视图"));
        }
    }
}

fn build_fav_grid(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    handlers: &Rc<RefCell<Handlers>>,
    writable: &Rc<Cell<bool>>,
    selecting: &Rc<Cell<bool>>,
    tab_open: Option<TabOpenHooks>,
) -> gtk4::GridView {
    let selection = gtk4::NoSelection::new(Some(items.clone()));
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup({
        let handlers = Rc::clone(handlers);
        move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let card = FavGridCard::new();
            if let Some(hooks) = &tab_open {
                card.set_tab_open(hooks.clone());
            }
            let item_weak = list_item.downgrade();
            let handlers = Rc::clone(&handlers);
            card.connect_remove_clicked(move |_| {
                if let Some(list_item) = item_weak.upgrade()
                    && let Some(obj) = list_item.item().and_downcast::<FavObject>()
                    && let Some(on_remove) = handlers.borrow().on_remove.clone()
                {
                    on_remove(&obj);
                }
            });
            list_item.set_child(Some(&card));
        }
    });
    {
        let cache = Rc::clone(cache);
        let writable = Rc::clone(writable);
        let selecting = Rc::clone(selecting);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let Some(card) = list_item.child().and_downcast::<FavGridCard>() else {
                return;
            };
            let Some(fav_object) = list_item.item().and_downcast::<FavObject>() else {
                return;
            };
            let (now, utc_offset) = local_now();
            card.bind(
                &fav_object,
                &cache,
                writable.get(),
                selecting.get(),
                now,
                utc_offset,
            );
        });
    }
    factory.connect_unbind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        if let Some(card) = list_item.child().and_downcast::<FavGridCard>() {
            card.unbind();
        }
    });
    let grid_view = gtk4::GridView::new(Some(selection), Some(factory));
    grid_view.set_single_click_activate(true);
    grid_view.set_min_columns(1);
    grid_view.set_max_columns(6);
    grid_view.set_hexpand(true);
    grid_view.set_vexpand(true);
    grid_view.set_margin_start(GRID_MARGIN);
    grid_view.set_margin_end(GRID_MARGIN);
    grid_view.set_margin_top(12);
    grid_view.set_margin_bottom(24);
    grid_view.add_css_class("bilinux-feed-grid");
    crate::tab_open::install_grid_menu_keys::<FavGridCard>(&grid_view, |card| {
        card.popup_context_menu(None);
    });
    grid_view
}

fn build_fav_list(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    handlers: &Rc<RefCell<Handlers>>,
    writable: &Rc<Cell<bool>>,
    selecting: &Rc<Cell<bool>>,
    tab_open: Option<TabOpenHooks>,
) -> gtk4::ListView {
    let has_tab_open = tab_open.is_some();
    let selection = gtk4::NoSelection::new(Some(items.clone()));
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup({
        let handlers = Rc::clone(handlers);
        move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let row = LibraryRow::new();
            if let Some(hooks) = &tab_open {
                row.set_tab_open(hooks.clone());
            }
            let item_weak = list_item.downgrade();
            let handlers = Rc::clone(&handlers);
            row.connect_action_clicked(move |_| {
                if let Some(list_item) = item_weak.upgrade()
                    && let Some(obj) = list_item.item().and_downcast::<FavObject>()
                    && let Some(on_remove) = handlers.borrow().on_remove.clone()
                {
                    on_remove(&obj);
                }
            });
            list_item.set_child(Some(&row));
        }
    });
    {
        let cache = Rc::clone(cache);
        let writable = Rc::clone(writable);
        let selecting = Rc::clone(selecting);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let Some(row) = list_item.child().and_downcast::<LibraryRow>() else {
                return;
            };
            let Some(fav_object) = list_item.item().and_downcast::<FavObject>() else {
                return;
            };
            let (now, utc_offset) = local_now();
            bind_fav_row(
                &row,
                &fav_object,
                &cache,
                writable.get(),
                selecting.get(),
                now,
                utc_offset,
            );
            row.set_bound_tab(crate::tab_open::spec_from_fav_item(fav_object.item()));
            row.set_tab_disabled(selecting.get());
        });
    }
    factory.connect_unbind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        if let Some(row) = list_item.child().and_downcast::<LibraryRow>() {
            row.unbind();
        }
    });
    let list_view = gtk4::ListView::new(Some(selection), Some(factory));
    list_view.set_single_click_activate(true);
    list_view.set_hexpand(true);
    list_view.set_vexpand(true);
    list_view.add_css_class(theme::LIBRARY_LIST);
    if has_tab_open {
        crate::tab_open::install_list_menu_keys::<LibraryRow>(&list_view, |row| {
            row.popup_tab_menu(None);
        });
    }
    list_view
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(aid: i64) -> FavResourceItem {
        FavResourceItem {
            title: aid.to_string(),
            cover: String::new(),
            input: if aid > 0 {
                format!("av{aid}")
            } else {
                String::new()
            },
            aid,
            resource_type: if aid > 0 { 2 } else { 0 },
            invalid: false,
            duration: 0,
            upper_name: String::new(),
            play_count: 0,
            fav_time: 0,
        }
    }

    fn page(count: i64, aids: &[i64]) -> FavResourcePage {
        page_more(count, aids, false)
    }

    fn page_more(count: i64, aids: &[i64], has_more: bool) -> FavResourcePage {
        FavResourcePage {
            items: aids.iter().copied().map(item).collect(),
            count,
            info: None,
            has_more,
        }
    }

    #[test]
    fn subscribe_shows_only_on_someone_elses_known_folder() {
        assert!(shows_subscribe(42, 7));
        assert!(!shows_subscribe(42, 42), "own folder");
        assert!(!shows_subscribe(42, 0), "logged out");
        assert!(!shows_subscribe(0, 7), "owner unknown");
        assert!(!shows_subscribe(-1, 7));
    }

    #[test]
    fn is_own_matches_only_known_equal_mids() {
        assert!(is_own(42, 42));
        assert!(!is_own(42, 7), "someone else's folder");
        assert!(!is_own(42, 0), "own mid unknown is read-only");
        assert!(!is_own(0, 0), "both unknown is read-only");
        assert!(!is_own(0, 42), "owner unknown is read-only");
        assert!(!is_own(-1, -1));
    }

    #[test]
    fn fav_selection_state_machine() {
        let mut sel = FavSelection::default();
        assert!(!sel.is_active());
        assert_eq!(sel.toggle(10, 2), None, "inactive cannot toggle");

        assert!(sel.enter());
        assert!(!sel.enter(), "enter is idempotent");
        assert_eq!(sel.toggle(0, 2), None, "aid<=0 rejected");
        assert_eq!(sel.toggle(10, 0), None, "resource_type<=0 rejected");
        assert_eq!(sel.toggle(10, 2), Some(true));
        assert_eq!(sel.count(), 1);
        assert!(sel.contains(10, 2));

        // Select-all only tracks valid keys and detects full selection.
        let loaded = [(10, 2), (20, 2), (0, 2), (30, 0)];
        assert!(!sel.all_selected(loaded));
        sel.select_all(loaded);
        assert_eq!(sel.count(), 2);
        assert!(sel.all_selected(loaded));
        assert!(!sel.all_selected([(0, 2), (30, 0)]));

        // Cross-page retention when a new page appends.
        let loaded_p2 = [(10, 2), (20, 2), (40, 21)];
        assert!(!sel.all_selected(loaded_p2));
        assert_eq!(sel.toggle(40, 21), Some(true));
        assert_eq!(
            sel.keys_in_order(loaded_p2),
            vec![
                FavResourceKey {
                    id: 10,
                    resource_type: 2
                },
                FavResourceKey {
                    id: 20,
                    resource_type: 2
                },
                FavResourceKey {
                    id: 40,
                    resource_type: 21
                },
            ]
        );

        sel.remove_keys(&[FavResourceKey {
            id: 10,
            resource_type: 2,
        }]);
        assert_eq!(sel.count(), 2);
        assert!(!sel.contains(10, 2));

        assert!(sel.exit());
        assert!(!sel.is_active());
        assert_eq!(sel.count(), 0);
    }

    #[test]
    fn begin_load_pages_and_blocks_in_flight() {
        let mut m = FavModel::new();
        let t1 = m.begin_load().expect("idle");
        assert_eq!(t1.page, 1);
        assert!(m.begin_load().is_none(), "second begin must merge");
        m.loaded(t1, page(41, &[1])).expect("fresh generation");
        let t2 = m.begin_load().expect("idle");
        assert_eq!(t2.page, 2);
    }

    #[test]
    fn loaded_dedups_aids_across_pages() {
        let mut m = FavModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(41, &[1, 2, 1])).expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.aid).collect::<Vec<_>>(), [1, 2]);
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(41, &[2, 3])).expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.aid).collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn zero_aid_rows_are_kept() {
        let mut m = FavModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(2, &[0, 0])).expect("fresh");
        assert_eq!(fresh.len(), 2, "aid 0 is not a dedup key");
    }

    #[test]
    fn total_ends_the_list_and_blocks_requests_past_it() {
        let mut m = FavModel::new();
        for p in 1..=2 {
            let t = m.begin_load().expect("page exists");
            assert_eq!(t.page, p);
            m.loaded(t, page(41, &[i64::from(p)])).expect("fresh");
            assert!(!m.end(), "page {p} is not the last");
            assert!(m.can_autofill());
        }
        let t = m.begin_load().expect("page 3 exists");
        assert_eq!(t.page, 3);
        m.loaded(t, page(41, &[3])).expect("fresh");
        assert!(m.end(), "3*20 >= 41: last page reached");
        assert!(!m.can_autofill());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn zero_total_ends_after_first_page() {
        let mut m = FavModel::new();
        let t = m.begin_load().expect("first page always loads");
        let fresh = m.loaded(t, page(0, &[])).expect("fresh");
        assert!(fresh.is_empty());
        assert!(m.end());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn exact_multiple_total_ends_on_last_page() {
        let mut m = FavModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(40, &[1])).expect("fresh");
        assert!(!m.end());
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(40, &[2])).expect("fresh");
        assert!(m.end());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn empty_page_ends_even_if_total_says_more() {
        let mut m = FavModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(100, &[])).expect("fresh");
        assert!(m.end());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn three_duplicate_batches_end() {
        let mut m = FavModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(i64::MAX, &[1])).expect("fresh");
        for i in 2..=3 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, page(i64::MAX, &[1])).expect("fresh");
            assert!(m.can_autofill(), "chain continues before three empties {i}");
        }
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(i64::MAX, &[1])).expect("fresh");
        assert!(m.end());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn failed_allows_retry_of_same_page() {
        let mut m = FavModel::new();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        let t = m.begin_load().expect("idle after failure");
        assert_eq!(t.page, 1);
        m.loaded(t, page(20, &[1])).expect("fresh");
    }

    #[test]
    fn restart_after_empty_loads_page_one() {
        let mut m = FavModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(0, &[])).expect("fresh");
        assert!(m.end());
        assert!(m.begin_load().is_none());
        m.restart();
        let t = m.begin_load().expect("retry after empty");
        assert_eq!(t.page, 1);
        assert!(!m.end());
    }

    #[test]
    fn restart_drops_stale_in_flight_answer() {
        let mut m = FavModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(40, &[1])).expect("fresh");
        let stale = m.begin_load().expect("idle");
        m.restart();
        assert!(m.loaded(stale, page(40, &[99])).is_none());
        assert!(!m.failed(stale));
        let t = m.begin_load().expect("idle after restart");
        assert_eq!(t.page, 1);
        let again = m.loaded(t, page(40, &[1])).expect("fresh");
        assert_eq!(again.len(), 1);
    }

    #[test]
    fn autofill_blocked_while_loading() {
        let mut m = FavModel::new();
        let t = m.begin_load().expect("idle");
        assert!(!m.can_autofill());
        m.loaded(t, page(40, &[1])).expect("fresh");
        assert!(m.can_autofill());
    }

    #[test]
    fn search_has_more_false_ends_despite_huge_count() {
        let mut m = FavModel::new();
        m.set_keyword("稿件");
        let t = m.begin_load().expect("idle");
        m.loaded(t, page_more(500, &[1], false)).expect("fresh");
        assert!(m.end());
        assert!(!m.can_autofill());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn search_ignores_count_prestop_while_has_more() {
        let mut m = FavModel::new();
        m.set_keyword("稿件");
        let t = m.begin_load().expect("idle");
        m.loaded(t, page_more(20, &[1], true)).expect("fresh");
        assert!(!m.end());
        assert!(m.can_autofill());
        let t = m.begin_load().expect("search continues");
        assert_eq!(t.page, 2);
    }

    #[test]
    fn clearing_keyword_restores_count_prestop() {
        let mut m = FavModel::new();
        m.set_keyword("稿件");
        let t = m.begin_load().expect("idle");
        m.loaded(t, page_more(500, &[1], true)).expect("fresh");
        assert!(!m.end());
        m.set_keyword("");
        m.restart();
        assert!(m.keyword().is_empty());
        let t = m.begin_load().expect("idle after clear");
        assert_eq!(t.page, 1);
        m.loaded(t, page(20, &[1])).expect("fresh");
        assert!(m.end());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn restart_keeps_keyword() {
        let mut m = FavModel::new();
        m.set_keyword("  稿件  ");
        assert_eq!(m.keyword(), "稿件");
        m.restart();
        assert_eq!(m.keyword(), "稿件");
    }

    #[test]
    fn order_change_restarts_and_keeps_keyword() {
        let mut m = FavModel::new();
        assert_eq!(m.order(), FavOrder::Mtime);
        m.set_keyword("稿件");
        let stale = m.begin_load().expect("idle");
        m.set_order(FavOrder::View);
        m.restart();
        assert_eq!(m.order(), FavOrder::View);
        assert_eq!(m.keyword(), "稿件");
        assert!(m.loaded(stale, page(40, &[1])).is_none());
        let t = m.begin_load().expect("idle after restart");
        assert_eq!(t.page, 1);
    }

    #[test]
    fn later_info_fills_empty_title_but_does_not_clobber() {
        assert!(later_info_replaces_header(false, "", "新夹"));
        assert!(later_info_replaces_header(false, "旧", "新"));
        assert!(later_info_replaces_header(true, "", "新夹"));
        assert!(!later_info_replaces_header(true, "已填", "分页"));
        assert!(!later_info_replaces_header(true, "已填", ""));
        assert!(!later_info_replaces_header(true, "", ""));
    }

    #[test]
    fn attr_with_privacy_only_touches_bit_zero() {
        assert_eq!(attr_with_privacy(2, 1), 3);
        assert_eq!(attr_with_privacy(3, 0), 2);
        assert_eq!(attr_with_privacy(0, 1), 1);
        assert_eq!(attr_with_privacy(1, 0), 0);
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn fav_page_widget_checks() {
        if crate::pages::settings::tests::isolate_widget_test(
            "pages::fav::tests::fav_page_widget_checks",
        ) {
            return;
        }
        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();
        crate::pages::home::install_css();

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());

        // Start in List mode for the existing LibraryRow checks.
        AppearanceState::get().set_fav_view_mode(FavViewMode::List);

        // 1. Virtualization containers: ScrolledWindow > ClampScrollable > ListView
        //    and ScrolledWindow > GridView.
        let fav_page = FavPage::new_offline(
            client.clone(),
            Rc::clone(&cache),
            adw::ToastOverlay::new(),
            77,
            "默认收藏夹",
            42,
        );
        let page = &fav_page.content;
        let generation = page.model.borrow().generation();
        page.writing.set(true);
        page.refresh();
        assert_eq!(page.model.borrow().generation(), generation);
        page.writing.set(false);
        page.selection.borrow_mut().enter();
        fav_page.refresh();
        assert_eq!(page.model.borrow().generation(), generation);
        page.selection.borrow_mut().exit();
        let clamp = page.list_view.parent().expect("clamp parent");
        assert!(
            clamp.is::<adw::ClampScrollable>(),
            "ListView must live inside adw::ClampScrollable for virtualization"
        );
        let scrolled = clamp.parent().expect("scrolled parent");
        assert!(
            scrolled.is::<gtk4::ScrolledWindow>(),
            "ClampScrollable must be a direct child of ScrolledWindow"
        );
        let grid_scrolled = page.grid_view.parent().expect("grid scrolled parent");
        assert!(
            grid_scrolled.is::<gtk4::ScrolledWindow>(),
            "GridView must be a direct child of ScrolledWindow"
        );

        // 2. Read-only before info and for another user's folder.
        assert!(!page.more_btn.is_visible());
        assert!(!page.batch_bar.is_visible());
        let other_info = FavFolderInfo {
            id: 77,
            title: "他人夹".into(),
            intro: String::new(),
            cover: String::new(),
            media_count: 2,
            attr: 2,
            upper_mid: 999,
            upper_name: "别人".into(),
            upper_face: String::new(),
            subscribed: false,
        };
        assert!(!page.subscribe.widget().is_visible(), "hidden before info");
        page.apply_info(Some(other_info.clone()));
        assert!(
            !page.more_btn.is_visible(),
            "other's folder stays read-only"
        );
        // Someone else's folder: 「订阅」 right before 「播放全部」.
        assert!(page.order_drop.has_css_class(theme::FILTER_DROP));
        assert!(page.play_all_btn.has_css_class("pill"));
        assert!(page.play_all_btn.has_css_class("suggested-action"));
        let sub_btn = page.subscribe.widget();
        assert!(sub_btn.is_visible());
        assert!(sub_btn.has_css_class("pill"));
        assert_eq!(page.subscribe.label_text().as_str(), "订阅");
        assert!(!page.subscribe.has_check_icon());
        assert!(sub_btn.is_sensitive());
        assert_eq!(
            sub_btn.next_sibling().as_ref(),
            Some(page.play_all_btn.upcast_ref::<gtk4::Widget>())
        );
        assert!(!sub_btn.has_css_class("destructive-action"));
        // A later info (next page, search) does not change it.
        page.header_filled.set(false);
        page.apply_info(Some(FavFolderInfo {
            subscribed: true,
            ..other_info.clone()
        }));
        assert_eq!(page.subscribe.label_text().as_str(), "订阅");
        // Already subscribed, own folder, logged out.
        for (own_mid, upper_mid, subscribed, shown) in [
            (42, 999, true, Some("已订阅")),
            (42, 42, false, None),
            (0, 999, true, None),
            (42, 0, false, None),
        ] {
            let other = FavContentView::new_offline(
                client.clone(),
                Rc::clone(&cache),
                adw::ToastOverlay::new(),
                78,
                "夹",
                own_mid,
            );
            other.apply_info(Some(FavFolderInfo {
                upper_mid,
                subscribed,
                ..other_info.clone()
            }));
            let btn = other.subscribe.widget();
            assert_eq!(
                btn.is_visible()
                    .then(|| other.subscribe.label_text().to_string()),
                shown.map(str::to_owned),
                "own_mid {own_mid}, upper_mid {upper_mid}"
            );
            if subscribed && shown.is_some() {
                assert!(other.subscribe.has_check_icon());
            }
        }

        // 3. Own folder enables menu & batch mode; invalid & selected states bind cleanly.
        let own_info = FavFolderInfo {
            id: 77,
            title: "我的夹".into(),
            intro: "简介".into(),
            cover: String::new(),
            media_count: 2,
            attr: 2,
            upper_mid: 42,
            upper_name: "自己".into(),
            upper_face: String::new(),
            subscribed: false,
        };
        page.header_filled.set(false);
        page.apply_info(Some(own_info.clone()));
        assert!(page.more_btn.is_visible());

        let row = LibraryRow::new();
        let valid_obj = FavObject::new(FavResourceItem {
            title: "测试视频".into(),
            cover: String::new(),
            input: "BV1xx411c7mD".into(),
            aid: 101,
            resource_type: 2,
            invalid: false,
            duration: 95,
            upper_name: "UP主".into(),
            play_count: 5000,
            fav_time: 1_700_000_000,
        });
        bind_fav_row(
            &row,
            &valid_obj,
            &cache,
            true,
            false,
            1_700_100_000,
            8 * 3600,
        );
        let (check, title_lbl, action_btn) = row.test_parts();
        assert!(!check.is_visible());
        assert!(action_btn.is_visible());
        assert!(action_btn.is_sensitive());
        assert_eq!(title_lbl.label(), "测试视频");

        valid_obj.set_selected(true);
        bind_fav_row(
            &row,
            &valid_obj,
            &cache,
            true,
            true,
            1_700_100_000,
            8 * 3600,
        );
        assert!(check.is_visible());
        assert!(check.is_active());
        assert!(!action_btn.is_visible());
        assert!(row.has_css_class(theme::LIBRARY_ROW_SELECTED));

        let invalid_obj = FavObject::new(FavResourceItem {
            title: "原标题".into(),
            cover: String::new(),
            input: String::new(),
            aid: 102,
            resource_type: 2,
            invalid: true,
            duration: 0,
            upper_name: "UP主".into(),
            play_count: 0,
            fav_time: 1_700_000_000,
        });
        bind_fav_row(
            &row,
            &invalid_obj,
            &cache,
            false,
            false,
            1_700_100_000,
            8 * 3600,
        );
        assert!(!action_btn.is_visible());
        assert!(row.has_css_class(theme::LIBRARY_ROW_INVALID));
        assert_eq!(title_lbl.label(), "已失效视频");
        row.unbind();
        assert!(!row.has_css_class(theme::LIBRARY_ROW_INVALID));
        assert!(!row.has_css_class(theme::LIBRARY_ROW_SELECTED));

        // 4. Trailing action button click inside ListView must NOT trigger ListView::activate.
        let win = gtk4::Window::builder()
            .default_width(960)
            .default_height(600)
            .child(fav_page.nav_page())
            .build();
        let t1 = page.model.borrow_mut().begin_load().expect("t1");
        page.on_loaded(
            t1,
            FavResourcePage {
                items: vec![valid_obj.item().clone()],
                count: 1,
                info: Some(own_info.clone()),
                has_more: false,
            },
        );
        let before = page.header_info.borrow().as_ref().unwrap().media_count;
        page.start_remove(&page.items.item(0).and_downcast::<FavObject>().unwrap());
        assert_eq!(page.items.n_items(), 0);
        assert_eq!(
            page.header_info.borrow().as_ref().unwrap().media_count,
            before - 1
        );
        let undo = crate::toasts::undo_toast_for_test(&page.toasts);
        undo.emit_by_name::<()>("button-clicked", &[]);
        undo.dismiss();
        assert_eq!(page.items.n_items(), 1);
        assert!(page.pending_removes.borrow().is_empty());
        assert_eq!(
            page.header_info.borrow().as_ref().unwrap().media_count,
            before
        );
        let removed_count = Rc::new(Cell::new(0u32));
        let activated_count = Rc::new(Cell::new(0u32));
        {
            let removed_count = Rc::clone(&removed_count);
            page.handlers.borrow_mut().on_remove = Some(Rc::new(move |_| {
                removed_count.set(removed_count.get() + 1);
            }));
        }
        {
            let activated_count = Rc::clone(&activated_count);
            page.list_view.connect_activate(move |_, _| {
                activated_count.set(activated_count.get() + 1);
            });
        }
        win.present();
        let ctx = glib::MainContext::default();
        for _ in 0..10 {
            ctx.iteration(false);
        }
        fn find_action_btn(w: &gtk4::Widget) -> Option<gtk4::Button> {
            if let Some(btn) = w.downcast_ref::<gtk4::Button>()
                && btn.has_css_class(theme::LIBRARY_ACTION)
            {
                return Some(btn.clone());
            }
            let mut child = w.first_child();
            while let Some(node) = child {
                if let Some(found) = find_action_btn(&node) {
                    return Some(found);
                }
                child = node.next_sibling();
            }
            None
        }
        let btn = find_action_btn(page.list_view.upcast_ref()).expect("bound action button");
        assert_eq!(
            btn.icon_name().as_deref(),
            Some(crate::icons::STAR_FILL),
            "fav row trailing action uses icons::STAR_FILL"
        );
        btn.emit_clicked();
        for _ in 0..5 {
            ctx.iteration(false);
        }
        assert_eq!(removed_count.get(), 1, "trailing button fired remove");
        assert_eq!(
            activated_count.get(),
            0,
            "trailing button must not activate ListView row"
        );

        // ToggleButton search sync & teardown.
        page.search_btn.set_active(true);
        for _ in 0..20 {
            ctx.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(page.search_bar.is_search_mode());
        assert_eq!(page.search_entry.width(), 506);
        page.search_bar.set_search_mode(false);
        for _ in 0..10 {
            ctx.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!page.search_btn.is_active());
        page.show_status_loading();
        assert!(page.status_spinner.is_spinning());
        page.teardown();
        assert!(!page.status_spinner.is_spinning());

        // 5. Batch mode toggling via page API + Esc.
        page.enter_batch();
        assert!(page.batch_bar.is_visible());
        assert!(!page.order_drop.is_sensitive());
        page.exit_batch();
        assert!(!page.batch_bar.is_visible());
        assert!(page.order_drop.is_sensitive());

        // 6. Boxed-list edit dialog & target picker dialog construct cleanly.
        let edit_dlg =
            fav_dialogs::present_edit_folder_dialog(Some(&win), &own_info, |_, _, _| {}, || {});
        let target_dlg = fav_dialogs::present_target_folder_dialog(
            Some(&win),
            client.clone(),
            77,
            3,
            true,
            |_| {},
        );
        assert_eq!(target_dlg.body(), "已选择 3 个内容");
        assert_eq!(target_dlg.default_response().as_deref(), Some("cancel"));
        for _ in 0..5 {
            ctx.iteration(false);
        }
        edit_dlg.close();
        target_dlg.close();
        win.close();

        // 7. Live ListView rebind checks for all 4 splice sites.
        fav_rebind_widget_checks(client.clone(), Rc::clone(&cache));

        // 8. Grid mode (`FavGridCard`), view toggle persistence, and zero-cycle drop.
        fav_grid_widget_checks(client, cache);
        AppearanceState::get().set_fav_view_mode(FavViewMode::Grid);
    }

    fn collect_grid_cards(w: &gtk4::Widget, out: &mut Vec<FavGridCard>) {
        if let Some(card) = w.downcast_ref::<FavGridCard>() {
            out.push(card.clone());
            return;
        }
        let mut child = w.first_child();
        while let Some(node) = child {
            collect_grid_cards(&node, out);
            child = node.next_sibling();
        }
    }

    fn fav_grid_widget_checks(client: Client, cache: Rc<CoverCache>) {
        let ctx = glib::MainContext::default();
        let pump = || {
            for _ in 0..20 {
                ctx.iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        AppearanceState::get().set_fav_view_mode(FavViewMode::Grid);
        let fav_page = FavPage::new_offline(
            client.clone(),
            Rc::clone(&cache),
            adw::ToastOverlay::new(),
            77,
            "网格夹",
            42,
        );
        let weak_content = Rc::downgrade(&fav_page.content);
        let page = &fav_page.content;
        assert_eq!(
            page.view_toggle_btn.icon_name().as_deref(),
            Some(crate::icons::PLAYLIST)
        );

        let win = gtk4::Window::builder()
            .default_width(1280)
            .default_height(720)
            .child(fav_page.nav_page())
            .build();
        let t1 = page.model.borrow_mut().begin_load().expect("t1");
        page.on_loaded(
            t1,
            FavResourcePage {
                items: vec![
                    FavResourceItem {
                        title: "有效视频".into(),
                        cover: String::new(),
                        input: "BV1xx411c7mD".into(),
                        aid: 201,
                        resource_type: 2,
                        invalid: false,
                        duration: 95,
                        upper_name: "UP1".into(),
                        play_count: 1000,
                        fav_time: 1_700_000_000,
                    },
                    FavResourceItem {
                        title: "失效原标题".into(),
                        cover: String::new(),
                        input: String::new(),
                        aid: 202,
                        resource_type: 2,
                        invalid: true,
                        duration: 0,
                        upper_name: "UP2".into(),
                        play_count: 0,
                        fav_time: 1_700_000_000,
                    },
                ],
                count: 2,
                info: Some(FavFolderInfo {
                    id: 77,
                    title: "网格夹".into(),
                    intro: String::new(),
                    cover: String::new(),
                    media_count: 2,
                    attr: 2,
                    upper_mid: 42,
                    upper_name: "自己".into(),
                    upper_face: String::new(),
                    subscribed: false,
                }),
                has_more: false,
            },
        );
        win.present();
        pump();
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("grid"));

        let cards = || {
            let mut out = Vec::new();
            collect_grid_cards(page.grid_view.upcast_ref(), &mut out);
            assert_eq!(out.len(), 2, "expected 2 bound FavGridCard widgets");
            out
        };
        {
            let cs = cards();
            let (check0, title0, rm0, surf0) = cs[0].test_parts();
            let (_, title1, rm1, _) = cs[1].test_parts();
            assert!(!check0.is_visible());
            assert!(rm0.is_visible() && rm0.is_sensitive());
            assert_eq!(title0.label(), "有效视频");
            assert!(surf0.has_css_class(theme::MEDIA_CARD));
            assert_eq!(title1.label(), "已失效视频");
            assert!(rm1.is_visible());
        }

        // Remove button emits remove without triggering GridView::activate.
        let removed = Rc::new(Cell::new(0u32));
        let activated = Rc::new(Cell::new(0u32));
        {
            let removed = Rc::clone(&removed);
            page.handlers.borrow_mut().on_remove = Some(Rc::new(move |_| {
                removed.set(removed.get() + 1);
            }));
        }
        {
            let activated = Rc::clone(&activated);
            page.grid_view.connect_activate(move |_, _| {
                activated.set(activated.get() + 1);
            });
        }
        {
            let (_, _, rm0, _) = cards()[0].test_parts();
            rm0.emit_clicked();
        }
        pump();
        assert_eq!(removed.get(), 1);
        assert_eq!(
            activated.get(),
            0,
            "remove button must not activate grid item"
        );

        // Context menu opens on valid card (has remove action).
        assert!(cards()[0].popup_context_menu(Some((20.0, 20.0))));
        pump();
        cards()[0].unbind();
        pump();

        // Rebind fresh after unbind test & verify batch mode checkboxes + selection outline.
        page.enter_batch();
        pump();
        {
            let cs = cards();
            let (c0, _, rm0, surf0) = cs[0].test_parts();
            assert!(c0.is_visible() && !c0.is_active());
            assert!(!rm0.is_visible());
            assert!(!surf0.has_css_class(theme::FAV_CARD_SELECTED));
        }
        page.toggle_select_all();
        pump();
        {
            let cs = cards();
            let (c0, _, _, surf0) = cs[0].test_parts();
            assert!(c0.is_active());
            assert!(surf0.has_css_class(theme::FAV_CARD_SELECTED));
        }
        page.exit_batch();
        pump();

        // Toggle Grid -> List -> Grid switches stack and persists mode.
        page.view_toggle_btn.emit_clicked();
        pump();
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("list"));
        assert_eq!(AppearanceState::get().fav_view_mode(), FavViewMode::List);
        assert_eq!(
            appearance::load(&appearance::settings_path()).fav_view_mode,
            FavViewMode::List
        );
        assert_eq!(
            page.view_toggle_btn.icon_name().as_deref(),
            Some(crate::icons::GRID)
        );

        page.view_toggle_btn.emit_clicked();
        pump();
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("grid"));
        assert_eq!(AppearanceState::get().fav_view_mode(), FavViewMode::Grid);
        assert_eq!(
            appearance::load(&appearance::settings_path()).fav_view_mode,
            FavViewMode::Grid
        );

        // Zero-cycle drop check.
        fav_page.teardown();
        win.close();
        drop(fav_page);
        drop(win);
        pump();
        assert!(
            weak_content.upgrade().is_none(),
            "FavContentView must drop cleanly with zero cycles"
        );
    }

    fn collect_library_rows(w: &gtk4::Widget, out: &mut Vec<LibraryRow>) {
        if let Some(row) = w.downcast_ref::<LibraryRow>() {
            out.push(row.clone());
            return;
        }
        let mut child = w.first_child();
        while let Some(node) = child {
            collect_library_rows(&node, out);
            child = node.next_sibling();
        }
    }

    fn fav_rebind_widget_checks(client: Client, cache: Rc<CoverCache>) {
        let ctx = glib::MainContext::default();
        let pump = || {
            for _ in 0..20 {
                ctx.iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let fav_page =
            FavPage::new_offline(client, cache, adw::ToastOverlay::new(), 77, "我的夹", 42);
        let page = &fav_page.content;
        let win = gtk4::Window::builder()
            .default_width(960)
            .default_height(600)
            .child(fav_page.nav_page())
            .build();
        let t1 = page.model.borrow_mut().begin_load().expect("t1");
        page.on_loaded(
            t1,
            FavResourcePage {
                items: vec![item(101), item(103)],
                count: 2,
                info: None,
                has_more: false,
            },
        );
        win.present();
        pump();

        let rows = || {
            let mut out = Vec::new();
            collect_library_rows(page.list_view.upcast_ref(), &mut out);
            assert_eq!(out.len(), 2, "expected 2 bound LibraryRow widgets");
            out
        };

        // Site 4: set_writable updates trailing remove button visibility immediately.
        assert!(!page.writable.get());
        for row in rows() {
            let (_, _, action_btn) = row.test_parts();
            assert!(!action_btn.is_visible());
        }
        page.set_writable(true);
        pump();
        for row in rows() {
            let (_, _, action_btn) = row.test_parts();
            assert!(action_btn.is_visible());
            assert!(action_btn.is_sensitive());
        }

        // Site 2: enter_batch rebinds all rows to show checkboxes and hide remove buttons.
        page.enter_batch();
        pump();
        for row in rows() {
            let (check, _, action_btn) = row.test_parts();
            assert!(check.is_visible());
            assert!(!check.is_active());
            assert!(!row.has_css_class(theme::LIBRARY_ROW_SELECTED));
            assert!(!action_btn.is_visible());
        }

        // Site 1: single-row batch toggle updates bound row checkbox/class and keeps list focus.
        let selecting_flag = page.list_view_selecting_flag().expect("selecting flag");
        page.list_view
            .scroll_to(0, gtk4::ListScrollFlags::FOCUS, None);
        pump();
        assert!(page.focus_in_list(), "focus starts inside list view");
        page.on_row_activated(0, &selecting_flag);
        pump();
        assert!(
            page.focus_in_list(),
            "single-row splice must keep keyboard focus inside list view"
        );
        {
            let r = rows();
            let (c0, _, a0) = r[0].test_parts();
            let (c1, _, _) = r[1].test_parts();
            assert!(c0.is_visible() && c0.is_active());
            assert!(r[0].has_css_class(theme::LIBRARY_ROW_SELECTED));
            assert!(!a0.is_visible());
            assert!(c1.is_visible() && !c1.is_active());
            assert!(!r[1].has_css_class(theme::LIBRARY_ROW_SELECTED));
        }

        // Site 2: select-all & exit-batch rebind all visible rows immediately.
        page.toggle_select_all();
        pump();
        for row in rows() {
            let (check, _, _) = row.test_parts();
            assert!(check.is_active());
            assert!(row.has_css_class(theme::LIBRARY_ROW_SELECTED));
        }
        page.exit_batch();
        pump();
        for row in rows() {
            let (check, _, action_btn) = row.test_parts();
            assert!(!check.is_visible());
            assert!(!check.is_active());
            assert!(!row.has_css_class(theme::LIBRARY_ROW_SELECTED));
            assert!(action_btn.is_visible());
            assert!(action_btn.is_sensitive());
        }

        // Site 3: busy toggle & failure reset update row action sensitivity immediately.
        page.set_item_busy_by_aid(101, true);
        pump();
        {
            let r = rows();
            let (_, _, a0) = r[0].test_parts();
            let (_, _, a1) = r[1].test_parts();
            assert!(a0.is_visible() && !a0.is_sensitive());
            assert!(a1.is_visible() && a1.is_sensitive());
        }
        // Reset works by aid even after an intervening full splice.
        page.rebind_all_rows(false);
        pump();
        page.set_item_busy_by_aid(101, false);
        pump();
        {
            let r = rows();
            let (_, _, a0) = r[0].test_parts();
            assert!(a0.is_visible() && a0.is_sensitive());
        }

        // Switching back to read-only hides trailing remove buttons immediately.
        page.set_writable(false);
        pump();
        for row in rows() {
            let (_, _, action_btn) = row.test_parts();
            assert!(!action_btn.is_visible());
        }

        page.teardown();
        win.close();
    }
}
