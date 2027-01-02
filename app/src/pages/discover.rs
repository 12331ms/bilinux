//! Discovery tabs of the home destination: 热门 (综合热门 / 每周必看 /
//! 入站必刷), 排行榜 and 分区. `pages/home.rs` hosts them next to the
//! recommend grid (outer stack + header chips); this module owns their
//! lists, second top bars and loading.
//!
//! Every list is a [`DiscoverList`]: its own `ListStore`, feed grid
//! (`FeedGridView`), [`FeedModel`] and grid / status stack, so each keeps
//! its content and scroll position while the user switches tabs or
//! sub-items. A list loads the first time it is shown; a hidden list never
//! requests (scroll / autofill entry points check `active`). Late responses
//! only touch their own list (generation tickets drop answers that predate
//! a reset; toasts only for the visible list). Loading is event-driven: no
//! timers or tick callbacks.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::{Client, FeedItem, RANKING_ALL, REGIONS, WeeklySeries};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::feed_model::{FeedModel, GRID_MARGIN, LoadTicket, content_shorter_than_viewport};
use crate::pages::home::{FeedObject, GridOptions, watch_later_menu};
use crate::runtime;
use crate::tab_open::TabOpenHooks;
use crate::theme;
use crate::watch_later::ToastSlot;
use crate::widgets::chips::group_chip;
use crate::widgets::feed_grid_view::FeedGridView;
use crate::widgets::filter_bar::{self, FilterBar};
use crate::widgets::grid_end::GridEndOverlay;

/// A discovery tab of the home destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscoverTab {
    Hot,
    Rank,
    Region,
}

impl DiscoverTab {
    fn name(self) -> &'static str {
        match self {
            Self::Hot => "hot",
            Self::Rank => "rank",
            Self::Region => "region",
        }
    }
}

/// Which endpoint a list pulls from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    /// 综合热门: pages until `no_more`.
    Popular,
    /// 每周必看: one issue per load (`param` = issue number).
    Weekly,
    /// 入站必刷: one shot.
    Precious,
    /// 排行榜: one shot (`param` = rid).
    Ranking,
    /// 分区推荐流: `display_id` pages (`param` = rid).
    Region,
}

/// Sub-items of the 热门 tab, in chip order.
const HOT_SUBS: [(Source, &str, &str); 3] = [
    (Source::Popular, "综合热门", "popular"),
    (Source::Weekly, "每周必看", "weekly"),
    (Source::Precious, "入站必刷", "precious"),
];

type OpenFn = Rc<dyn Fn(String)>;
type OwnerFn = Rc<dyn Fn(i64, String)>;

/// `rid` of a 排行榜 dropdown position: 全站 first, then [`REGIONS`].
fn ranking_rid(selected: u32) -> Option<u32> {
    match selected {
        0 => Some(RANKING_ALL),
        n => REGIONS.get(n as usize - 1).map(|r| r.tid),
    }
}

/// `rid` of a 分区 dropdown position ([`REGIONS`] order).
fn region_rid(selected: u32) -> Option<u32> {
    REGIONS.get(selected as usize).map(|r| r.tid)
}

/// Dropdown label of a 每周必看 issue.
fn issue_label(series: &WeeklySeries) -> String {
    if series.name.trim().is_empty() {
        format!("第{}期", series.number)
    } else {
        series.name.clone()
    }
}

/// Toast / status text of a failed discovery request.
fn error_message(e: &bili_api::Error) -> String {
    crate::interact::common_error_text(e).map_or_else(|| e.to_string(), str::to_owned)
}

/// The 每周必看 issue picker: filled once the issue list landed.
struct WeeklyPicker {
    drop: gtk4::DropDown,
    filter: Rc<FilterBar>,
    names: gtk4::StringList,
    /// Issue numbers in dropdown order (newest first).
    numbers: RefCell<Vec<u32>>,
    /// The issue list request is in flight.
    loading: Cell<bool>,
}

/// One discovery list (see the module docs).
struct DiscoverList {
    source: Source,
    client: Client,
    toasts: adw::ToastOverlay,
    /// Non-empty-list failures of this list replace each other.
    toast_slot: ToastSlot,
    model: RefCell<FeedModel>,
    items: gio::ListStore,
    grid: FeedGridView,
    end_overlay: GridEndOverlay,
    vadj: gtk4::Adjustment,
    /// `grid` / `status`; the list's root widget.
    stack: gtk4::Stack,
    status: adw::StatusPage,
    status_spinner: gtk4::Spinner,
    retry: gtk4::Button,
    /// This list is on screen (home dest, tab and sub-item); hidden lists
    /// never request.
    active: Cell<bool>,
    /// The first load was issued since construction / the last reset.
    started: Cell<bool>,
    /// Issue number (weekly, 0 until the issue list landed) or rid.
    param: Cell<u32>,
    weekly: Option<WeeklyPicker>,
    open: Rc<RefCell<Option<OpenFn>>>,
}

impl DiscoverList {
    #[allow(clippy::too_many_arguments)] // plain construction inputs
    fn new(
        source: Source,
        param: u32,
        client: &Client,
        toasts: &adw::ToastOverlay,
        cache: &Rc<CoverCache>,
        on_owner: &OwnerFn,
        open: &Rc<RefCell<Option<OpenFn>>>,
        weekly: Option<WeeklyPicker>,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        let items = gio::ListStore::new::<FeedObject>();
        let grid = FeedGridView::new(
            &items,
            cache,
            GridOptions {
                on_owner: Some(Rc::clone(on_owner)),
                hide_owner: false,
                card_menu: Some(watch_later_menu(client, toasts, tab_open)),
            },
        );
        grid.set_margin_start(GRID_MARGIN);
        grid.set_margin_end(GRID_MARGIN);
        let scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&scrolled);
        scrolled.set_child(Some(&grid));
        scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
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
        let end_overlay = GridEndOverlay::for_widget(&scrolled, &grid);
        let stack = gtk4::Stack::new();
        stack.add_named(end_overlay.widget(), Some("grid"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");

        let this = Rc::new(Self {
            source,
            client: client.clone(),
            toasts: toasts.clone(),
            toast_slot: Rc::default(),
            model: RefCell::new(FeedModel::new()),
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
            param: Cell::new(param),
            weekly,
            open: Rc::clone(open),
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
        if let Some(weekly) = &self.weekly {
            let this = Rc::downgrade(self);
            weekly.drop.connect_selected_notify(move |drop| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                // Bind first: `select_param` may load, which never touches
                // `numbers`, but keep the borrow short anyway.
                let number = this
                    .weekly
                    .as_ref()
                    .and_then(|w| w.numbers.borrow().get(drop.selected() as usize).copied());
                if let Some(number) = number {
                    this.select_param(number);
                }
            });
        }
    }

    fn set_active(&self, active: bool) {
        self.active.set(active);
        let loading = self.model.borrow().is_loading()
            || self.weekly.as_ref().is_some_and(|w| w.loading.get());
        if !active {
            self.status_spinner.stop();
        } else if self.items.n_items() == 0 && loading {
            self.status_spinner.start();
        }
    }

    /// First show: start loading. Later shows keep whatever is there.
    fn ensure(self: &Rc<Self>) {
        if !self.started.replace(true) {
            self.load();
        }
    }

    /// Refresh button: reload the current sub-item from the top.
    fn refresh(self: &Rc<Self>) {
        self.reset_list();
        self.started.set(true);
        self.show_loading();
        self.load();
    }

    /// Retry button: a finished (empty) list reloads from the top, a failed
    /// one retries the failed request.
    fn retry(self: &Rc<Self>) {
        if self.model.borrow().end() {
            self.refresh();
        } else {
            self.started.set(true);
            self.load();
        }
    }

    /// Switch the issue / region: clear, scroll to the top, drop late
    /// answers of the previous one, and load it if this list is visible.
    fn select_param(self: &Rc<Self>, param: u32) {
        if self.param.get() == param {
            return;
        }
        self.param.set(param);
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
        self.model.borrow_mut().reset();
        self.items.remove_all();
        self.vadj.set_value(0.0);
        self.end_overlay.set_end(false, false);
        self.status_spinner.stop();
    }

    fn set_sensitive(&self, sensitive: bool) {
        self.grid.set_sensitive(sensitive);
    }

    fn on_activate(&self, position: u32) {
        let Some(object) = self.items.item(position).and_downcast::<FeedObject>() else {
            return;
        };
        if object.is_disliked() {
            return;
        }
        // Bind first: the callback re-enters the home page.
        let open = self.open.borrow().clone();
        if let Some(open) = open {
            open(object.item().bvid.clone());
        }
    }

    /// Request the next batch (first show, scroll trigger, retry,
    /// autofill). 每周必看 first needs its issue list.
    fn load(self: &Rc<Self>) {
        if self.weekly.is_some() && self.param.get() == 0 {
            self.load_series();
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
        let param = self.param.get();
        let idx = ticket.fresh_idx;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                // (items, the list is complete after this batch)
                let batch: bili_api::Result<(Vec<FeedItem>, bool)> = match source {
                    Source::Popular => client.popular(idx).await.map(|p| (p.items, p.no_more)),
                    Source::Weekly => client.series_one(param).await.map(|i| (i.items, true)),
                    Source::Precious => client.precious().await.map(|v| (v, true)),
                    Source::Ranking => client.ranking(param).await.map(|v| (v, true)),
                    Source::Region => client.region_feed(param, idx).await.map(|v| (v, false)),
                };
                batch
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok((items, end))) => this.on_loaded(ticket, items, end),
                Ok(Err(e)) => {
                    tracing::debug!(source = ?this.source, error = %e, "discover load failed");
                    this.on_failed(ticket, &error_message(&e));
                }
                Err(e) => this.on_failed(ticket, &format!("discover join: {e}")),
            }
        });
    }

    fn on_loaded(self: &Rc<Self>, ticket: LoadTicket, items: Vec<FeedItem>, end: bool) {
        let Some(fresh) = self.model.borrow_mut().loaded(ticket, items) else {
            return; // switched / refreshed mid-flight
        };
        if end {
            self.model.borrow_mut().finish();
        }
        for item in fresh {
            self.items.append(&FeedObject::new(item));
        }
        if self.items.n_items() == 0 {
            if self.model.borrow().end() {
                self.show_empty();
            } else if self.active.get() {
                // Whole batch duplicated (region feed): pull on; the model
                // ends the chain after a few empty batches.
                self.load();
            } else {
                // Hidden meanwhile: pick up again on the next show.
                self.started.set(false);
                self.status_spinner.stop();
            }
            return;
        }
        self.status_spinner.stop();
        self.end_overlay
            .set_end(self.model.borrow().end(), self.items.n_items() > 0);
        self.stack.set_visible_child_name("grid");
        // A grid shorter than the viewport never fires `value-changed`;
        // same post-load idle + `changed` recheck as the recommend grid.
        if self.model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short();
                }
            });
        }
    }

    fn on_failed(&self, ticket: LoadTicket, message: &str) {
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
        let adj = &self.vadj;
        // Bind the decision first: `load` borrows the model again.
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
            return; // no background pulls for a hidden grid
        }
        let fill = self.items.n_items() > 0
            && self.model.borrow().can_autofill()
            && content_shorter_than_viewport(self.vadj.upper(), self.vadj.page_size());
        if fill {
            self.load();
        }
    }

    /// Fetch the 每周必看 issue list, then the newest issue.
    fn load_series(self: &Rc<Self>) {
        let Some(weekly) = &self.weekly else {
            return;
        };
        if weekly.loading.replace(true) {
            return;
        }
        self.show_loading();
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.series_list().await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(series)) => this.on_series(&series),
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "weekly series list failed");
                    this.on_series_failed(&error_message(&e));
                }
                Err(e) => this.on_series_failed(&format!("series join: {e}")),
            }
        });
    }

    fn on_series(self: &Rc<Self>, series: &[WeeklySeries]) {
        let Some(weekly) = &self.weekly else {
            return;
        };
        weekly.loading.set(false);
        let Some(newest) = series.first() else {
            self.on_series_failed("没有找到每周必看");
            return;
        };
        // Order matters: `param` and `numbers` first, so the `selected`
        // notify the model change emits maps to the same issue (no-op).
        self.param.set(newest.number);
        *weekly.numbers.borrow_mut() = series.iter().map(|s| s.number).collect();
        let names: Vec<String> = series.iter().map(issue_label).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        weekly.names.splice(0, weekly.names.n_items(), &names);
        weekly.drop.set_selected(0);
        filter_bar::sync_dropdown_active(&weekly.drop);
        let show = self.active.get();
        weekly.drop.set_visible(show);
        weekly.filter.set_end_visible(show);
        if show {
            self.load();
        } else {
            self.started.set(false);
            self.status_spinner.stop();
        }
    }

    fn on_series_failed(&self, message: &str) {
        if let Some(weekly) = &self.weekly {
            weekly.loading.set(false);
        }
        self.show_failed(message);
    }

    fn has_series(&self) -> bool {
        self.weekly
            .as_ref()
            .is_some_and(|w| !w.numbers.borrow().is_empty())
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
        self.status.set_icon_name(Some(crate::icons::CLOUD_OFF));
        self.status.set_title("加载失败");
        self.status.set_description(Some(message));
        self.status.set_child(Some(&self.retry));
        self.retry.set_visible(true);
        self.stack.set_visible_child_name("status");
    }

    fn show_empty(&self) {
        self.status_spinner.stop();
        self.status.set_icon_name(Some(crate::icons::VIDEO));
        self.status.set_title("暂无内容");
        self.status.set_description(None);
        self.status.set_child(Some(&self.retry));
        self.retry.set_visible(true);
        self.stack.set_visible_child_name("status");
    }
}

/// The three discovery tabs (see the module docs).
pub struct Discover {
    popular: Rc<DiscoverList>,
    weekly: Rc<DiscoverList>,
    precious: Rc<DiscoverList>,
    ranking: Rc<DiscoverList>,
    region: Rc<DiscoverList>,
    /// Second top bar of the home dest: one bar per tab; hidden on 推荐.
    bar: gtk4::Stack,
    hot_filter: Rc<FilterBar>,
    /// 热门 content: one list per sub-item.
    hot: gtk4::Stack,
    rank_root: gtk4::Widget,
    region_root: gtk4::Widget,
    hot_sub: Cell<Source>,
    /// The tab the home dest shows (`None`: 推荐).
    tab: Cell<Option<DiscoverTab>>,
    /// The home dest is on screen.
    shown: Cell<bool>,
    open: Rc<RefCell<Option<OpenFn>>>,
}

impl Discover {
    /// `on_owner` opens a UP's space (owner-name click).
    pub fn new(
        client: &Client,
        toasts: &adw::ToastOverlay,
        cache: &Rc<CoverCache>,
        on_owner: OwnerFn,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        let open: Rc<RefCell<Option<OpenFn>>> = Rc::default();
        let list = |source, param, weekly| {
            DiscoverList::new(
                source,
                param,
                client,
                toasts,
                cache,
                &on_owner,
                &open,
                weekly,
                tab_open.clone(),
            )
        };

        let names = gtk4::StringList::new(&[] as &[&str]);
        let weekly_drop = gtk4::DropDown::builder()
            .model(&names)
            .enable_search(true)
            .valign(gtk4::Align::Center)
            .visible(false)
            .tooltip_text("期数")
            .build();
        weekly_drop.set_expression(Some(&gtk4::PropertyExpression::new(
            gtk4::StringObject::static_type(),
            None::<&gtk4::Expression>,
            "string",
        )));
        let chips = HOT_SUBS.map(|(_, label, _)| group_chip(label));
        for chip in &chips[1..] {
            chip.set_group(Some(&chips[0]));
        }
        chips[0].set_active(true);
        let hot_start = bar_box();
        for chip in &chips {
            hot_start.append(chip);
        }
        filter_bar::style_dropdown(&weekly_drop);
        weekly_drop.add_css_class(theme::WEEKLY_DROP);
        let hot_filter = Rc::new(FilterBar::new(&hot_start, Some(&weekly_drop)));
        hot_filter.set_end_visible(false);

        let popular = list(Source::Popular, 0, None);
        let weekly = list(
            Source::Weekly,
            0,
            Some(WeeklyPicker {
                drop: weekly_drop.clone(),
                filter: Rc::clone(&hot_filter),
                names,
                numbers: RefCell::new(Vec::new()),
                loading: Cell::new(false),
            }),
        );
        let precious = list(Source::Precious, 0, None);
        let ranking = list(Source::Ranking, RANKING_ALL, None);
        let region = list(Source::Region, REGIONS[0].tid, None);

        let hot = gtk4::Stack::new();
        hot.add_named(&popular.stack, Some("popular"));
        hot.add_named(&weekly.stack, Some("weekly"));
        hot.add_named(&precious.stack, Some("precious"));
        hot.set_visible_child_name("popular");

        let mut rank_names = vec!["全站"];
        rank_names.extend(REGIONS.iter().map(|r| r.name));
        let rank_drop = region_dropdown(&rank_names, "排行榜分区");
        filter_bar::style_dropdown(&rank_drop);
        let rank_filter = FilterBar::new(&rank_drop, None::<&gtk4::Widget>);

        let region_names: Vec<&str> = REGIONS.iter().map(|r| r.name).collect();
        let region_drop = region_dropdown(&region_names, "分区");
        filter_bar::style_dropdown(&region_drop);
        let region_filter = FilterBar::new(&region_drop, None::<&gtk4::Widget>);

        let bar = gtk4::Stack::builder()
            .hhomogeneous(false)
            .vhomogeneous(false)
            .visible(false)
            .build();
        bar.add_named(hot_filter.widget(), Some(DiscoverTab::Hot.name()));
        bar.add_named(rank_filter.widget(), Some(DiscoverTab::Rank.name()));
        bar.add_named(region_filter.widget(), Some(DiscoverTab::Region.name()));

        let this = Rc::new(Self {
            rank_root: ranking.stack.clone().upcast(),
            region_root: region.stack.clone().upcast(),
            popular,
            weekly,
            precious,
            ranking,
            region,
            bar,
            hot_filter,
            hot,
            hot_sub: Cell::new(Source::Popular),
            tab: Cell::new(None),
            shown: Cell::new(false),
            open,
        });

        for (chip, (source, _, _)) in chips.iter().zip(HOT_SUBS) {
            let this = Rc::downgrade(&this);
            chip.connect_toggled(move |chip| {
                if !chip.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.select_hot(source);
                }
            });
        }
        {
            let list = Rc::downgrade(&this.ranking);
            rank_drop.connect_selected_notify(move |drop| {
                if let (Some(list), Some(rid)) = (list.upgrade(), ranking_rid(drop.selected())) {
                    list.select_param(rid);
                }
            });
        }
        {
            let list = Rc::downgrade(&this.region);
            region_drop.connect_selected_notify(move |drop| {
                if let (Some(list), Some(rid)) = (list.upgrade(), region_rid(drop.selected())) {
                    list.select_param(rid);
                }
            });
        }
        this
    }

    /// Second top bar for the home dest's toolbar.
    pub fn bar(&self) -> &gtk4::Stack {
        &self.bar
    }

    pub fn set_narrow(&self, narrow: bool) {
        self.hot_filter.set_narrow(narrow);
        self.sync_active();
    }

    /// Content widget of `tab` (for the home dest's outer stack).
    pub fn tab_widget(&self, tab: DiscoverTab) -> gtk4::Widget {
        match tab {
            DiscoverTab::Hot => self.hot.clone().upcast(),
            DiscoverTab::Rank => self.rank_root.clone(),
            DiscoverTab::Region => self.region_root.clone(),
        }
    }

    /// Playback entry for card activation (the home page's `start_open`).
    pub fn connect_open(&self, f: OpenFn) {
        *self.open.borrow_mut() = Some(f);
    }

    /// Which tab the home dest selects (`None`: 推荐) and whether the home
    /// dest is on screen. Only the visible list may load; this never
    /// starts a load itself (see [`Self::ensure`]).
    pub fn set_state(&self, tab: Option<DiscoverTab>, shown: bool) {
        self.tab.set(tab);
        self.shown.set(shown);
        self.bar.set_visible(tab.is_some());
        if let Some(tab) = tab {
            self.bar.set_visible_child_name(tab.name());
        }
        self.sync_active();
    }

    /// Start the visible list's first load (tab first shown).
    pub fn ensure(&self) {
        if !self.shown.get() {
            return;
        }
        if let Some(list) = self.current() {
            list.ensure();
        }
    }

    /// Refresh button: reload the visible list (its current sub-item).
    pub fn refresh(&self) {
        if let Some(list) = self.current() {
            list.refresh();
        }
    }

    /// Playback is being prepared: grids inert meanwhile.
    pub fn set_sensitive(&self, sensitive: bool) {
        for list in self.lists() {
            list.set_sensitive(sensitive);
        }
    }

    fn lists(&self) -> [&Rc<DiscoverList>; 5] {
        [
            &self.popular,
            &self.weekly,
            &self.precious,
            &self.ranking,
            &self.region,
        ]
    }

    /// The list the selected tab / sub-item shows.
    fn current(&self) -> Option<&Rc<DiscoverList>> {
        Some(match self.tab.get()? {
            DiscoverTab::Hot => match self.hot_sub.get() {
                Source::Weekly => &self.weekly,
                Source::Precious => &self.precious,
                _ => &self.popular,
            },
            DiscoverTab::Rank => &self.ranking,
            DiscoverTab::Region => &self.region,
        })
    }

    fn sync_active(&self) {
        let current = if self.shown.get() {
            self.current().map(Rc::as_ptr)
        } else {
            None
        };
        for list in self.lists() {
            list.set_active(current == Some(Rc::as_ptr(list)));
        }
        let show_weekly = self.tab.get() == Some(DiscoverTab::Hot)
            && self.hot_sub.get() == Source::Weekly
            && self.weekly.has_series();
        if let Some(weekly) = &self.weekly.weekly {
            weekly.drop.set_visible(show_weekly);
        }
        self.hot_filter.set_end_visible(show_weekly);
    }

    fn select_hot(&self, source: Source) {
        if self.hot_sub.replace(source) == source {
            return;
        }
        if let Some((_, _, name)) = HOT_SUBS.iter().find(|(s, _, _)| *s == source) {
            self.hot.set_visible_child_name(name);
        }
        self.sync_active();
        self.ensure();
    }
}

/// Second-top-bar row (same insets as the space page's mode bar).
fn bar_box() -> gtk4::Box {
    gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .build()
}

fn region_dropdown(names: &[&str], tooltip: &str) -> gtk4::DropDown {
    let drop = gtk4::DropDown::from_strings(names);
    drop.set_valign(gtk4::Align::Center);
    drop.set_tooltip_text(Some(tooltip));
    drop
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranking_dropdown_is_all_site_then_regions() {
        assert_eq!(ranking_rid(0), Some(RANKING_ALL));
        assert_eq!(ranking_rid(1), Some(REGIONS[0].tid));
        assert_eq!(
            ranking_rid(REGIONS.len() as u32),
            Some(REGIONS[REGIONS.len() - 1].tid)
        );
        assert_eq!(ranking_rid(REGIONS.len() as u32 + 1), None);
        assert_eq!(ranking_rid(gtk4::INVALID_LIST_POSITION), None);
    }

    #[test]
    fn region_dropdown_follows_regions() {
        assert_eq!(REGIONS.len(), 30);
        assert_eq!(region_rid(0), Some(1005), "动画 first");
        assert_eq!(region_rid(REGIONS.len() as u32), None);
        assert_eq!(region_rid(gtk4::INVALID_LIST_POSITION), None);
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn discover_widget_checks() {
        adw::init().expect("display");
        crate::theme::install();
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let overlay = adw::ToastOverlay::new();
        let discover = Discover::new(&client, &overlay, &cache, Rc::new(|_, _| {}), None);
        assert!(
            !discover
                .hot_filter
                .widget()
                .last_child()
                .is_some_and(|child| child.is_visible()),
            "weekly picker container starts hidden"
        );
        discover.set_narrow(true);
        assert_eq!(
            discover.hot_filter.widget().orientation(),
            gtk4::Orientation::Vertical
        );
        discover.set_narrow(false);
        assert_eq!(
            discover.hot_filter.widget().orientation(),
            gtk4::Orientation::Horizontal
        );
        // Active weekly tab: series arrival reveals both dropdown and end container.
        // Hold an in-flight ticket so `on_series` exercises UI updates offline.
        let _in_flight = discover.weekly.model.borrow_mut().begin_load();
        discover.set_state(Some(DiscoverTab::Hot), true);
        discover.hot_sub.set(Source::Weekly);
        discover.sync_active();
        discover.weekly.on_series(&[
            WeeklySeries {
                number: 300,
                subject: String::new(),
                name: "第300期".into(),
            },
            WeeklySeries {
                number: 299,
                subject: String::new(),
                name: "第299期".into(),
            },
        ]);
        let weekly_drop = &discover.weekly.weekly.as_ref().unwrap().drop;
        assert!(weekly_drop.is_visible());
        assert!(
            discover
                .hot_filter
                .widget()
                .last_child()
                .is_some_and(|child| child.is_visible())
        );
        // Switch away before selecting index 1 so `select_param` stays offline.
        discover.set_state(Some(DiscoverTab::Rank), false);
        weekly_drop.set_selected(1);
        assert!(weekly_drop.has_css_class(theme::FILTER_SET));
        assert!(weekly_drop.has_css_class(theme::WEEKLY_DROP));
        assert!(!discover.weekly.status_spinner.is_spinning());
        assert!(!discover.popular.status_spinner.is_spinning());
    }

    #[test]
    fn issue_label_falls_back_to_number() {
        let named = WeeklySeries {
            number: 400,
            subject: String::new(),
            name: "2026第400期 11.13 - 11.19".into(),
        };
        assert_eq!(issue_label(&named), "2026第400期 11.13 - 11.19");
        let bare = WeeklySeries {
            number: 7,
            subject: String::new(),
            name: " ".into(),
        };
        assert_eq!(issue_label(&bare), "第7期");
    }
}
