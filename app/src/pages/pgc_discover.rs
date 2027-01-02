//! PGC channel tabs of the home destination: 番剧 (推荐 / 排行 / 番剧 / 国创)
//! and 影视 (推荐 / 排行 / 电影 / 电视剧 / 纪录片 / 综艺).
//!
//! `pages/home.rs` hosts one [`PgcDiscover`] per channel inside `home_stack`.
//! Each sub-view owns an independent `ListStore<PgcCardObject>`, virtualized
//! `GridView` (direct child of `ScrolledWindow`), scroll adjustment and model,
//! keeping content and scroll position across tab/sub-view switches. Hidden
//! lists never load; late responses with a stale generation are discarded.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use bili_api::{
    Client, PgcCardItem, PgcCategory, PgcChannel, PgcId, PgcIndexOrder, PgcIndexPage,
    PgcRecommendPage,
};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::feed_model::{GRID_MARGIN, ScrollTrigger, content_shorter_than_viewport};
use crate::runtime;
use crate::tab_open::TabOpenHooks;
use crate::theme;
use crate::watch_later::ToastSlot;
use crate::widgets::chips::group_chip;
use crate::widgets::filter_bar::{self, FilterBar};
use crate::widgets::grid_end::GridEndOverlay;
use crate::widgets::pgc_card::{PgcCard, PgcCardObject, build_pgc_grid};

const MAX_EMPTY_BATCHES: u32 = 3;

type OpenFn = Rc<dyn Fn(PgcId)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Loading,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LoadTicket<T> {
    generation: u32,
    param: T,
}

#[derive(Debug)]
struct PageTracker {
    phase: Phase,
    generation: u32,
    seen: HashSet<u64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl PageTracker {
    fn new() -> Self {
        Self {
            phase: Phase::Idle,
            generation: 0,
            seen: HashSet::new(),
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
        }
    }

    fn begin(&mut self) -> Option<u32> {
        if self.phase == Phase::Loading {
            return None;
        }
        self.phase = Phase::Loading;
        Some(self.generation)
    }

    fn merge(
        &mut self,
        generation: u32,
        items: Vec<PgcCardItem>,
        has_more: bool,
    ) -> Option<Vec<PgcCardItem>> {
        if generation != self.generation {
            return None;
        }
        self.phase = Phase::Idle;
        let mut fresh = Vec::new();
        for item in items {
            if self.seen.insert(item.season_id) {
                fresh.push(item);
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        self.end = !has_more || self.empty_streak >= MAX_EMPTY_BATCHES;
        Some(fresh)
    }

    fn failed(&mut self, generation: u32) -> bool {
        if generation != self.generation {
            return false;
        }
        self.phase = Phase::Failed;
        true
    }

    fn restart(&mut self) {
        self.phase = Phase::Idle;
        self.generation = self.generation.wrapping_add(1);
        self.seen.clear();
        self.end = false;
        self.empty_streak = 0;
        self.scroll = ScrollTrigger::new();
    }

    fn can_autofill(&self) -> bool {
        !self.end && self.phase != Phase::Loading
    }
}

/// Cursor-paginated model for `/pgc/page/pc/{bangumi|cinema}/tab`.
#[derive(Debug)]
pub(crate) struct PgcRecommendModel {
    tracker: PageTracker,
    cursor: Option<String>,
}

impl PgcRecommendModel {
    pub(crate) fn new() -> Self {
        Self {
            tracker: PageTracker::new(),
            cursor: None,
        }
    }

    fn begin_load(&mut self) -> Option<LoadTicket<Option<String>>> {
        let generation = self.tracker.begin()?;
        Some(LoadTicket {
            generation,
            param: self.cursor.clone(),
        })
    }

    fn loaded(
        &mut self,
        ticket: LoadTicket<Option<String>>,
        page: PgcRecommendPage,
    ) -> Option<Vec<PgcCardItem>> {
        let more = page.has_next && page.next_cursor.is_some();
        let fresh = self.tracker.merge(ticket.generation, page.items, more)?;
        if more {
            self.cursor = page.next_cursor;
        }
        Some(fresh)
    }

    fn failed(&mut self, ticket: &LoadTicket<Option<String>>) -> bool {
        self.tracker.failed(ticket.generation)
    }

    fn restart(&mut self) {
        self.tracker.restart();
        self.cursor = None;
    }

    fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.tracker.scroll.on_scroll(upper, value, page)
    }

    fn can_autofill(&self) -> bool {
        self.tracker.can_autofill()
    }

    fn end(&self) -> bool {
        self.tracker.end
    }
}

/// Page-numbered model for `/pgc/season/index/result`.
#[derive(Debug)]
pub(crate) struct PgcIndexModel {
    tracker: PageTracker,
    next_page: u32,
}

impl PgcIndexModel {
    pub(crate) fn new() -> Self {
        Self {
            tracker: PageTracker::new(),
            next_page: 1,
        }
    }

    fn begin_load(&mut self) -> Option<LoadTicket<u32>> {
        let generation = self.tracker.begin()?;
        Some(LoadTicket {
            generation,
            param: self.next_page,
        })
    }

    fn loaded(&mut self, ticket: LoadTicket<u32>, page: PgcIndexPage) -> Option<Vec<PgcCardItem>> {
        let fresh = self
            .tracker
            .merge(ticket.generation, page.items, page.has_next)?;
        self.next_page = self.next_page.saturating_add(1);
        Some(fresh)
    }

    fn failed(&mut self, ticket: &LoadTicket<u32>) -> bool {
        self.tracker.failed(ticket.generation)
    }

    fn restart(&mut self) {
        self.tracker.restart();
        self.next_page = 1;
    }

    fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.tracker.scroll.on_scroll(upper, value, page)
    }

    fn can_autofill(&self) -> bool {
        self.tracker.can_autofill()
    }

    fn end(&self) -> bool {
        self.tracker.end
    }
}

/// Single-shot model for `/pgc/season/rank/web/list`.
#[derive(Debug)]
pub(crate) struct PgcRankModel {
    phase: Phase,
    generation: u32,
    done: bool,
}

impl PgcRankModel {
    pub(crate) fn new() -> Self {
        Self {
            phase: Phase::Idle,
            generation: 0,
            done: false,
        }
    }

    fn begin_load(&mut self) -> Option<u32> {
        if self.phase == Phase::Loading {
            return None;
        }
        self.phase = Phase::Loading;
        Some(self.generation)
    }

    fn loaded(&mut self, generation: u32) -> bool {
        if generation != self.generation {
            return false;
        }
        self.phase = Phase::Idle;
        self.done = true;
        true
    }

    fn failed(&mut self, generation: u32) -> bool {
        if generation != self.generation {
            return false;
        }
        self.phase = Phase::Failed;
        true
    }

    fn restart(&mut self) {
        self.phase = Phase::Idle;
        self.generation = self.generation.wrapping_add(1);
        self.done = false;
    }

    fn end(&self) -> bool {
        self.done
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ListKind {
    Recommend(PgcChannel),
    Rank,
    Index(PgcCategory),
}

enum ModelKind {
    Recommend(PgcRecommendModel),
    Rank(PgcRankModel),
    Index(PgcIndexModel),
}

impl ModelKind {
    fn end(&self) -> bool {
        match self {
            Self::Recommend(m) => m.end(),
            Self::Rank(m) => m.end(),
            Self::Index(m) => m.end(),
        }
    }

    fn can_autofill(&self) -> bool {
        match self {
            Self::Recommend(m) => m.can_autofill(),
            Self::Rank(_) => false,
            Self::Index(m) => m.can_autofill(),
        }
    }

    fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        match self {
            Self::Recommend(m) => m.scroll_should_load(upper, value, page),
            Self::Rank(_) => false,
            Self::Index(m) => m.scroll_should_load(upper, value, page),
        }
    }

    fn restart(&mut self) {
        match self {
            Self::Recommend(m) => m.restart(),
            Self::Rank(m) => m.restart(),
            Self::Index(m) => m.restart(),
        }
    }

    fn loading(&self) -> bool {
        match self {
            Self::Recommend(m) => m.tracker.phase == Phase::Loading,
            Self::Rank(m) => m.phase == Phase::Loading,
            Self::Index(m) => m.tracker.phase == Phase::Loading,
        }
    }
}

fn bind_pgc_card(card: &PgcCard, object: &glib::Object, cache: &Rc<CoverCache>) {
    if let Some(object) = object.downcast_ref::<PgcCardObject>() {
        card.bind_card(object, cache);
    }
}

fn error_message(e: &bili_api::Error) -> String {
    crate::interact::common_error_text(e).map_or_else(|| e.to_string(), str::to_owned)
}

struct PgcList {
    kind: ListKind,
    client: Client,
    toasts: adw::ToastOverlay,
    toast_slot: ToastSlot,
    model: RefCell<ModelKind>,
    items: gio::ListStore,
    grid: gtk4::GridView,
    end_overlay: GridEndOverlay,
    vadj: gtk4::Adjustment,
    stack: gtk4::Stack,
    status: adw::StatusPage,
    status_spinner: gtk4::Spinner,
    retry: gtk4::Button,
    active: Cell<bool>,
    started: Cell<bool>,
    rank_category: Cell<PgcCategory>,
    open: Rc<RefCell<Option<OpenFn>>>,
}

impl PgcList {
    fn new(
        kind: ListKind,
        default_rank_category: PgcCategory,
        client: &Client,
        toasts: &adw::ToastOverlay,
        cache: &Rc<CoverCache>,
        open: &Rc<RefCell<Option<OpenFn>>>,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        let items = gio::ListStore::new::<PgcCardObject>();
        let grid = build_pgc_grid(&items, cache, bind_pgc_card, tab_open);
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
        let end_overlay = GridEndOverlay::new(&scrolled, &grid);
        let stack = gtk4::Stack::new();
        stack.add_named(end_overlay.widget(), Some("grid"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");

        let model = match kind {
            ListKind::Recommend(_) => ModelKind::Recommend(PgcRecommendModel::new()),
            ListKind::Rank => ModelKind::Rank(PgcRankModel::new()),
            ListKind::Index(_) => ModelKind::Index(PgcIndexModel::new()),
        };

        let this = Rc::new(Self {
            kind,
            client: client.clone(),
            toasts: toasts.clone(),
            toast_slot: Rc::default(),
            model: RefCell::new(model),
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
            rank_category: Cell::new(default_rank_category),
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
    }

    fn set_active(&self, active: bool) {
        self.active.set(active);
        if !active {
            self.status_spinner.stop();
        } else if self.items.n_items() == 0 && self.model.borrow().loading() {
            self.status_spinner.start();
        }
    }

    fn ensure(self: &Rc<Self>) {
        if !self.started.replace(true) {
            self.load();
        }
    }

    fn refresh(self: &Rc<Self>) {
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

    fn select_rank_category(self: &Rc<Self>, category: PgcCategory) {
        if self.rank_category.replace(category) == category {
            return;
        }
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
        // Park focus away before dropping focused grid items so GTK does not
        // leave a stale focus-child chain inside the GridView.
        if let Some(root) = self.stack.root()
            && root
                .focus()
                .is_some_and(|widget| widget.is_ancestor(&self.stack))
        {
            root.set_focus(None::<&gtk4::Widget>);
        }
        self.model.borrow_mut().restart();
        self.items.remove_all();
        self.vadj.set_value(0.0);
        self.end_overlay.set_end(false, false);
        self.started.set(false);
        self.status_spinner.stop();
        self.retry.set_visible(false);
        self.status.set_title("加载中");
        self.status.set_description(None);
        self.status.set_child(Some(&self.status_spinner));
        self.stack.set_visible_child_name("status");
    }

    fn set_sensitive(&self, sensitive: bool) {
        self.grid.set_sensitive(sensitive);
    }

    fn on_activate(&self, position: u32) {
        let Some(object) = self.items.item(position).and_downcast::<PgcCardObject>() else {
            return;
        };
        let open = self.open.borrow().clone();
        if let Some(open) = open {
            open(PgcId::Season(object.item().season_id));
        }
    }

    fn load(self: &Rc<Self>) {
        match self.kind {
            ListKind::Recommend(channel) => self.load_recommend(channel),
            ListKind::Rank => self.load_rank(),
            ListKind::Index(category) => self.load_index(category),
        }
    }

    fn load_recommend(self: &Rc<Self>, channel: PgcChannel) {
        let ticket = {
            let mut model = self.model.borrow_mut();
            let ModelKind::Recommend(rec) = &mut *model else {
                return;
            };
            rec.begin_load()
        };
        let Some(ticket) = ticket else {
            return;
        };
        if self.items.n_items() == 0 {
            self.show_loading();
        }
        let client = self.client.clone();
        let cursor = ticket.param.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                client
                    .pgc_channel_recommend(channel, cursor.as_deref())
                    .await
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_recommend_loaded(ticket, page),
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "pgc recommend failed");
                    this.on_recommend_failed(&ticket, &error_message(&e));
                }
                Err(e) => this.on_recommend_failed(&ticket, &format!("pgc recommend join: {e}")),
            }
        });
    }

    fn load_rank(self: &Rc<Self>) {
        let generation = {
            let mut model = self.model.borrow_mut();
            let ModelKind::Rank(rank) = &mut *model else {
                return;
            };
            rank.begin_load()
        };
        let Some(generation) = generation else {
            return;
        };
        if self.items.n_items() == 0 {
            self.show_loading();
        }
        let client = self.client.clone();
        let category = self.rank_category.get();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.pgc_rank(category).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(items)) => this.on_rank_loaded(generation, items),
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "pgc rank failed");
                    this.on_rank_failed(generation, &error_message(&e));
                }
                Err(e) => this.on_rank_failed(generation, &format!("pgc rank join: {e}")),
            }
        });
    }

    fn load_index(self: &Rc<Self>, category: PgcCategory) {
        let ticket = {
            let mut model = self.model.borrow_mut();
            let ModelKind::Index(idx) = &mut *model else {
                return;
            };
            idx.begin_load()
        };
        let Some(ticket) = ticket else {
            return;
        };
        if self.items.n_items() == 0 {
            self.show_loading();
        }
        let client = self.client.clone();
        let page = ticket.param;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                client.pgc_index(category, PgcIndexOrder::Play, page).await
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_index_loaded(ticket, page),
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "pgc index failed");
                    this.on_index_failed(&ticket, &error_message(&e));
                }
                Err(e) => this.on_index_failed(&ticket, &format!("pgc index join: {e}")),
            }
        });
    }

    fn on_recommend_loaded(
        self: &Rc<Self>,
        ticket: LoadTicket<Option<String>>,
        page: PgcRecommendPage,
    ) {
        let fresh = {
            let mut model = self.model.borrow_mut();
            let ModelKind::Recommend(rec) = &mut *model else {
                return;
            };
            rec.loaded(ticket, page)
        };
        if let Some(fresh) = fresh {
            self.finish_batch(fresh);
        }
    }

    fn on_index_loaded(self: &Rc<Self>, ticket: LoadTicket<u32>, page: PgcIndexPage) {
        let fresh = {
            let mut model = self.model.borrow_mut();
            let ModelKind::Index(idx) = &mut *model else {
                return;
            };
            idx.loaded(ticket, page)
        };
        if let Some(fresh) = fresh {
            self.finish_batch(fresh);
        }
    }

    fn on_rank_loaded(&self, generation: u32, items: Vec<PgcCardItem>) {
        let ok = {
            let mut model = self.model.borrow_mut();
            let ModelKind::Rank(rank) = &mut *model else {
                return;
            };
            rank.loaded(generation)
        };
        if !ok {
            return;
        }
        for item in items {
            self.items.append(&PgcCardObject::new(item));
        }
        if self.items.n_items() == 0 {
            self.show_empty();
        } else {
            self.status_spinner.stop();
            self.end_overlay
                .set_end(self.model.borrow().end(), self.items.n_items() > 0);
            self.stack.set_visible_child_name("grid");
        }
    }

    fn finish_batch(self: &Rc<Self>, fresh: Vec<PgcCardItem>) {
        for item in fresh {
            self.items.append(&PgcCardObject::new(item));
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

    fn on_recommend_failed(&self, ticket: &LoadTicket<Option<String>>, message: &str) {
        let ok = {
            let mut model = self.model.borrow_mut();
            let ModelKind::Recommend(rec) = &mut *model else {
                return;
            };
            rec.failed(ticket)
        };
        if ok {
            self.handle_failure(message);
        }
    }

    fn on_index_failed(&self, ticket: &LoadTicket<u32>, message: &str) {
        let ok = {
            let mut model = self.model.borrow_mut();
            let ModelKind::Index(idx) = &mut *model else {
                return;
            };
            idx.failed(ticket)
        };
        if ok {
            self.handle_failure(message);
        }
    }

    fn on_rank_failed(&self, generation: u32, message: &str) {
        let ok = {
            let mut model = self.model.borrow_mut();
            let ModelKind::Rank(rank) = &mut *model else {
                return;
            };
            rank.failed(generation)
        };
        if ok {
            self.handle_failure(message);
        }
    }

    fn handle_failure(&self, message: &str) {
        if self.items.n_items() == 0 {
            self.show_failed(message);
        } else if self.active.get() {
            crate::toasts::show_replacing(&self.toasts, message, &self.toast_slot);
        }
    }

    fn on_scroll(self: &Rc<Self>) {
        if !self.active.get() {
            return;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubView {
    Recommend,
    Rank,
    Category(usize),
}

impl SubView {
    fn stack_name(self) -> &'static str {
        match self {
            Self::Recommend => "recommend",
            Self::Rank => "rank",
            Self::Category(0) => "cat0",
            Self::Category(1) => "cat1",
            Self::Category(2) => "cat2",
            Self::Category(_) => "cat3",
        }
    }
}

/// One PGC channel (`Bangumi` or `Cinema`) with secondary bar and independent
/// sub-view lists.
pub struct PgcDiscover {
    root: gtk4::Box,
    stack: gtk4::Stack,
    recommend: Rc<PgcList>,
    rank: Rc<PgcList>,
    categories: Vec<(PgcCategory, Rc<PgcList>)>,
    rank_drop: gtk4::DropDown,
    filter: FilterBar,
    sub: Cell<SubView>,
    shown: Cell<bool>,
    open: Rc<RefCell<Option<OpenFn>>>,
}

impl PgcDiscover {
    pub fn new(
        channel: PgcChannel,
        client: &Client,
        toasts: &adw::ToastOverlay,
        cache: &Rc<CoverCache>,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        let open: Rc<RefCell<Option<OpenFn>>> = Rc::default();
        let cats = channel.categories();
        let default_cat = cats[0];

        let recommend = PgcList::new(
            ListKind::Recommend(channel),
            default_cat,
            client,
            toasts,
            cache,
            &open,
            tab_open.clone(),
        );
        let rank = PgcList::new(
            ListKind::Rank,
            default_cat,
            client,
            toasts,
            cache,
            &open,
            tab_open.clone(),
        );
        let categories: Vec<(PgcCategory, Rc<PgcList>)> = cats
            .iter()
            .copied()
            .map(|cat| {
                (
                    cat,
                    PgcList::new(
                        ListKind::Index(cat),
                        default_cat,
                        client,
                        toasts,
                        cache,
                        &open,
                        tab_open.clone(),
                    ),
                )
            })
            .collect();

        let stack = gtk4::Stack::new();
        stack.set_vexpand(true);
        stack.add_named(&recommend.stack, Some(SubView::Recommend.stack_name()));
        stack.add_named(&rank.stack, Some(SubView::Rank.stack_name()));
        for (idx, (_, list)) in categories.iter().enumerate() {
            stack.add_named(&list.stack, Some(SubView::Category(idx).stack_name()));
        }
        stack.set_visible_child_name(SubView::Recommend.stack_name());

        let chip_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(4)
            .build();
        let mut chip_entries: Vec<(SubView, gtk4::ToggleButton)> = Vec::new();
        let rec_chip = group_chip("推荐");
        rec_chip.set_active(true);
        chip_row.append(&rec_chip);
        chip_entries.push((SubView::Recommend, rec_chip.clone()));

        let rank_chip = group_chip("排行");
        rank_chip.set_group(Some(&rec_chip));
        chip_row.append(&rank_chip);
        chip_entries.push((SubView::Rank, rank_chip));

        for (idx, (cat, _)) in categories.iter().enumerate() {
            let chip = group_chip(cat.label());
            chip.set_group(Some(&rec_chip));
            chip_row.append(&chip);
            chip_entries.push((SubView::Category(idx), chip));
        }

        let chip_scroll = filter_bar::chip_scroller(&chip_row);

        let cat_labels: Vec<&str> = cats.iter().map(|c| c.label()).collect();
        let rank_drop = gtk4::DropDown::from_strings(&cat_labels);
        filter_bar::style_dropdown(&rank_drop);
        rank_drop.set_tooltip_text(Some("排行类别"));
        rank_drop.set_visible(false);
        let filter = FilterBar::new(&chip_scroll, Some(&rank_drop));
        filter.set_end_visible(false);

        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        root.append(filter.widget());
        root.append(&stack);

        let this = Rc::new(Self {
            root,
            stack,
            recommend,
            rank,
            categories,
            rank_drop,
            filter,
            sub: Cell::new(SubView::Recommend),
            shown: Cell::new(false),
            open,
        });

        for (sub, chip) in chip_entries {
            let weak = Rc::downgrade(&this);
            chip.connect_toggled(move |chip| {
                if !chip.is_active() {
                    return;
                }
                if let Some(this) = weak.upgrade() {
                    this.select_sub(sub);
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.rank_drop.connect_selected_notify(move |drop| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                if let Some((cat, _)) = this.categories.get(drop.selected() as usize) {
                    this.rank.select_rank_category(*cat);
                }
            });
        }
        this
    }

    pub fn widget(&self) -> &gtk4::Widget {
        self.root.upcast_ref()
    }

    pub fn connect_open(&self, f: OpenFn) {
        *self.open.borrow_mut() = Some(f);
    }

    pub fn set_shown(&self, shown: bool) {
        self.shown.set(shown);
        self.sync_active();
    }

    pub fn set_narrow(&self, narrow: bool) {
        self.filter.set_narrow(narrow);
    }

    pub fn ensure(&self) {
        if !self.shown.get() {
            return;
        }
        self.current().ensure();
    }

    pub fn refresh(&self) {
        self.current().refresh();
    }

    /// Identity switch: discard personalized recommendations and reload only if
    /// that sub-view is currently active.
    pub fn reset_recommend(&self) {
        self.recommend.reset_list();
        if self.recommend.active.get() {
            self.recommend.ensure();
        }
    }

    pub fn set_sensitive(&self, sensitive: bool) {
        for list in self.all_lists() {
            list.set_sensitive(sensitive);
        }
    }

    fn all_lists(&self) -> impl Iterator<Item = &Rc<PgcList>> {
        std::iter::once(&self.recommend)
            .chain(std::iter::once(&self.rank))
            .chain(self.categories.iter().map(|(_, l)| l))
    }

    fn current(&self) -> &Rc<PgcList> {
        match self.sub.get() {
            SubView::Recommend => &self.recommend,
            SubView::Rank => &self.rank,
            SubView::Category(idx) => self
                .categories
                .get(idx)
                .map_or(&self.recommend, |(_, list)| list),
        }
    }

    fn sync_active(&self) {
        let current = if self.shown.get() {
            Some(Rc::as_ptr(self.current()))
        } else {
            None
        };
        for list in self.all_lists() {
            list.set_active(current == Some(Rc::as_ptr(list)));
        }
        self.filter.set_end_visible(self.sub.get() == SubView::Rank);
        self.rank_drop.set_visible(self.sub.get() == SubView::Rank);
    }

    fn select_sub(&self, sub: SubView) {
        if self.sub.replace(sub) == sub {
            return;
        }
        if let Some(root) = self.stack.root()
            && root
                .focus()
                .is_some_and(|widget| widget.is_ancestor(&self.stack))
        {
            root.set_focus(None::<&gtk4::Widget>);
        }
        self.stack.set_visible_child_name(sub.stack_name());
        self.sync_active();
        self.ensure();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(season_id: u64) -> PgcCardItem {
        PgcCardItem {
            season_id,
            season_type: 1,
            title: format!("作品 {season_id}"),
            cover: String::new(),
            badge: String::new(),
            index_show: String::new(),
            subtitle: String::new(),
            score: String::new(),
            rank: None,
        }
    }

    #[test]
    fn recommend_model_tracks_cursor_dedup_and_three_empty_batches() {
        let mut m = PgcRecommendModel::new();
        let t1 = m.begin_load().expect("idle");
        assert_eq!(t1.param, None);
        assert!(m.begin_load().is_none(), "single in-flight");
        let fresh = m
            .loaded(
                t1,
                PgcRecommendPage {
                    items: vec![card(10), card(10), card(20)],
                    next_cursor: Some("16".into()),
                    has_next: true,
                },
            )
            .expect("fresh");
        assert_eq!(fresh.len(), 2);
        assert!(!m.end());

        // Duplicate batches count toward MAX_EMPTY_BATCHES = 3.
        for expected_cursor in ["16", "32", "48"] {
            let t = m.begin_load().expect("next");
            assert_eq!(t.param.as_deref(), Some(expected_cursor));
            let next_c = format!("{}", expected_cursor.parse::<u32>().unwrap() + 16);
            let f = m
                .loaded(
                    t,
                    PgcRecommendPage {
                        items: vec![card(10)],
                        next_cursor: Some(next_c),
                        has_next: true,
                    },
                )
                .expect("fresh");
            assert!(f.is_empty());
        }
        assert!(m.end(), "three consecutive empty batches end pagination");
        assert!(!m.can_autofill());

        // Restart drops late tickets and resets cursor / seen / end.
        let t_late = m.begin_load().expect("manual probe allowed");
        m.restart();
        assert!(
            m.loaded(
                t_late,
                PgcRecommendPage {
                    items: vec![card(99)],
                    next_cursor: None,
                    has_next: false,
                }
            )
            .is_none()
        );
        let t_new = m.begin_load().expect("fresh");
        assert_eq!(t_new.param, None);
        assert!(!m.end());
    }

    #[test]
    fn index_and_rank_models_handle_end_failures_and_restart() {
        let mut idx = PgcIndexModel::new();
        let t1 = idx.begin_load().expect("p1");
        assert_eq!(t1.param, 1);
        let f1 = idx
            .loaded(
                t1,
                PgcIndexPage {
                    items: vec![card(1), card(2)],
                    has_next: true,
                },
            )
            .expect("fresh");
        assert_eq!(f1.len(), 2);
        assert!(!idx.end());

        let t2 = idx.begin_load().expect("p2");
        assert_eq!(t2.param, 2);
        assert!(idx.failed(&t2));
        let retry = idx.begin_load().expect("retry p2");
        assert_eq!(retry.param, 2);
        idx.loaded(
            retry,
            PgcIndexPage {
                items: vec![card(2), card(3)],
                has_next: false,
            },
        )
        .expect("fresh");
        assert!(idx.end());

        let mut rk = PgcRankModel::new();
        let g1 = rk.begin_load().expect("rank");
        assert!(rk.begin_load().is_none());
        rk.restart();
        assert!(!rk.loaded(g1), "stale generation dropped");
        let g2 = rk.begin_load().expect("rank2");
        assert!(rk.loaded(g2));
        assert!(rk.end());
    }

    #[test]
    #[ignore = "requires an X11/Wayland display (run under xvfb-run)"]
    fn pgc_discover_widget_checks() {
        adw::init().expect("display");
        crate::theme::install();
        crate::pages::home::install_css();
        let client =
            bili_api::Client::new(bili_api::ClientConfig::default()).expect("bili-api client");
        let cache = CoverCache::new(client.clone());
        let overlay = adw::ToastOverlay::new();
        let discover = PgcDiscover::new(PgcChannel::Cinema, &client, &overlay, &cache, None);

        let win = adw::ApplicationWindow::builder()
            .default_width(480)
            .default_height(700)
            .content(&overlay)
            .build();
        overlay.set_child(Some(discover.widget()));
        win.present();

        let spin = |n: usize| {
            let ctx = glib::MainContext::default();
            for _ in 0..n {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        spin(10);

        // Hidden: ensure must not load.
        discover.set_shown(false);
        discover.ensure();
        assert!(!discover.recommend.started.get());
        assert!(!discover.rank_drop.is_visible());

        // Shown: recommend activates; switch to Rank reveals dropdown & preserves recommend.
        discover.set_shown(true);
        discover.recommend.started.set(true);
        let rec_ticket = match &mut *discover.recommend.model.borrow_mut() {
            ModelKind::Recommend(m) => m.begin_load().expect("recommend ticket"),
            _ => unreachable!(),
        };
        discover.recommend.on_recommend_loaded(
            rec_ticket,
            PgcRecommendPage {
                items: vec![card(1)],
                next_cursor: None,
                has_next: false,
            },
        );
        assert!(!discover.recommend.status_spinner.is_spinning());
        assert_eq!(
            discover.recommend.stack.visible_child_name().as_deref(),
            Some("grid")
        );
        discover.recommend.vadj.set_value(40.0);

        discover.rank.started.set(true);
        let rank_gen = match &mut *discover.rank.model.borrow_mut() {
            ModelKind::Rank(m) => m.begin_load().expect("rank generation"),
            _ => unreachable!(),
        };
        discover.rank.on_rank_loaded(rank_gen, vec![card(2)]);
        discover.select_sub(SubView::Rank);
        spin(5);
        assert!(discover.rank_drop.is_visible());
        assert!(discover.rank.active.get());
        assert!(!discover.recommend.active.get());
        assert!(!discover.rank.status_spinner.is_spinning());
        assert_eq!(discover.rank.grid.margin_bottom(), 0);
        assert!(
            discover
                .rank
                .grid
                .has_css_class(crate::theme::LIST_END_RESERVE)
        );
        discover.rank_drop.set_selected(1);
        assert!(discover.rank_drop.has_css_class(crate::theme::FILTER_SET));
        discover.rank_drop.set_selected(0);
        assert!(!discover.rank_drop.has_css_class(crate::theme::FILTER_SET));
        discover.set_narrow(true);
        assert_eq!(
            discover.filter.widget().orientation(),
            gtk4::Orientation::Vertical
        );
        discover.set_narrow(false);
        assert_eq!(
            discover.filter.widget().orientation(),
            gtk4::Orientation::Horizontal
        );

        // Switching back preserves recommend items and scroll.
        discover.select_sub(SubView::Recommend);
        spin(5);
        assert!(!discover.rank_drop.is_visible());
        assert_eq!(discover.recommend.items.n_items(), 1);
        assert!(discover.recommend.active.get());
        assert!(!discover.recommend.status_spinner.is_spinning());
        assert!(!discover.rank.status_spinner.is_spinning());

        // Idle zero-frames check on populated PGC grid.
        let ctx = glib::MainContext::default();
        let run_ms = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };
        let frames = Rc::new(Cell::new(0u32));
        {
            let frames = Rc::clone(&frames);
            win.frame_clock()
                .expect("clock")
                .connect_after_paint(move |_| frames.set(frames.get() + 1));
        }
        // GTK4's ScrolledWindow overlay scrollbar waits ~2.3 s after layout/scroll
        // changes before running a ~1 s fade-out animation (see comments.rs).
        run_ms(4500);
        frames.set(0);
        run_ms(2000);
        assert_eq!(frames.get(), 0, "idle PGC discover draws nothing");

        // Hidden reset_recommend clears items, stops spinner, and bumps generation.
        discover.set_shown(false);
        let prev_gen = match &*discover.recommend.model.borrow() {
            ModelKind::Recommend(m) => m.tracker.generation,
            _ => unreachable!(),
        };
        discover.reset_recommend();
        let next_gen = match &*discover.recommend.model.borrow() {
            ModelKind::Recommend(m) => m.tracker.generation,
            _ => unreachable!(),
        };
        assert_eq!(next_gen, prev_gen.wrapping_add(1));
        assert_eq!(discover.recommend.items.n_items(), 0);
        assert!(!discover.recommend.status_spinner.is_spinning());

        // Narrow window width fits without horizontal overflow.
        let (min_w, _, _, _) = discover.widget().measure(gtk4::Orientation::Horizontal, -1);
        assert!(
            min_w <= 480,
            "min width {min_w} exceeds 480px narrow window"
        );
        win.close();
    }
}
