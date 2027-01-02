//! 直播 tab of the home destination: 我的关注 (followed streamers live now),
//! a chip row 推荐 + parent live areas, sub-area / sort dropdowns for a
//! parent area, and the room grid. `pages/home.rs` only hosts it (outer
//! stack page, refresh / login forwarding).
//!
//! Two [`LiveList`]s: 推荐 and one for the area chips (its parameter is
//! `(parent, area, sort)`; a change resets it). Each keeps its content and
//! scroll position while the other shows. Everything loads on first show
//! only (the tab, the follow block, each list, the area table); hidden lists
//! never request. The follow block sits outside the grid's scroller (the
//! grid must stay the scroller's direct child to stay virtualized) and
//! collapses from the visible grid's `value-changed` like the search page's
//! UP card. Loading is event-driven: no timers or tick callbacks.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use bili_api::{Client, LiveArea, LiveAreaSort, LiveRoomBatch, LiveRoomItem};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use libadwaita::prelude::NavigationPageExt;

use crate::cover_cache::CoverCache;
use crate::feed_model::{GRID_MARGIN, content_shorter_than_viewport};
use crate::pages::search::build_result_grid_with_tab_open;
use crate::pages::search::model::{EndRule, PageTicket, PagedModel};
// Same collapse rule and threshold as the search page's UP card.
use crate::pages::search::tab::top_row_reveal;
use crate::runtime;
use crate::tab_open::TabOpenHooks;
use crate::theme;
use crate::watch_later::ToastSlot;
use crate::widgets::chips::group_chip;
use crate::widgets::filter_bar::{self, FilterBar};
use crate::widgets::grid_end::GridEndOverlay;
use crate::widgets::live_follow_strip::LiveFollowStrip;
use crate::widgets::search_result_card::{LiveRoomObject, SearchResultCard};

/// Followed-live pages fetched at most (10 per page: 100 streamers).
pub const FOLLOW_MAX_PAGES: u32 = 10;

/// Room activation (room id).
pub type OpenRoomFn = Rc<dyn Fn(i64)>;
type OwnerFn = Rc<dyn Fn(i64, String)>;
type PushPageFn = Rc<dyn Fn(&adw::NavigationPage)>;
/// The visible list's scroll offset goes here (follow block collapse).
type ValueSlot = Rc<RefCell<Option<Rc<dyn Fn(f64)>>>>;

/// "N 人正在直播".
pub fn follow_caption(n: usize) -> String {
    if n == 0 {
        "暂无主播在直播".to_owned()
    } else {
        format!("{n} 人正在直播")
    }
}

/// Sort of a sort-dropdown position (最热 first).
fn sort_of(selected: u32) -> LiveAreaSort {
    match selected {
        1 => LiveAreaSort::LiveTime,
        _ => LiveAreaSort::Online,
    }
}

/// The area list's parameter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct AreaParam {
    parent: u32,
    /// 0: the whole parent (「全部」).
    area: u32,
    sort: LiveAreaSort,
}

/// Parameter for parent `area`, sub-dropdown position `sub` (0 = 全部) and
/// sort-dropdown position `sort`. An out-of-range sub falls back to 全部.
fn area_param(area: &LiveArea, sub: u32, sort: u32) -> AreaParam {
    let sub_id = match sub {
        0 => 0,
        n => area.subs.get(n as usize - 1).map_or(0, |s| s.id),
    };
    AreaParam {
        parent: area.id,
        area: sub_id,
        sort: sort_of(sort),
    }
}

/// Append `batch` to `acc`, skipping rooms already there.
fn merge_followed(acc: &mut Vec<LiveRoomItem>, seen: &mut HashSet<i64>, batch: LiveRoomBatch) {
    for room in batch.items {
        if seen.insert(room.room_id) {
            acc.push(room);
        }
    }
}

/// Toast / status text of a failed request.
fn error_message(e: &bili_api::Error) -> String {
    crate::interact::common_error_text(e).map_or_else(|| e.to_string(), str::to_owned)
}

/// Bind a [`LiveRoomObject`] onto a recycled result card.
pub(crate) fn bind_live(card: &SearchResultCard, object: &glib::Object, cache: &Rc<CoverCache>) {
    if let Some(object) = object.downcast_ref::<LiveRoomObject>() {
        card.bind_live(object, cache);
    }
}

/// Live-room grid in a scroller, with the shared feed margins.
pub(crate) fn room_grid(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    tab_open: Option<TabOpenHooks>,
) -> (gtk4::GridView, gtk4::ScrolledWindow) {
    let grid = build_result_grid_with_tab_open(items, cache, bind_live, tab_open);
    grid.set_margin_start(GRID_MARGIN);
    grid.set_margin_end(GRID_MARGIN);
    let scrolled = gtk4::ScrolledWindow::new();
    crate::widgets::smooth_scroll::install(&scrolled);
    scrolled.set_child(Some(&grid));
    scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
    (grid, scrolled)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Recommend,
    Area,
}

/// One room list (see the module docs). Same guards as the discovery
/// lists: `active` / `started`, generation tickets, one request in flight,
/// room-id dedup, the post-load idle + vadj `changed` autofill recheck.
struct LiveList {
    source: Source,
    client: Client,
    toasts: adw::ToastOverlay,
    toast_slot: ToastSlot,
    model: RefCell<PagedModel<LiveRoomItem>>,
    items: gio::ListStore,
    grid: gtk4::GridView,
    end_overlay: GridEndOverlay,
    vadj: gtk4::Adjustment,
    /// `grid` / `status`; the list's root widget.
    stack: gtk4::Stack,
    status: adw::StatusPage,
    status_spinner: gtk4::Spinner,
    retry: gtk4::Button,
    active: Cell<bool>,
    started: Cell<bool>,
    /// Area lists only; `None` until an area chip was picked.
    param: Cell<Option<AreaParam>>,
    open: Rc<RefCell<Option<OpenRoomFn>>>,
    /// Scroll offset of the visible list (follow block collapse).
    on_value: ValueSlot,
}

impl LiveList {
    fn new(
        source: Source,
        client: &Client,
        toasts: &adw::ToastOverlay,
        cache: &Rc<CoverCache>,
        open: &Rc<RefCell<Option<OpenRoomFn>>>,
        on_value: &ValueSlot,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        let items = gio::ListStore::new::<LiveRoomObject>();
        let (grid, scrolled) = room_grid(&items, cache, tab_open);
        let vadj = scrolled.vadjustment().clone();
        let status_spinner = gtk4::Spinner::new();
        status_spinner.set_size_request(32, 32);
        let retry = gtk4::Button::builder()
            .label("重试")
            .css_classes([theme::STATUS_PILL])
            .build();
        let status = adw::StatusPage::builder()
            .title("加载中")
            .child(&status_spinner)
            .css_classes([theme::STATUS_PAGE])
            .build();
        let end_overlay = GridEndOverlay::new(&scrolled, &grid);
        let stack = gtk4::Stack::new();
        stack.add_named(end_overlay.widget(), Some("grid"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");

        let this = Rc::new(Self {
            source,
            client: client.clone(),
            toasts: toasts.clone(),
            toast_slot: Rc::default(),
            model: RefCell::new(PagedModel::new(EndRule::Reported)),
            items,
            grid,
            end_overlay,
            vadj,
            stack,
            status,
            status_spinner,
            retry,
            active: Cell::new(false),
            started: Cell::new(false),
            param: Cell::new(None),
            open: Rc::clone(open),
            on_value: Rc::clone(on_value),
        });
        this.bind_widgets();
        this
    }

    fn bind_widgets(self: &Rc<Self>) {
        {
            let this = Rc::downgrade(self);
            self.retry.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.retry();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.grid.connect_activate(move |_, position| {
                if let Some(this) = this.upgrade() {
                    this.on_activate(position);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.vadj.connect_value_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_scroll();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.vadj.connect_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short();
                }
            });
        }
    }

    fn can_load(&self) -> bool {
        self.source == Source::Recommend || self.param.get().is_some()
    }

    fn set_active(&self, active: bool) {
        self.active.set(active);
        if !active {
            self.status_spinner.stop();
        } else if self.items.n_items() == 0 && self.model.borrow().is_loading() {
            self.status_spinner.start();
        }
    }

    fn ensure(self: &Rc<Self>) {
        if self.can_load() && !self.started.replace(true) {
            self.load();
        }
    }

    fn refresh(self: &Rc<Self>) {
        if !self.can_load() {
            return;
        }
        self.reset_list();
        self.started.set(true);
        self.show_loading();
        self.load();
    }

    fn retry(self: &Rc<Self>) {
        if self.model.borrow().end() {
            self.refresh();
        } else {
            self.started.set(true);
            self.load();
        }
    }

    /// New area parameter: clear, scroll to the top, drop late answers,
    /// load if visible.
    fn select_param(self: &Rc<Self>, param: AreaParam) {
        if self.param.get() == Some(param) {
            return;
        }
        self.param.set(Some(param));
        self.reset_list();
        if self.active.get() {
            self.started.set(true);
            self.show_loading();
            self.load();
        } else {
            self.started.set(false);
        }
    }

    fn reset_list(&self) {
        self.model.borrow_mut().restart();
        self.items.remove_all();
        self.vadj.set_value(0.0);
        self.end_overlay.set_end(false, false);
        self.status_spinner.stop();
    }

    fn on_activate(&self, position: u32) {
        let Some(object) = self.items.item(position).and_downcast::<LiveRoomObject>() else {
            return;
        };
        // Bind first: the callback re-enters the home page.
        let open = self.open.borrow().clone();
        if let Some(open) = open {
            open(object.item().room_id);
        }
    }

    fn load(self: &Rc<Self>) {
        let param = self.param.get();
        if self.source == Source::Area && param.is_none() {
            return;
        }
        let Some(ticket) = self.model.borrow_mut().begin_load() else {
            return;
        };
        if self.items.n_items() == 0 {
            self.show_loading();
        }
        let client = self.client.clone();
        let source = self.source;
        let page = ticket.page;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                match (source, param) {
                    (Source::Area, Some(p)) => {
                        client.live_area_rooms(p.parent, p.area, p.sort, page).await
                    }
                    _ => client.live_recommend(page).await,
                }
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(batch)) => this.on_loaded(ticket, batch),
                Ok(Err(e)) => {
                    tracing::debug!(source = ?this.source, error = %e, "live list load failed");
                    this.on_failed(ticket, &error_message(&e));
                }
                Err(e) => this.on_failed(ticket, &format!("live join: {e}")),
            }
        });
    }

    fn on_loaded(self: &Rc<Self>, ticket: PageTicket, batch: LiveRoomBatch) {
        let Some(fresh) = self.model.borrow_mut().loaded(ticket, batch) else {
            return; // switched / refreshed mid-flight
        };
        for item in fresh {
            self.items.append(&LiveRoomObject::new(item));
        }
        if self.items.n_items() == 0 {
            if self.model.borrow().end() {
                self.show_empty();
            } else if self.active.get() {
                self.load();
            } else {
                self.started.set(false);
                self.status_spinner.stop();
            }
            return;
        }
        self.status_spinner.stop();
        self.end_overlay
            .set_end(self.model.borrow().end(), self.items.n_items() > 0);
        self.stack.set_visible_child_name("grid");
        if self.model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short();
                }
            });
        }
    }

    fn on_failed(&self, ticket: PageTicket, message: &str) {
        if !self.model.borrow_mut().failed(ticket) {
            return;
        }
        if self.items.n_items() == 0 {
            self.show_failed(message);
        } else if self.active.get() {
            crate::toasts::show_replacing(&self.toasts, message, &self.toast_slot);
        }
    }

    fn on_scroll(self: &Rc<Self>) {
        if !self.active.get() {
            return; // hidden: the adjustment is stale
        }
        // Bind first: the callback toggles a revealer.
        let on_value = self.on_value.borrow().clone();
        if let Some(on_value) = on_value {
            on_value(self.vadj.value());
        }
        if self.model.borrow().end() {
            return; // the end is final here (anonymous -101 / count reached)
        }
        let adj = &self.vadj;
        let should_load =
            self.model
                .borrow_mut()
                .scroll_should_load(adj.upper(), adj.value(), adj.page_size());
        if should_load {
            self.load();
        }
    }

    fn autofill_if_short(self: &Rc<Self>) {
        if !self.active.get() {
            return;
        }
        let fill = self.items.n_items() > 0
            && self.model.borrow().can_autofill()
            && content_shorter_than_viewport(self.vadj.upper(), self.vadj.page_size());
        if fill {
            self.load();
        }
    }

    fn show_loading(&self) {
        self.retry.set_visible(false);
        self.status.set_icon_name(None);
        self.status.set_title("加载中");
        self.status.set_description(None);
        self.status.set_child(Some(&self.status_spinner));
        if self.active.get() {
            self.status_spinner.start();
        } else {
            self.status_spinner.stop();
        }
        self.stack.set_visible_child_name("status");
    }

    fn show_failed(&self, message: &str) {
        self.status_spinner.stop();
        self.status.set_title("加载失败");
        self.status.set_description(Some(message));
        self.status.set_child(Some(&self.retry));
        self.status.set_icon_name(Some(crate::icons::CLOUD_OFF));
        self.retry.set_visible(true);
        self.stack.set_visible_child_name("status");
    }

    fn show_empty(&self) {
        self.status_spinner.stop();
        self.status.set_title("暂无直播");
        self.status.set_description(None);
        self.status.set_child(Some(&self.retry));
        self.status.set_icon_name(Some(crate::icons::VIDEO));
        self.retry.set_visible(true);
        self.stack.set_visible_child_name("status");
    }
}

/// Follow block state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FollowState {
    /// Not requested since login / the last refresh.
    Idle,
    Loading,
    Loaded,
    Failed,
}

/// The 我的关注 block.
struct FollowBlock {
    revealer: gtk4::Revealer,
    /// The revealer's child (focus-within check).
    body: gtk4::Box,
    count: gtk4::Label,
    spinner: gtk4::Spinner,
    retry: gtk4::Button,
    all: gtk4::Button,
    strip: LiveFollowStrip,
}

impl FollowBlock {
    fn new() -> Self {
        let title = gtk4::Label::builder()
            .label("我的关注")
            .css_classes([theme::LIVE_FOLLOW_TITLE])
            .build();
        let count = gtk4::Label::builder()
            .css_classes([theme::LIVE_FOLLOW_COUNT, "dim-label"])
            .visible(false)
            .build();
        let spinner = gtk4::Spinner::builder()
            .valign(gtk4::Align::Center)
            .visible(false)
            .build();
        spinner.set_size_request(16, 16);
        let retry = gtk4::Button::builder()
            .label("重试")
            .valign(gtk4::Align::Center)
            .css_classes(["flat", theme::LIVE_FOLLOW_BTN])
            .visible(false)
            .build();
        let all = gtk4::Button::builder()
            .label("查看全部 ›")
            .valign(gtk4::Align::Center)
            .css_classes(["flat", theme::LIVE_FOLLOW_BTN])
            .visible(false)
            .build();
        let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        header.add_css_class(theme::LIVE_FOLLOW_HEAD);
        header.append(&title);
        header.append(&count);
        header.append(&spinner);
        header.append(&retry);
        header.append(&gtk4::Box::builder().hexpand(true).build());
        header.append(&all);
        let strip = LiveFollowStrip::new();
        strip.set_hexpand(true);
        strip.set_visible(false);
        let body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(6)
            .css_classes([theme::LIVE_FOLLOW])
            .build();
        body.append(&header);
        body.append(&strip);
        let revealer = gtk4::Revealer::builder()
            .transition_type(gtk4::RevealerTransitionType::SlideDown)
            .transition_duration(250)
            .reveal_child(true)
            .child(&body)
            .visible(false)
            .build();
        Self {
            revealer,
            body,
            count,
            spinner,
            retry,
            all,
            strip,
        }
    }

    fn show_loading(&self, active: bool) {
        self.count.set_visible(false);
        self.retry.set_visible(false);
        self.all.set_visible(false);
        self.strip.set_visible(false);
        self.spinner.set_visible(true);
        if active {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
    }

    fn show_failed(&self) {
        self.spinner.stop();
        self.spinner.set_visible(false);
        self.all.set_visible(false);
        self.strip.set_visible(false);
        self.count.set_label("· 加载失败");
        self.count.set_visible(true);
        self.retry.set_visible(true);
    }

    fn show_loaded(&self, rooms: &[LiveRoomItem], cache: &Rc<CoverCache>) {
        self.spinner.stop();
        self.spinner.set_visible(false);
        self.retry.set_visible(false);
        self.count.set_label(&follow_caption(rooms.len()));
        self.count.set_visible(true);
        self.strip.set_rooms(rooms, cache);
        self.strip.set_margin_bottom(12);
        self.strip.set_visible(!rooms.is_empty());
        self.all.set_visible(!rooms.is_empty());
    }
}

/// The 直播 tab (see the module docs).
pub struct LiveDiscover {
    client: Client,
    cache: Rc<CoverCache>,
    root: gtk4::Box,
    follow: FollowBlock,
    /// Followed streamers live now: one load shared by the block and the
    /// full page.
    followed: RefCell<Vec<LiveRoomItem>>,
    follow_page: glib::WeakRef<adw::NavigationPage>,
    follow_state: Cell<FollowState>,
    /// Bumped on login change / refresh: late follow answers are dropped.
    follow_gen: Cell<u32>,
    chip_row: gtk4::Box,
    /// 推荐 chip (the group leader).
    rec_chip: gtk4::ToggleButton,
    areas: RefCell<Vec<LiveArea>>,
    areas_loading: Cell<bool>,
    /// The area table was requested once (a failure retries on refresh
    /// only).
    areas_tried: Cell<bool>,
    filter: FilterBar,
    sub_drop: gtk4::DropDown,
    sub_names: gtk4::StringList,
    sort_drop: gtk4::DropDown,
    /// Index in `areas` the sub dropdown currently lists.
    sub_parent: Cell<Option<usize>>,
    /// The sub dropdown is being refilled: ignore its notifies.
    syncing: Cell<bool>,
    lists: gtk4::Stack,
    rec: Rc<LiveList>,
    area: Rc<LiveList>,
    /// `None`: 推荐; `Some(i)`: `areas[i]`.
    selection: Cell<Option<usize>>,
    shown: Cell<bool>,
    logged_in: Cell<bool>,
    open: Rc<RefCell<Option<OpenRoomFn>>>,
    open_space: RefCell<Option<OwnerFn>>,
    push_page: RefCell<Option<PushPageFn>>,
    tab_open: Option<TabOpenHooks>,
}

impl LiveDiscover {
    pub fn new(
        client: &Client,
        toasts: &adw::ToastOverlay,
        cache: &Rc<CoverCache>,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        let open: Rc<RefCell<Option<OpenRoomFn>>> = Rc::default();
        let on_value: ValueSlot = Rc::default();
        let rec = LiveList::new(
            Source::Recommend,
            client,
            toasts,
            cache,
            &open,
            &on_value,
            tab_open.clone(),
        );
        let area = LiveList::new(
            Source::Area,
            client,
            toasts,
            cache,
            &open,
            &on_value,
            tab_open.clone(),
        );
        let lists = gtk4::Stack::new();
        lists.add_named(&rec.stack, Some("rec"));
        lists.add_named(&area.stack, Some("area"));
        lists.set_visible_child_name("rec");

        let follow = FollowBlock::new();

        let rec_chip = group_chip("推荐");
        rec_chip.set_active(true);
        let chip_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        chip_row.append(&rec_chip);
        let chip_scroller = filter_bar::chip_scroller(&chip_row);

        let sub_names = gtk4::StringList::new(&["全部"]);
        let sub_drop = gtk4::DropDown::builder()
            .model(&sub_names)
            .enable_search(true)
            .valign(gtk4::Align::Center)
            .tooltip_text("子分区")
            .build();
        sub_drop.set_expression(Some(&gtk4::PropertyExpression::new(
            gtk4::StringObject::static_type(),
            None::<&gtk4::Expression>,
            "string",
        )));
        let sort_drop = gtk4::DropDown::from_strings(&["最热", "最新开播"]);
        filter_bar::style_dropdown(&sub_drop);
        filter_bar::style_dropdown(&sort_drop);
        sort_drop.set_tooltip_text(Some("排序"));
        let end = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        end.append(&sub_drop);
        end.append(&sort_drop);
        let filter = FilterBar::new(&chip_scroller, Some(&end));
        filter.set_end_visible(false);

        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.append(&follow.revealer);
        root.append(filter.widget());
        root.append(&lists);

        let this = Rc::new(Self {
            client: client.clone(),
            cache: Rc::clone(cache),
            root,
            follow,
            followed: RefCell::new(Vec::new()),
            follow_page: glib::WeakRef::new(),
            follow_state: Cell::new(FollowState::Idle),
            follow_gen: Cell::new(0),
            chip_row,
            rec_chip,
            areas: RefCell::new(Vec::new()),
            areas_loading: Cell::new(false),
            areas_tried: Cell::new(false),
            filter,
            sub_drop,
            sub_names,
            sort_drop,
            sub_parent: Cell::new(None),
            syncing: Cell::new(false),
            lists,
            rec,
            area,
            selection: Cell::new(None),
            shown: Cell::new(false),
            logged_in: Cell::new(false),
            open,
            open_space: RefCell::new(None),
            push_page: RefCell::new(None),
            tab_open,
        });
        {
            let weak = Rc::downgrade(&this);
            *on_value.borrow_mut() = Some(Rc::new(move |value| {
                if let Some(this) = weak.upgrade() {
                    this.on_grid_value(value);
                }
            }));
        }
        this.bind_widgets();
        this
    }

    fn bind_widgets(self: &Rc<Self>) {
        {
            let this = Rc::downgrade(self);
            self.rec_chip.connect_toggled(move |chip| {
                if !chip.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.select(None);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.sub_drop.connect_selected_notify(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_area_filters();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.sort_drop.connect_selected_notify(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_area_filters();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.follow.retry.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.load_follow();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.follow.all.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.open_follow_page();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.follow.strip.connect_more_activated(move |_| {
                if let Some(this) = this.upgrade() {
                    this.open_follow_page();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.follow.strip.connect_room_activated(move |_, room| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                let open = this.open.borrow().clone();
                if let Some(open) = open {
                    open(room);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.follow
                .strip
                .connect_room_middle_activated(move |_, room_id| {
                    let Some(this) = this.upgrade() else {
                        return;
                    };
                    let Some(tab_open) = this.tab_open.clone() else {
                        return;
                    };
                    let spec = this
                        .followed
                        .borrow()
                        .iter()
                        .find(|r| r.room_id == room_id)
                        .and_then(crate::tab_open::spec_from_live_room_item)
                        .or_else(|| {
                            let id = u64::try_from(room_id).ok().filter(|&id| id > 0)?;
                            Some(crate::player_tabs::TabSpec {
                                key: crate::player_tabs::TabKey::Live { room_id: id },
                                target: crate::player_tabs::TabTarget::Live { room_id: id },
                                meta: crate::player_tabs::TabMeta {
                                    title: format!("直播间 {id}"),
                                    subtitle: String::new(),
                                    cover_url: String::new(),
                                    is_live: true,
                                },
                            })
                        });
                    if let Some(spec) = spec {
                        tab_open.open_background(spec);
                    }
                });
        }
        {
            let this = Rc::downgrade(self);
            self.follow
                .strip
                .connect_space_activated(move |_, mid, name| {
                    let Some(this) = this.upgrade() else {
                        return;
                    };
                    let open = this.open_space.borrow().clone();
                    if let Some(open) = open {
                        open(mid, name.to_owned());
                    }
                });
        }
    }

    /// Content widget for the home dest's outer stack.
    pub fn widget(&self) -> &gtk4::Box {
        &self.root
    }

    /// Room activation (the home page's `start_open`).
    pub fn connect_open(&self, f: OpenRoomFn) {
        *self.open.borrow_mut() = Some(f);
    }

    /// Secondary click on a followed avatar.
    pub fn connect_open_space(&self, f: OwnerFn) {
        *self.open_space.borrow_mut() = Some(f);
    }

    /// Push the followed-live page into the current destination's nav.
    pub fn connect_push_page(&self, f: PushPageFn) {
        *self.push_page.borrow_mut() = Some(f);
    }

    /// The 直播 tab is on screen (home dest and tab). Only marks; see
    /// [`Self::ensure`].
    pub fn set_shown(&self, shown: bool) {
        self.shown.set(shown);
        if !shown {
            self.follow.spinner.stop();
        } else if self.follow_state.get() == FollowState::Loading {
            self.follow.spinner.start();
        }
        self.sync_active();
    }

    pub fn set_narrow(&self, narrow: bool) {
        self.filter.set_narrow(narrow);
    }

    /// First show (or a show after login / reset): start whatever has not
    /// loaded yet.
    pub fn ensure(self: &Rc<Self>) {
        if !self.shown.get() {
            return;
        }
        if !self.areas_tried.replace(true) {
            self.load_areas();
        }
        if self.logged_in.get() && self.follow_state.get() == FollowState::Idle {
            self.load_follow();
        }
        self.current().ensure();
    }

    /// Refresh button on the 直播 tab: the follow block, the area table if
    /// it failed before, and the visible list.
    pub fn refresh(self: &Rc<Self>) {
        if self.logged_in.get() {
            self.load_follow();
        }
        if self.areas.borrow().is_empty() {
            self.areas_tried.set(true);
            self.load_areas();
        }
        self.current().refresh();
    }

    /// Discard personalized recommendations and their outstanding tickets.
    /// The public area list keeps its selection and scroll position.
    pub fn reset_recommend(&self) {
        self.rec.reset_list();
        self.rec.started.set(false);
        if self.rec.active.get() {
            self.rec.ensure();
        }
    }

    /// Login change: reload (when visible) or hide the follow block.
    pub fn set_logged_in(self: &Rc<Self>, logged_in: bool) {
        if self.logged_in.replace(logged_in) == logged_in {
            return;
        }
        self.follow_gen.set(self.follow_gen.get().wrapping_add(1));
        self.followed.borrow_mut().clear();
        self.follow_state.set(FollowState::Idle);
        self.follow.strip.set_rooms(&[], &self.cache);
        self.follow.spinner.stop();
        self.follow.revealer.set_visible(logged_in);
        self.follow.revealer.set_reveal_child(true);
        if logged_in && self.shown.get() {
            self.load_follow();
        }
    }

    /// Playback is being prepared: grids and avatars inert meanwhile.
    pub fn set_sensitive(&self, sensitive: bool) {
        self.rec.grid.set_sensitive(sensitive);
        self.area.grid.set_sensitive(sensitive);
        self.follow.body.set_sensitive(sensitive);
    }

    fn current(&self) -> &Rc<LiveList> {
        match self.selection.get() {
            None => &self.rec,
            Some(_) => &self.area,
        }
    }

    fn sync_active(&self) {
        let shown = self.shown.get();
        let area = self.selection.get().is_some();
        self.rec.set_active(shown && !area);
        self.area.set_active(shown && area);
    }

    /// Chip switch: `None` = 推荐, `Some(i)` = `areas[i]`.
    fn select(self: &Rc<Self>, selection: Option<usize>) {
        if self.selection.replace(selection) == selection {
            return;
        }
        match selection {
            None => {
                self.filter.set_end_visible(false);
                self.lists.set_visible_child_name("rec");
            }
            Some(index) => {
                self.filter.set_end_visible(true);
                self.lists.set_visible_child_name("area");
                if self.sub_parent.get() != Some(index) {
                    self.fill_subs(index);
                }
            }
        }
        self.sync_active();
        if selection.is_some() {
            self.on_area_filters();
        }
        // The other list keeps its own scroll offset and may already sit at
        // the top, where no `value-changed` would ever expand a block the
        // previous list collapsed: apply the rule to the new offset once.
        self.on_grid_value(self.current().vadj.value());
        self.ensure();
    }

    /// Refill the sub dropdown for `areas[index]`, back on 全部.
    fn fill_subs(&self, index: usize) {
        let names: Vec<String> = {
            let areas = self.areas.borrow();
            let Some(area) = areas.get(index) else {
                return;
            };
            std::iter::once("全部".to_owned())
                .chain(area.subs.iter().map(|s| s.name.clone()))
                .collect()
        };
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        self.syncing.set(true);
        self.sub_names.splice(0, self.sub_names.n_items(), &names);
        self.sub_drop.set_selected(0);
        filter_bar::sync_dropdown_active(&self.sub_drop);
        self.syncing.set(false);
        self.sub_parent.set(Some(index));
    }

    /// Sub-area / sort / parent changed: hand the area list its parameter.
    fn on_area_filters(&self) {
        if self.syncing.get() {
            return;
        }
        let Some(index) = self.selection.get() else {
            return;
        };
        let param = {
            let areas = self.areas.borrow();
            let Some(area) = areas.get(index) else {
                return;
            };
            area_param(area, self.sub_drop.selected(), self.sort_drop.selected())
        };
        self.area.select_param(param);
    }

    fn on_grid_value(&self, value: f64) {
        let revealer = &self.follow.revealer;
        if !revealer.is_visible() {
            return;
        }
        let focus_within = self
            .follow
            .body
            .state_flags()
            .contains(gtk4::StateFlags::FOCUS_WITHIN);
        if let Some(reveal) = top_row_reveal(revealer.reveals_child(), value, focus_within) {
            revealer.set_reveal_child(reveal);
        }
    }

    fn load_areas(self: &Rc<Self>) {
        if self.areas_loading.replace(true) {
            return;
        }
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.live_areas().await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.areas_loading.set(false);
            match result {
                Ok(Ok(areas)) if !areas.is_empty() => this.on_areas(areas),
                Ok(Ok(_)) => tracing::debug!("live area table empty"),
                Ok(Err(e)) => tracing::debug!(error = %e, "live area table failed"),
                Err(e) => tracing::debug!(error = %e, "live area join failed"),
            }
        });
    }

    fn on_areas(self: &Rc<Self>, areas: Vec<LiveArea>) {
        if !self.areas.borrow().is_empty() {
            return;
        }
        for (index, area) in areas.iter().enumerate() {
            let chip = group_chip(&area.name);
            chip.set_group(Some(&self.rec_chip));
            let this = Rc::downgrade(self);
            chip.connect_toggled(move |chip| {
                if !chip.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.select(Some(index));
                }
            });
            self.chip_row.append(&chip);
        }
        *self.areas.borrow_mut() = areas;
    }

    /// (Re)load the followed-live list from page 1.
    fn load_follow(self: &Rc<Self>) {
        if !self.logged_in.get() {
            return;
        }
        let generation = self.follow_gen.get().wrapping_add(1);
        self.follow_gen.set(generation);
        self.follow_state.set(FollowState::Loading);
        self.follow.show_loading(self.shown.get());
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                let mut rooms = Vec::new();
                let mut seen = HashSet::new();
                for page in 1..=FOLLOW_MAX_PAGES {
                    let batch = client.live_followed(page).await?;
                    let more = batch.more;
                    merge_followed(&mut rooms, &mut seen, batch);
                    if !more {
                        break;
                    }
                }
                Ok::<_, bili_api::Error>(rooms)
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.follow_gen.get() != generation || !this.logged_in.get() {
                return; // refreshed / logged out mid-flight
            }
            match result {
                Ok(Ok(rooms)) => return this.on_follow_loaded(rooms),
                Ok(Err(e)) => tracing::debug!(error = %e, "followed live failed"),
                Err(e) => tracing::debug!(error = %e, "followed live join failed"),
            }
            this.follow_state.set(FollowState::Failed);
            this.follow.show_failed();
            if this
                .follow_page
                .upgrade()
                .is_some_and(|page| page.is_mapped())
            {
                crate::toasts::show(&this.rec.toasts, "刷新直播关注列表失败");
            }
        });
    }

    fn on_follow_loaded(&self, rooms: Vec<LiveRoomItem>) {
        self.follow_state.set(FollowState::Loaded);
        self.follow.show_loaded(&rooms, &self.cache);
        if let Some(page) = self.follow_page.upgrade()
            && let Some(open) = self.open.borrow().clone()
        {
            let toolbar = crate::pages::live_follow::toolbar(
                &rooms,
                &self.cache,
                open,
                self.tab_open.clone(),
            );
            page.set_child(Some(&toolbar));
        }
        *self.followed.borrow_mut() = rooms;
    }

    pub fn refresh_follow_page(self: &Rc<Self>, visible: &adw::NavigationPage) {
        if self.follow_page.upgrade().as_ref() == Some(visible)
            && self.follow_state.get() != FollowState::Loading
        {
            self.load_follow();
        }
    }

    fn open_follow_page(&self) {
        let rooms = self.followed.borrow().clone();
        let open = self.open.borrow().clone();
        let push = self.push_page.borrow().clone();
        let (Some(open), Some(push)) = (open, push) else {
            tracing::error!("home did not connect the followed-live page");
            return;
        };
        let page =
            crate::pages::live_follow::build(&rooms, &self.cache, open, self.tab_open.clone());
        self.follow_page.set(Some(&page));
        push(&page);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::LiveSubArea;

    fn room(id: i64) -> LiveRoomItem {
        LiveRoomItem {
            room_id: id,
            uid: id,
            uname: String::new(),
            title: String::new(),
            cover: String::new(),
            area: String::new(),
            online: 0,
            face: String::new(),
        }
    }

    #[test]
    fn follow_caption_counts() {
        assert_eq!(follow_caption(0), "暂无主播在直播");
        assert_eq!(follow_caption(12), "12 人正在直播");
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn live_discover_widget_checks() {
        use libadwaita::prelude::{BinExt, NavigationPageExt};

        adw::init().expect("display");
        crate::theme::install();
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let overlay = adw::ToastOverlay::new();
        let live = LiveDiscover::new(&client, &overlay, &cache, None);

        assert!(
            !live
                .filter
                .widget()
                .last_child()
                .is_some_and(|child| child.is_visible())
        );
        live.set_narrow(true);
        assert_eq!(
            live.filter.widget().orientation(),
            gtk4::Orientation::Vertical
        );
        live.select(Some(0));
        assert!(
            live.filter
                .widget()
                .last_child()
                .is_some_and(|child| child.is_visible())
        );
        live.fill_subs(0);
        assert_eq!(live.sub_drop.selected(), 0);
        assert!(!live.sub_drop.has_css_class(crate::theme::FILTER_SET));
        assert_eq!(follow_caption(0), "暂无主播在直播");
        live.follow.show_loaded(&[], &cache);
        assert!(!live.follow.all.is_visible());
        assert!(!live.follow.strip.is_visible());
        assert_eq!(live.follow.count.label().as_str(), "暂无主播在直播");
        live.set_shown(false);
        assert!(!live.rec.status_spinner.is_spinning());
        assert!(!live.area.status_spinner.is_spinning());

        // Account switches invalidate personalized results without requesting
        // a replacement while the live tab is hidden.
        live.rec.started.set(true);
        let ticket = live.rec.model.borrow_mut().begin_load().expect("ticket");
        live.rec.items.append(&LiveRoomObject::new(room(1)));
        live.reset_recommend();
        assert_eq!(live.rec.items.n_items(), 0);
        assert!(!live.rec.started.get());
        assert!(!live.rec.model.borrow_mut().failed(ticket));
        assert!(!live.rec.status_spinner.is_spinning());

        // Pushed followed-live page: empty description and non-empty end reserve.
        let empty_page = crate::pages::live_follow::build(&[], &cache, Rc::new(|_| {}), None);
        let empty_toolbar = empty_page
            .child()
            .and_downcast::<adw::ToolbarView>()
            .expect("toolbar");
        let empty_surface = empty_toolbar.content().expect("surface");
        let empty_bin = empty_surface
            .last_child()
            .and_downcast::<adw::Bin>()
            .expect("bin");
        let empty_status = empty_bin
            .child()
            .and_downcast::<adw::StatusPage>()
            .expect("empty status");
        assert_eq!(
            empty_status.description().as_deref(),
            Some("开播后会出现在这里")
        );
        assert_eq!(
            empty_status.icon_name().as_deref(),
            Some(crate::icons::PERSON)
        );
        assert!(empty_status.child().is_none());

        // A refresh replaces the empty state in place, without a new nav page.
        live.connect_open(Rc::new(|_| {}));
        live.follow_page.set(Some(&empty_page));
        live.on_follow_loaded(vec![room(1)]);
        assert_eq!(live.followed.borrow()[0].room_id, 1);
        let populated_page = empty_page;
        let populated_toolbar = populated_page
            .child()
            .and_downcast::<adw::ToolbarView>()
            .expect("toolbar");
        let populated_surface = populated_toolbar.content().expect("surface");
        let populated_bin = populated_surface
            .last_child()
            .and_downcast::<adw::Bin>()
            .expect("bin");
        let populated_overlay = populated_bin
            .child()
            .and_downcast::<gtk4::Overlay>()
            .expect("grid end overlay");
        let populated_scroll = populated_overlay
            .child()
            .and_downcast::<gtk4::ScrolledWindow>()
            .expect("scrolled");
        let populated_grid = populated_scroll
            .child()
            .and_downcast::<gtk4::GridView>()
            .expect("direct grid child");
        assert_eq!(populated_grid.margin_bottom(), 0);
        assert!(populated_grid.has_css_class(crate::theme::LIST_END_RESERVE));
    }

    #[test]
    fn area_param_maps_dropdowns() {
        let area = LiveArea {
            id: 2,
            name: "网游".into(),
            subs: vec![
                LiveSubArea {
                    id: 86,
                    name: "英雄联盟".into(),
                },
                LiveSubArea {
                    id: 329,
                    name: "无畏契约".into(),
                },
            ],
        };
        let all = area_param(&area, 0, 0);
        assert_eq!(
            all,
            AreaParam {
                parent: 2,
                area: 0,
                sort: LiveAreaSort::Online
            }
        );
        assert_eq!(area_param(&area, 1, 1).area, 86);
        assert_eq!(area_param(&area, 1, 1).sort, LiveAreaSort::LiveTime);
        assert_eq!(area_param(&area, 2, 0).area, 329);
        assert_eq!(area_param(&area, 9, 0).area, 0, "out of range: 全部");
        assert_eq!(
            area_param(&area, gtk4::INVALID_LIST_POSITION, 7).sort,
            LiveAreaSort::Online
        );
    }

    #[test]
    fn merge_followed_dedups_across_pages() {
        let mut acc = Vec::new();
        let mut seen = HashSet::new();
        merge_followed(
            &mut acc,
            &mut seen,
            LiveRoomBatch {
                items: vec![room(1), room(2)],
                more: true,
            },
        );
        merge_followed(
            &mut acc,
            &mut seen,
            LiveRoomBatch {
                items: vec![room(2), room(3)],
                more: false,
            },
        );
        let ids: Vec<i64> = acc.iter().map(|r| r.room_id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
    }

    #[test]
    fn live_batches_end_when_the_api_says_so() {
        let mut m = PagedModel::<LiveRoomItem>::new(EndRule::Reported);
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(
                t,
                LiveRoomBatch {
                    items: vec![room(1), room(2)],
                    more: true,
                },
            )
            .expect("current");
        assert_eq!(fresh.len(), 2);
        assert!(!m.end());
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 2);
        m.restart();
        assert!(
            m.loaded(
                t,
                LiveRoomBatch {
                    items: vec![room(3)],
                    more: true
                }
            )
            .is_none(),
            "restart drops the late answer"
        );
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 1);
        let fresh = m
            .loaded(
                t,
                LiveRoomBatch {
                    items: vec![],
                    more: false,
                },
            )
            .expect("current");
        assert!(fresh.is_empty());
        assert!(m.end(), "anonymous -101 / count reached ends the list");
    }
}
