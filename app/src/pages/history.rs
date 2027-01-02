//! Own watch-history list: cursor-paginated cover rows with play and
//! delete, pushed from the mine overview's "观看记录" heading. Category
//! chips (全部 / 视频 / 直播 / 专栏) always stay visible and pick the cursor
//! `type` or filter search results locally. Permanent HeaderBar search submits
//! on Enter and switches to numbered `history_search`; clearing the field
//! returns to the cursor list while preserving the category. The HeaderBar menu clears the current category (confirm first)
//! and toggles "暂停记录观看历史"; while paused a banner offers "恢复".
//! The pause state is read once when the page opens.
//!
//! Loading mirrors the followings list (see `pages/follow.rs` and the
//! home-feed spec): scroll-driven pages behind the shared [`ScrollTrigger`]
//! hysteresis, idle autofill for short content, kid/input dedup, and a
//! generation counter that discards in-flight responses. No timers drive
//! anything. `hidden` does not cancel loads — covering this page with a
//! player page must not empty it.
//!
//! End detection is cursor-first when idle: an empty `list` (`ended`) or a
//! cursor that did not advance stops requests. A three-empty-batch streak
//! is the defensive fallback. Search uses empty pages or
//! `pn * PREVIEW_PS >= total`; a search empty page is the real end (do
//! not keep pulling the way later-list filters do).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use bili_api::{
    Client, HistoryCursor, HistoryItem, HistoryKind, HistoryPage as HistoryCursorPage,
    HistorySearchPage, PREVIEW_PS, PgcId, PgcRef,
};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::feed_model::{ScrollTrigger, content_shorter_than_viewport};
use crate::live::LiveSession;
use crate::runtime;
use crate::tab_open::TabOpenHooks;
use crate::vod::{self, VodRequest};
use crate::widgets::chips::group_chip;
use crate::widgets::history_card::{
    BUSY, HistoryObject, HistorySectionModel, HistorySlot, bind_history_row,
};
use crate::widgets::virtual_list_view::{HeightMode, VirtualListView};

/// Consecutive all-duplicate (or empty) batches after which pagination
/// stops. The server empty page is the primary end detector.
const MAX_EMPTY_BATCHES: u32 = 3;

/// Identifies one in-flight request so a late answer from a previous
/// generation can be discarded. Cursor mode uses `kind` + `cursor`;
/// search mode uses `page`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryTicket {
    pub generation: u32,
    pub kind: HistoryKind,
    pub cursor: HistoryCursor,
    pub page: u32,
}

/// History batch state. One request may be in flight at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryPhase {
    Idle,
    Loading,
    Failed,
}

/// Pagination state machine. The page owns the widgets; this struct owns
/// every decision, so the rules are testable without a main loop.
/// Past-the-end requests are never sent (`ended` / stalled cursor when
/// idle; empty page or `pn * ps >= total` when searching).
#[derive(Debug)]
pub struct HistoryModel {
    phase: HistoryPhase,
    cursor: HistoryCursor,
    next_page: u32,
    generation: u32,
    seen: HashSet<String>,
    /// Search-hit total from the first search response; `None` until then.
    /// Ignored in cursor mode.
    total: Option<i64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
    /// Server search keyword. Empty means the cursor list. [`Self::restart`]
    /// keeps this; write the new value first.
    keyword: String,
    /// Cursor category and local search filter. Restart keeps this; write it first.
    kind: HistoryKind,
}

impl Default for HistoryModel {
    fn default() -> Self {
        Self::new()
    }
}

impl HistoryModel {
    pub fn generation(&self) -> u32 {
        self.generation
    }

    pub fn new() -> Self {
        Self {
            phase: HistoryPhase::Idle,
            cursor: HistoryCursor::default(),
            next_page: 1,
            generation: 0,
            seen: HashSet::new(),
            total: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::with_lookahead(2.5),
            keyword: String::new(),
            kind: HistoryKind::All,
        }
    }

    pub fn keyword(&self) -> &str {
        &self.keyword
    }

    pub fn kind(&self) -> HistoryKind {
        self.kind
    }

    /// Store the cursor category / local search filter before restarting.
    pub fn set_kind(&mut self, kind: HistoryKind) {
        self.kind = kind;
    }

    /// Trim and store the search keyword. Empty restores the cursor list.
    /// Call before [`Self::restart`].
    pub fn set_keyword(&mut self, keyword: &str) {
        self.keyword = keyword.trim().to_string();
    }

    fn searching(&self) -> bool {
        !self.keyword.is_empty()
    }

    /// Search page `p` exists iff its first slot `(p-1)*ps` is below `total`.
    /// Cursor mode never uses this math.
    fn past_last_page(&self) -> bool {
        if !self.searching() {
            return false;
        }
        self.total.is_some_and(|t| {
            let t = u64::try_from(t.max(0)).unwrap_or(0);
            u64::from(self.next_page.saturating_sub(1)) * u64::from(PREVIEW_PS) >= t
        })
    }

    /// Begin loading the next page. Returns the ticket to hand back on
    /// completion, or `None` while a request is already in flight or the
    /// list is known to have ended.
    pub fn begin_load(&mut self) -> Option<HistoryTicket> {
        if self.phase == HistoryPhase::Loading || self.end {
            return None;
        }
        if self.past_last_page() {
            self.end = true;
            return None;
        }
        self.phase = HistoryPhase::Loading;
        Some(HistoryTicket {
            generation: self.generation,
            kind: self.kind,
            cursor: self.cursor.clone(),
            page: self.next_page,
        })
    }

    /// Merge a cursor page: kid (else input) dedup; an ended page, a stalled
    /// cursor, or a third consecutive all-duplicate batch marks the end.
    /// `None` means the ticket's generation no longer matches.
    pub fn loaded(
        &mut self,
        ticket: HistoryTicket,
        page: HistoryCursorPage,
    ) -> Option<Vec<HistoryItem>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = HistoryPhase::Idle;
        let cursor_stalled = !page.ended && page.next == ticket.cursor;
        if page.ended || cursor_stalled {
            self.end = true;
        } else {
            self.cursor = page.next;
        }
        Some(self.merge_items(page.items))
    }

    /// Merge a search page: kid (else input) dedup; an empty list,
    /// `pn * PREVIEW_PS >= total`, or a third consecutive all-duplicate
    /// batch marks the end. An empty search page is the real end — do not
    /// keep pulling. `None` means the ticket's generation no longer matches.
    pub fn loaded_search(
        &mut self,
        ticket: HistoryTicket,
        page: HistorySearchPage,
    ) -> Option<Vec<HistoryItem>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = HistoryPhase::Idle;
        self.total = Some(page.total);
        self.next_page = self.next_page.saturating_add(1);
        let server_empty = page.items.is_empty();
        let total = u64::try_from(page.total.max(0)).unwrap_or(0);
        let last = u64::from(ticket.page) * u64::from(PREVIEW_PS) >= total;
        let kind = self.kind;
        let fresh = self
            .merge_items(page.items)
            .into_iter()
            .filter(|item| {
                kind == HistoryKind::All
                    || kind
                        .clear_businesses()
                        .contains(&Some(item.business.as_str()))
            })
            .collect();
        self.end = self.end || last || server_empty;
        Some(fresh)
    }

    fn merge_items(&mut self, items: Vec<HistoryItem>) -> Vec<HistoryItem> {
        let mut fresh = Vec::new();
        for item in items {
            match dedup_key(&item) {
                Some(key) => {
                    if self.seen.insert(key) {
                        fresh.push(item);
                    }
                }
                None => fresh.push(item),
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        if self.empty_streak >= MAX_EMPTY_BATCHES {
            self.end = true;
        }
        fresh
    }

    /// Mark the in-flight request failed. Loading may start again. Returns
    /// `false` for a stale ticket.
    pub fn failed(&mut self, ticket: HistoryTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = HistoryPhase::Failed;
        true
    }

    /// Forget seen keys and start again at the first page / cursor.
    /// Used by search/clear so a late answer from the previous attempt
    /// cannot land in the new list. Keeps [`Self::keyword`].
    pub fn restart(&mut self) {
        self.phase = HistoryPhase::Idle;
        self.cursor = HistoryCursor::default();
        self.next_page = 1;
        self.generation = self.generation.wrapping_add(1);
        self.seen.clear();
        self.total = None;
        self.end = false;
        self.empty_streak = 0;
        self.scroll = ScrollTrigger::with_lookahead(2.5);
    }

    /// Near-bottom scroll trigger with hysteresis (see [`ScrollTrigger`]).
    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    /// Whether an unfilled viewport may pull the next page: false while a
    /// request is in flight or after the end was detected.
    pub fn can_autofill(&self) -> bool {
        !self.end && self.phase != HistoryPhase::Loading && !self.past_last_page()
    }

    pub fn end(&self) -> bool {
        self.end
    }

    pub fn is_loading(&self) -> bool {
        self.phase == HistoryPhase::Loading
    }
}

fn dedup_key(item: &HistoryItem) -> Option<String> {
    if item.kid > 0 {
        if !item.business.is_empty() {
            Some(format!("k:{}:{}", item.business, item.kid))
        } else {
            Some(format!("k:{}", item.kid))
        }
    } else if let Some(pgc) = item.pgc {
        match pgc {
            PgcId::Episode(ep) => Some(format!("p:ep:{ep}")),
            PgcId::Season(ss) => Some(format!("p:ss:{ss}")),
        }
    } else if !item.input.is_empty() {
        Some(format!("i:{}", item.input))
    } else {
        None
    }
}

fn open_guard_valid(
    current_gen: u32,
    ticket_gen: u32,
    current_switches: u64,
    ticket_switches: u64,
) -> bool {
    current_gen == ticket_gen && current_switches == ticket_switches
}

type OnRemove = Rc<dyn Fn(&HistoryObject, &str)>;
type OnActivate = Rc<dyn Fn(&HistoryObject)>;

/// Shell callbacks, connected right after construction.
#[derive(Default)]
struct Handlers {
    open_prepared: Option<Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>>,
    open_live: Option<Rc<dyn Fn(LiveSession) -> anyhow::Result<()>>>,
    /// Open the article reader (article rows).
    open_article: Option<Rc<dyn Fn(bili_api::ArticleRef)>>,
    on_activate: Option<OnActivate>,
    on_remove: Option<OnRemove>,
}

pub struct HistoryPage {
    nav_page: adw::NavigationPage,
    toasts: adw::ToastOverlay,
    client: Client,
    model: RefCell<HistoryModel>,
    pending_removes: Rc<RefCell<HashSet<String>>>,
    handlers: Rc<RefCell<Handlers>>,
    opening: Cell<bool>,
    open_gen: Cell<u32>,
    search_entry: gtk4::SearchEntry,
    chips: Vec<(gtk4::ToggleButton, HistoryKind)>,
    banner: adw::Banner,
    clear_action: gio::SimpleAction,
    pause_action: gio::SimpleAction,
    /// A clear request is in flight.
    clearing: Cell<bool>,
    stack: gtk4::Stack,
    status: adw::StatusPage,
    status_spinner: gtk4::Spinner,
    retry_btn: gtk4::Button,
    list: VirtualListView,
    items: HistorySectionModel,
    vadj: gtk4::Adjustment,
}

impl HistoryPage {
    /// Build the page and fire the first request. Every widget callback
    /// holds a weak reference: the shell's slot is the only strong owner,
    /// so popping the page finalizes the whole subtree (see the widgets
    /// spec). Loads are not cancelled on `hidden`.
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        let this = Self::build_page(client, cache, toasts, tab_open);
        this.load_page();
        this.load_paused();
        this
    }

    #[cfg(test)]
    pub(crate) fn new_offline(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
    ) -> Rc<Self> {
        Self::build_page(client, cache, toasts, None)
    }

    fn build_page(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        let header = crate::widgets::page_chrome::header_bar();
        let menu = gio::Menu::new();
        menu.append(Some("清空观看记录"), Some("history.clear"));
        menu.append(Some("暂停记录观看历史"), Some("history.pause"));
        let menu_btn = crate::theme::menu_button(&menu);
        menu_btn.set_icon_name(crate::icons::MENU);
        menu_btn.set_tooltip_text(Some("菜单"));
        menu_btn.add_css_class("flat");
        menu_btn.add_css_class(crate::theme::ICON_BTN);
        header.pack_end(&menu_btn);

        let clear_action = gio::SimpleAction::new("clear", None);
        // Disabled until the first `history_paused` answer arrives.
        let pause_action = gio::SimpleAction::new_stateful("pause", None, &false.to_variant());
        pause_action.set_enabled(false);

        let banner = adw::Banner::builder()
            .title("观看记录已暂停")
            .button_label("恢复")
            .revealed(false)
            .css_classes([crate::theme::LIBRARY_BANNER])
            .build();

        let mut chips: Vec<(gtk4::ToggleButton, HistoryKind)> = Vec::new();
        let chip_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .margin_start(16)
            .margin_end(16)
            .margin_top(8)
            .margin_bottom(8)
            .build();
        for kind in HistoryKind::ALL {
            let chip = group_chip(kind.label());
            if let Some((first, _)) = chips.first() {
                chip.set_group(Some(first));
            } else {
                chip.set_active(true);
            }
            chip_row.append(&chip);
            chips.push((chip, kind));
        }
        let chip_scroller = gtk4::ScrolledWindow::new();
        chip_scroller.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Never);
        chip_scroller.set_propagate_natural_height(true);
        chip_scroller.set_child(Some(&chip_row));
        let chip_bar = adw::Clamp::builder()
            .maximum_size(880)
            .tightening_threshold(880)
            .child(&chip_scroller)
            .build();
        chip_bar.add_css_class(crate::theme::LIBRARY_CHIP_BAR);

        let search_entry = crate::widgets::search_entry::new("搜索观看记录，回车");
        let search_clamp = crate::widgets::search_entry::clamp(&search_entry);
        search_clamp.set_valign(gtk4::Align::Center);
        header.set_title_widget(Some(&search_clamp));

        let items = HistorySectionModel::new();
        let handlers = Rc::new(RefCell::new(Handlers::default()));
        let list = build_history_list(&items, &cache, &handlers, tab_open);
        let scrolled = gtk4::ScrolledWindow::new();
        let clamp = adw::ClampScrollable::builder()
            .maximum_size(880)
            .tightening_threshold(880)
            .child(&list)
            .build();
        scrolled.set_child(Some(&clamp));
        scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        let vadj = scrolled.vadjustment().clone();

        let status_spinner = gtk4::Spinner::new();
        status_spinner.set_size_request(32, 32);
        let retry_btn = gtk4::Button::builder()
            .label("重试")
            .css_classes([crate::theme::STATUS_PILL])
            .build();
        let status = adw::StatusPage::builder()
            .title("加载中")
            .child(&status_spinner)
            .build();
        status.add_css_class(crate::theme::STATUS_PAGE);

        let stack = gtk4::Stack::new();
        stack.add_named(&scrolled, Some("list"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");

        let toolbar = crate::widgets::page_chrome::page_toolbar(
            &header,
            &[banner.upcast_ref(), chip_bar.upcast_ref()],
            stack.upcast_ref(),
        );

        let nav_page = adw::NavigationPage::with_tag(&toolbar, "观看记录", "history");

        let this = Rc::new(Self {
            nav_page,
            toasts,
            client,
            model: RefCell::new(HistoryModel::new()),
            pending_removes: Rc::default(),
            handlers,
            opening: Cell::new(false),
            open_gen: Cell::new(0),
            search_entry: search_entry.clone(),
            chips,
            banner,
            clear_action,
            pause_action,
            clearing: Cell::new(false),
            stack,
            status,
            status_spinner,
            retry_btn: retry_btn.clone(),
            list,
            items,
            vadj,
        });

        {
            let weak = Rc::downgrade(&this);
            crate::widgets::smooth_scroll::install_paginated(&scrolled, move || {
                let Some(page) = weak
                    .upgrade()
                    .filter(|page| page.stack.visible_child_name().as_deref() == Some("list"))
                else {
                    return false;
                };
                page.load_page();
                page.model.borrow().is_loading()
            });
        }

        {
            let this_weak = Rc::downgrade(&this);
            this.handlers.borrow_mut().on_activate = Some(Rc::new(move |object| {
                if let Some(this) = this_weak.upgrade() {
                    this.start_open(object.item());
                }
            }));
        }
        {
            let this_weak = Rc::downgrade(&this);
            this.handlers.borrow_mut().on_remove = Some(Rc::new(move |object, kid| {
                if let Some(this) = this_weak.upgrade() {
                    this.start_remove(object, kid);
                }
            }));
        }
        this.bind_widgets(retry_btn);
        this.bind_manage();
        this
    }

    /// Invalidate any in-flight open requests and stop loading spinners when popped.
    pub fn teardown(&self) {
        self.open_gen.set(self.open_gen.get().wrapping_add(1));
        self.opening.set(false);
        self.status_spinner.stop();
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    pub fn connect_prepared(&self, f: Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>) {
        self.handlers.borrow_mut().open_prepared = Some(f);
    }

    pub fn connect_live(&self, f: Rc<dyn Fn(LiveSession) -> anyhow::Result<()>>) {
        self.handlers.borrow_mut().open_live = Some(f);
    }

    pub fn connect_open_article(&self, f: Rc<dyn Fn(bili_api::ArticleRef)>) {
        self.handlers.borrow_mut().open_article = Some(f);
    }

    fn toast(&self, message: &str) {
        crate::toasts::show(&self.toasts, message);
    }

    fn bind_widgets(self: &Rc<Self>, retry_btn: gtk4::Button) {
        {
            let this = Rc::downgrade(self);
            self.nav_page.connect_map(move |_| {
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
            self.nav_page.connect_unmap(move |_| {
                if let Some(spinner) = spinner.upgrade() {
                    spinner.stop();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            retry_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.load_page();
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
            self.search_entry.connect_changed(move |entry| {
                if let Some(this) = this.upgrade() {
                    this.on_search_changed(&entry.text());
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

    fn on_search_activate(self: &Rc<Self>, text: &str) {
        let keyword = text.trim();
        if keyword.is_empty() {
            self.clear_search();
            return;
        }
        self.apply_search(keyword);
    }

    fn on_search_changed(self: &Rc<Self>, text: &str) {
        if !text.trim().is_empty() {
            return;
        }
        self.clear_search();
    }

    fn select_kind(self: &Rc<Self>, kind: HistoryKind) {
        {
            let mut model = self.model.borrow_mut();
            if model.kind() == kind {
                return;
            }
            model.set_kind(kind);
            model.restart();
        }
        self.reload_list();
    }

    /// Chips, the clear / pause menu actions and the paused banner.
    fn bind_manage(self: &Rc<Self>) {
        for (chip, kind) in &self.chips {
            let kind = *kind;
            let this = Rc::downgrade(self);
            chip.connect_toggled(move |btn| {
                if !btn.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.select_kind(kind);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.clear_action.connect_activate(move |_, _| {
                if let Some(this) = this.upgrade() {
                    this.prompt_clear();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.pause_action.connect_activate(move |action, _| {
                let paused = action
                    .state()
                    .and_then(|v| v.get::<bool>())
                    .unwrap_or(false);
                if let Some(this) = this.upgrade() {
                    this.start_set_paused(!paused);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.banner.connect_button_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.start_set_paused(false);
                }
            });
        }
        let group = gio::SimpleActionGroup::new();
        group.add_action(&self.clear_action);
        group.add_action(&self.pause_action);
        self.nav_page.insert_action_group("history", Some(&group));
    }

    fn apply_paused(&self, paused: bool) {
        self.pause_action.set_state(&paused.to_variant());
        self.banner.set_revealed(paused);
    }

    /// Read the server pause state once. On failure the switch stays
    /// disabled and the banner hidden.
    fn load_paused(self: &Rc<Self>) {
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.history_paused().await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(paused)) => {
                    this.apply_paused(paused);
                    this.pause_action.set_enabled(true);
                }
                Ok(Err(e)) => tracing::debug!(error = %e, "history pause state unavailable"),
                Err(e) => tracing::debug!(error = %e, "history pause state join failed"),
            }
        });
    }

    fn start_set_paused(self: &Rc<Self>, paused: bool) {
        if !self.pause_action.is_enabled() {
            return;
        }
        self.pause_action.set_enabled(false);
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result =
                runtime::spawn(async move { client.history_pause_set(paused).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.pause_action.set_enabled(true);
            match result {
                Ok(Ok(())) => {
                    this.apply_paused(paused);
                    this.toast(if paused {
                        "已暂停记录观看历史"
                    } else {
                        "已恢复记录观看历史"
                    });
                }
                Ok(Err(e)) => this.toast(&history_error_message(&e)),
                Err(e) => {
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "history pause join failed");
                }
            }
        });
    }

    fn prompt_clear(self: &Rc<Self>) {
        if self.clearing.get() {
            return;
        }
        let kind = self.model.borrow().kind();
        let this = Rc::downgrade(self);
        let window = self.nav_page.root().and_downcast::<gtk4::Window>();
        crate::pages::later::present_clear_confirm(
            window.as_ref(),
            "清空观看记录",
            &clear_confirm_body(kind),
            move || {
                if let Some(this) = this.upgrade() {
                    this.start_clear(kind);
                }
            },
        );
    }

    /// Send one `history_clear` per business of `kind`, in order. Stops at
    /// the first failure; reloads if anything was cleared.
    fn start_clear(self: &Rc<Self>, kind: HistoryKind) {
        if self.clearing.replace(true) {
            return;
        }
        self.clear_action.set_enabled(false);
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move {
                let mut cleared = 0usize;
                for business in kind.clear_businesses() {
                    if let Err(e) = client.history_clear(*business).await {
                        return (cleared, Err(e));
                    }
                    cleared += 1;
                }
                (cleared, Ok(()))
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.clearing.set(false);
            this.clear_action
                .set_enabled(this.model.borrow().keyword().is_empty());
            let cleared = match result {
                Ok((cleared, Ok(()))) => {
                    this.toast("已清空观看记录");
                    cleared
                }
                Ok((cleared, Err(e))) => {
                    this.toast(&history_error_message(&e));
                    cleared
                }
                Err(e) => {
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "history clear join failed");
                    0
                }
            };
            if cleared > 0 {
                this.model.borrow_mut().restart();
                this.reload_list();
            }
        });
    }

    fn apply_search(self: &Rc<Self>, keyword: &str) {
        {
            let mut model = self.model.borrow_mut();
            model.set_keyword(keyword);
            model.restart();
        }
        self.clear_action
            .set_enabled(!self.clearing.get() && self.model.borrow().keyword().is_empty());
        self.reload_list();
    }

    fn clear_search(self: &Rc<Self>) {
        if self.model.borrow().keyword().is_empty() {
            return;
        }
        self.apply_search("");
    }

    pub fn refresh(self: &Rc<Self>) {
        if self.opening.get() || self.clearing.get() || !self.pending_removes.borrow().is_empty() {
            return;
        }
        self.model.borrow_mut().restart();
        self.reload_list();
    }

    fn reload_list(self: &Rc<Self>) {
        self.park_focus();
        self.items.restart();
        self.vadj.set_value(0.0);
        self.load_page();
    }

    fn park_focus(&self) {
        let focus = self.nav_page.root().and_then(|root| RootExt::focus(&root));
        if focus.is_some_and(|widget| widget.is_ancestor(&self.stack)) {
            self.search_entry.grab_focus();
            self.search_entry.set_position(-1);
        }
    }

    fn load_page(self: &Rc<Self>) {
        let Some(ticket) = self.model.borrow_mut().begin_load() else {
            return;
        };
        if self.items.n_items() == 0 {
            self.show_status_loading();
        }
        let client = self.client.clone();
        let keyword = self.model.borrow().keyword().to_owned();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            if keyword.is_empty() {
                let (kind, cursor) = (ticket.kind, ticket.cursor.clone());
                let result =
                    runtime::spawn(async move { client.history(kind, &cursor).await }).await;
                let Some(this) = this.upgrade() else {
                    return;
                };
                match result {
                    Ok(Ok(page)) => this.on_loaded(ticket, page),
                    Ok(Err(ref e)) => this.on_failed(ticket, &history_error_message(e)),
                    Err(e) => this.on_failed(ticket, &format!("history join: {e}")),
                }
            } else {
                let page = ticket.page;
                let result =
                    runtime::spawn(async move { client.history_search(&keyword, page).await })
                        .await;
                let Some(this) = this.upgrade() else {
                    return;
                };
                match result {
                    Ok(Ok(page)) => this.on_loaded_search(ticket, page),
                    Ok(Err(ref e)) => this.on_failed(ticket, &history_error_message(e)),
                    Err(e) => this.on_failed(ticket, &format!("history search join: {e}")),
                }
            }
        });
    }

    fn on_loaded(self: &Rc<Self>, ticket: HistoryTicket, page: HistoryCursorPage) {
        let Some(fresh) = self.model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        self.apply_fresh(fresh);
    }

    fn on_loaded_search(self: &Rc<Self>, ticket: HistoryTicket, page: HistorySearchPage) {
        let Some(fresh) = self.model.borrow_mut().loaded_search(ticket, page) else {
            return;
        };
        self.apply_fresh(fresh);
    }

    fn apply_fresh(self: &Rc<Self>, fresh: Vec<HistoryItem>) {
        self.items
            .append_batch(fresh.into_iter().map(HistoryObject::new).collect());
        if self.items.n_items() > 0 {
            self.status_spinner.stop();
            self.stack.set_visible_child_name("list");
        } else {
            if self.model.borrow().end() {
                self.show_status_empty();
            } else {
                // A search page may contain only other categories. The status
                // view has no viewport, so fetch again without scroll autofill.
                self.load_page();
            }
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

    fn on_failed(self: &Rc<Self>, ticket: HistoryTicket, message: &str) {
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
        let adj = &self.vadj;
        let should_load =
            self.model
                .borrow_mut()
                .scroll_should_load(adj.upper(), adj.value(), adj.page_size());
        if should_load {
            self.load_page();
        }
    }

    fn autofill_if_short(self: &Rc<Self>) {
        let fill = self.model.borrow().can_autofill()
            && content_shorter_than_viewport(self.vadj.upper(), self.vadj.page_size());
        if fill {
            self.load_page();
        }
    }

    fn start_open(self: &Rc<Self>, item: &HistoryItem) {
        if let Some(pgc) = item.pgc {
            self.start_open_pgc(pgc);
            return;
        }
        if !item.playable() {
            if let Some(room) = item.live_room() {
                self.start_open_live(room);
                return;
            }
            // Confirms the article rows' business value on screen.
            tracing::debug!(
                business = %item.business,
                oid = item.oid,
                "history row is not playable"
            );
            let open = self.handlers.borrow().open_article.clone();
            match (item.article(), open) {
                (Some(article), Some(open)) => open(article),
                _ => self.toast("暂不支持"),
            }
            return;
        }
        if self.opening.replace(true) {
            return;
        }
        let ticket = self.open_gen.get();
        let switches = crate::guest_mode::switches();
        let req = VodRequest::in_app(item.input.clone());
        let this = Rc::downgrade(self);
        crate::open_timing::begin();
        let client = self.client.clone();
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { vod::prepare_on(client, &req).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.open_gen.get() == ticket {
                this.opening.set(false);
            }
            if !open_guard_valid(
                this.open_gen.get(),
                ticket,
                crate::guest_mode::switches(),
                switches,
            ) {
                return;
            }
            let handler = this.handlers.borrow().open_prepared.clone();
            match (result, handler) {
                (Ok(Ok(prepared)), Some(open)) => {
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

    fn start_open_pgc(self: &Rc<Self>, pgc: PgcId) {
        if self.opening.replace(true) {
            return;
        }
        tracing::debug!(?pgc, "opening pgc from history");
        let ticket = self.open_gen.get();
        let switches = crate::guest_mode::switches();
        let pref = vod::saved_preference();
        let intent = PgcRef {
            id: pgc,
            start: None,
        };
        let this = Rc::downgrade(self);
        crate::open_timing::begin();
        let client = self.client.clone();
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { vod::prepare_pgc_on(client, intent, pref).await })
                    .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.open_gen.get() == ticket {
                this.opening.set(false);
            }
            if !open_guard_valid(
                this.open_gen.get(),
                ticket,
                crate::guest_mode::switches(),
                switches,
            ) {
                return;
            }
            let handler = this.handlers.borrow().open_prepared.clone();
            match (result, handler) {
                (Ok(Ok(prepared)), Some(open)) => {
                    if let Err(e) = open(prepared) {
                        tracing::error!(error = %e, "cannot open player page");
                        this.toast(&format!("{e:#}"));
                    }
                }
                (Ok(Ok(_)), None) => tracing::error!("shell did not connect open_prepared"),
                (Ok(Err(e)), _) => {
                    tracing::warn!(error = %e, "pgc prepare failed");
                    this.toast(&format!("{e:#}"));
                }
                (Err(e), _) => {
                    tracing::warn!(error = %e, "pgc prepare join failed");
                    this.toast("后台任务失败");
                }
            }
        });
    }

    fn start_open_live(self: &Rc<Self>, room: i64) {
        if self.opening.replace(true) {
            return;
        }
        tracing::debug!(room, "opening live room from history");
        let ticket = self.open_gen.get();
        let switches = crate::guest_mode::switches();
        let req = VodRequest::in_app(format!("https://live.bilibili.com/{room}"));
        let this = Rc::downgrade(self);
        crate::open_timing::begin();
        let client = self.client.clone();
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { vod::prepare_input_on(client, &req).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.open_gen.get() == ticket {
                this.opening.set(false);
            }
            if !open_guard_valid(
                this.open_gen.get(),
                ticket,
                crate::guest_mode::switches(),
                switches,
            ) {
                return;
            }
            let opened = match result {
                Ok(Ok(opened)) => opened,
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "open prepare failed");
                    this.toast(&format!("{e:#}"));
                    return;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "open prepare join failed");
                    this.toast("后台任务失败");
                    return;
                }
            };
            let result = match opened {
                vod::Opened::Vod(prepared) => {
                    let handler = this.handlers.borrow().open_prepared.clone();
                    match handler {
                        Some(open) => open(*prepared),
                        None => {
                            tracing::error!("shell did not connect open_prepared");
                            return;
                        }
                    }
                }
                vod::Opened::Live(session) => {
                    let handler = this.handlers.borrow().open_live.clone();
                    match handler {
                        Some(open) => open(*session),
                        None => {
                            tracing::error!("shell did not connect open_live");
                            return;
                        }
                    }
                }
                vod::Opened::Article(article) => {
                    if let Some(open) = this.handlers.borrow().open_article.clone() {
                        open(article);
                    } else {
                        tracing::error!("shell did not connect open_article");
                    }
                    return;
                }
            };
            if let Err(e) = result {
                tracing::error!(error = %e, "cannot open live page");
                this.toast(&format!("{e:#}"));
            }
        });
    }

    fn start_remove(self: &Rc<Self>, _object: &HistoryObject, kid: &str) {
        if kid.is_empty() || self.pending_removes.borrow().contains(&kid.to_owned()) {
            return;
        }
        let Some((orig_idx, snapshot)) = (0..self.items.n_items()).find_map(|i| {
            let obj = self.items.item(i).and_downcast::<HistoryObject>()?;
            (obj.item().delete_kid().as_deref() == Some(kid)).then_some((i, obj))
        }) else {
            return;
        };
        if snapshot.busy() {
            return;
        }
        let generation = self.model.borrow().generation();
        if self.items.n_items() == 1 {
            self.park_focus();
        }
        self.items.remove_at(orig_idx);
        if orig_idx < self.items.n_items() {
            self.list.rebind_position(orig_idx);
        }
        self.pending_removes.borrow_mut().insert(kid.to_owned());
        let pending = crate::toasts::PendingRemoval::new(&self.pending_removes, kid.to_owned());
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
        let overlay = self.toasts.downgrade();
        let del_kid = kid.to_owned();
        let on_commit = move || {
            let task = runtime::spawn(async move { client.history_del(&del_kid).await });
            runtime::spawn_for_identity(async move {
                let message = match task.await {
                    Ok(Ok(())) => {
                        pending.finish();
                        return;
                    }
                    Ok(Err(e)) => history_error_message(&e),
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
        crate::toasts::show_with_undo(&self.toasts, "已删除观看记录", "撤销", on_undo, on_commit);
    }

    fn restore_removed(&self, orig_idx: u32, obj: &HistoryObject, generation: u32) {
        if self.model.borrow().generation() != generation
            || self
                .find_object(&obj.item().delete_kid().unwrap_or_default())
                .is_some()
        {
            return;
        }
        let pos = orig_idx.min(self.items.n_items());
        self.items.insert_at(pos, obj.clone());
        if pos + 1 < self.items.n_items() {
            self.list.rebind_position(pos + 1);
        }
        self.status_spinner.stop();
        self.stack.set_visible_child_name("list");
    }

    fn find_object(&self, kid: &str) -> Option<HistoryObject> {
        for i in 0..self.items.n_items() {
            if let Some(obj) = self.items.item(i).and_downcast::<HistoryObject>()
                && obj.item().delete_kid().as_deref() == Some(kid)
            {
                return Some(obj);
            }
        }
        None
    }

    #[cfg(test)]
    fn remove_kid(&self, kid: &str) {
        if let Some(i) = (0..self.items.n_items()).find(|&i| {
            self.items
                .item(i)
                .and_downcast::<HistoryObject>()
                .is_some_and(|obj| obj.item().delete_kid().as_deref() == Some(kid))
        }) {
            self.items.remove_at(i);
            if i < self.items.n_items() {
                self.list.rebind_position(i);
            }
        }
    }

    fn show_status_loading(&self) {
        self.retry_btn.set_visible(false);
        self.status.set_icon_name(None);
        self.status.set_title("加载中");
        self.status.set_description(None);
        self.status.set_child(Some(&self.status_spinner));
        if self.nav_page.is_mapped() {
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
        let title = {
            let model = self.model.borrow();
            if !model.keyword().is_empty() {
                "没有匹配的视频"
            } else {
                empty_title(model.kind())
            }
        };
        self.status.set_icon_name(Some(crate::icons::HISTORY));
        self.status.set_title(title);
        self.status.set_description(None);
        self.status.set_child(None::<&gtk4::Widget>);
        self.stack.set_visible_child_name("status");
    }
}

fn empty_title(kind: HistoryKind) -> &'static str {
    match kind {
        HistoryKind::All => "还没有观看记录",
        HistoryKind::Archive => "还没有视频观看记录",
        HistoryKind::Live => "还没有直播观看记录",
        HistoryKind::Article => "还没有专栏观看记录",
    }
}

/// Confirm text naming the category that will be cleared.
fn clear_confirm_body(kind: HistoryKind) -> String {
    match kind {
        HistoryKind::All => "将清空「全部」观看记录。".to_owned(),
        kind => format!("将清空「{}」分类下的观看记录，其他分类保留。", kind.label()),
    }
}

fn history_error_message(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::CsrfInvalid { .. } => "登录已过期，请重新登录".to_owned(),
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        bili_api::Error::NotLoggedIn => "请先登录".to_owned(),
        e => e.to_string(),
    }
}

fn build_history_list(
    items: &HistorySectionModel,
    cache: &Rc<CoverCache>,
    handlers: &Rc<RefCell<Handlers>>,
    tab_open: Option<TabOpenHooks>,
) -> VirtualListView {
    let has_tab_open = tab_open.is_some();
    let list = VirtualListView::new(
        items,
        HeightMode::Variable {
            estimated_height: 106,
        },
        true,
    );
    list.add_css_class(crate::theme::LIBRARY_LIST);
    {
        let cache = Rc::clone(cache);
        let items = items.clone();
        let remove_handlers = Rc::clone(handlers);
        list.set_factory(
            move |binding| {
                let slot = HistorySlot::new();
                if let Some(hooks) = &tab_open {
                    slot.row().set_tab_open(hooks.clone());
                }
                let handlers = Rc::clone(&remove_handlers);
                slot.row().connect_action_clicked(move |_| {
                    let Some(item) = binding.item::<HistoryObject>() else {
                        return;
                    };
                    let Some(kid) = item.item().delete_kid() else {
                        return;
                    };
                    if let Some(remove) = handlers.borrow().on_remove.clone() {
                        remove(&item, &kid);
                    }
                });
                slot
            },
            move |slot: &HistorySlot, history_object: &HistoryObject, binding| {
                let view_time = items.format_view_time(history_object.item().view_at);
                bind_history_row(history_object, slot.row(), &cache, &view_time);
                slot.row()
                    .set_bound_tab(crate::tab_open::spec_from_history_item(
                        history_object.item(),
                    ));
                let weak_row = slot.row().downgrade();
                binding.watch(
                    history_object.connect_notify_local(Some(BUSY), move |object, _| {
                        if let Some(row) = weak_row.upgrade() {
                            row.set_action_busy(object.busy());
                        }
                    }),
                );
                let header = binding
                    .position()
                    .filter(|&pos| items.is_section_start(pos))
                    .and_then(|pos| {
                        items
                            .bucket_at(pos)
                            .map(|bucket| (HistorySectionModel::section_title(bucket), pos == 0))
                    });
                slot.set_section_header(header);
            },
            HistorySlot::unbind,
        );
    }
    if has_tab_open {
        list.set_menu(|slot: &HistorySlot| slot.row().popup_tab_menu(None));
    }
    let handlers = Rc::clone(handlers);
    list.connect_activate(move |list, position| {
        let Some(item) = list.model().item(position).and_downcast::<HistoryObject>() else {
            return;
        };
        if let Some(open) = handlers.borrow().on_activate.clone() {
            open(&item);
        }
    });
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kid: i64, input: &str) -> HistoryItem {
        HistoryItem {
            title: kid.to_string(),
            cover: String::new(),
            input: input.to_owned(),
            kid,
            business: if kid > 0 {
                "archive".into()
            } else {
                String::new()
            },
            oid: kid,
            view_at: kid,
            author_name: String::new(),
            duration: 0,
            progress: 0,
            live_status: None,
            pgc: None,
        }
    }

    fn page(
        items: Vec<HistoryItem>,
        next_max: i64,
        next_view_at: i64,
        ended: bool,
    ) -> HistoryCursorPage {
        HistoryCursorPage {
            items,
            next: HistoryCursor {
                max: next_max,
                view_at: next_view_at,
                business: String::new(),
            },
            ended,
        }
    }

    fn at(t: &HistoryTicket) -> (i64, i64) {
        (t.cursor.max, t.cursor.view_at)
    }

    #[test]
    fn begin_load_uses_cursor_and_blocks_in_flight() {
        let mut m = HistoryModel::new();
        let t1 = m.begin_load().expect("idle");
        assert_eq!(at(&t1), (0, 0));
        assert!(m.begin_load().is_none(), "second begin must merge");
        m.loaded(t1.clone(), page(vec![item(1, "av1")], 11, 100, false))
            .expect("fresh generation");
        let t2 = m.begin_load().expect("idle");
        assert_eq!(at(&t2), (11, 100));
    }

    #[test]
    fn loaded_dedups_kids_across_pages() {
        let mut m = HistoryModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(
                t,
                page(
                    vec![item(1, "av1"), item(2, "av2"), item(1, "av1")],
                    2,
                    2,
                    false,
                ),
            )
            .expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.kid).collect::<Vec<_>>(), [1, 2]);
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(t, page(vec![item(2, "av2"), item(3, "av3")], 3, 3, false))
            .expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.kid).collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn missing_kid_dedups_by_input() {
        let mut m = HistoryModel::new();
        let t = m.begin_load().expect("idle");
        let a = item(0, "BV1xx411c7mD");
        let b = item(0, "BV1xx411c7mD");
        let fresh = m.loaded(t, page(vec![a, b], 1, 1, false)).expect("fresh");
        assert_eq!(fresh.len(), 1);
    }

    #[test]
    fn missing_kid_and_input_are_kept() {
        let mut m = HistoryModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(t, page(vec![item(0, ""), item(0, "")], 1, 1, false))
            .expect("fresh");
        assert_eq!(fresh.len(), 2, "no kid/input is not a shared dedup key");
    }

    #[test]
    fn empty_page_ends_and_blocks_further_requests() {
        let mut m = HistoryModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(Vec::new(), 0, 0, true)).expect("fresh");
        assert!(fresh.is_empty());
        assert!(m.end());
        assert!(m.begin_load().is_none());
        assert!(!m.can_autofill());
    }

    #[test]
    fn stalled_cursor_ends() {
        let mut m = HistoryModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(vec![item(1, "av1")], 0, 0, false))
            .expect("fresh");
        assert!(
            m.end(),
            "next cursor equal to the request cursor is the end"
        );
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn three_duplicate_batches_end() {
        let mut m = HistoryModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(vec![item(1, "av1")], 10, 10, false))
            .expect("fresh");
        for i in 2..=3 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, page(vec![item(1, "av1")], 10 + i64::from(i), 10, false))
                .expect("fresh");
            assert!(m.can_autofill(), "chain continues before three empties {i}");
        }
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(vec![item(1, "av1")], 20, 10, false))
            .expect("fresh");
        assert!(m.end(), "third duplicate batch ends");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn failed_allows_retry_of_same_cursor() {
        let mut m = HistoryModel::new();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        let t = m.begin_load().expect("idle after failure");
        assert_eq!(at(&t), (0, 0), "failed cursor is retried");
        m.loaded(t, page(vec![item(1, "av1")], 1, 1, false))
            .expect("fresh");
    }

    #[test]
    fn autofill_blocked_while_loading() {
        let mut m = HistoryModel::new();
        let t = m.begin_load().expect("idle");
        assert!(!m.can_autofill());
        m.loaded(t, page(vec![item(1, "av1")], 1, 1, false))
            .expect("fresh");
        assert!(m.can_autofill());
    }

    #[test]
    fn stale_generation_is_ignored() {
        let mut m = HistoryModel::new();
        let t = m.begin_load().expect("idle");
        let stale = HistoryTicket {
            generation: t.generation.wrapping_add(1),
            ..t
        };
        assert!(
            m.loaded(stale.clone(), page(vec![item(1, "av1")], 1, 1, false))
                .is_none()
        );
        assert!(!m.failed(stale));
    }

    #[test]
    fn kind_switch_restarts_cursor_and_keeps_kind() {
        let mut m = HistoryModel::new();
        assert_eq!(m.kind(), HistoryKind::All);
        let t = m.begin_load().expect("idle");
        assert_eq!(t.kind, HistoryKind::All);
        m.loaded(t, page(vec![item(1, "av1")], 7, 70, false))
            .expect("fresh");
        let stale = m.begin_load().expect("page 2");
        m.set_kind(HistoryKind::Live);
        m.restart();
        assert!(
            m.loaded(stale, page(vec![item(2, "av2")], 8, 80, false))
                .is_none(),
            "answer for the old category is dropped"
        );
        let t = m.begin_load().expect("live page 1");
        assert_eq!(t.kind, HistoryKind::Live);
        assert_eq!(t.cursor, HistoryCursor::default());
    }

    #[test]
    fn cursor_business_is_passed_back_and_counts_for_stall() {
        let mut m = HistoryModel::new();
        let t = m.begin_load().expect("idle");
        let mut p = page(vec![item(1, "av1")], 5, 50, false);
        p.next.business = "archive".into();
        m.loaded(t, p).expect("fresh");
        let t = m.begin_load().expect("page 2");
        assert_eq!(t.cursor.business, "archive");
        let mut same = page(vec![item(2, "av2")], 5, 50, false);
        same.next.business = "archive".into();
        m.loaded(t, same).expect("fresh");
        assert!(m.end(), "an unchanged cursor (incl. business) is the end");
    }

    #[test]
    fn clear_confirm_names_the_category() {
        assert!(clear_confirm_body(HistoryKind::All).contains("全部"));
        assert!(clear_confirm_body(HistoryKind::Archive).contains("视频"));
        assert!(clear_confirm_body(HistoryKind::Live).contains("直播"));
        assert!(clear_confirm_body(HistoryKind::Article).contains("专栏"));
    }

    fn search_page(items: Vec<HistoryItem>, total: i64) -> HistorySearchPage {
        HistorySearchPage { items, total }
    }

    #[test]
    fn search_results_respect_all_category_businesses() {
        let businesses = [
            "archive",
            "pgc",
            "cheese",
            "live",
            "article",
            "article-list",
            "unknown",
        ];
        for kind in HistoryKind::ALL {
            let mut model = HistoryModel::new();
            model.set_keyword("关键词");
            model.set_kind(kind);
            model.restart();
            let rows = businesses
                .iter()
                .enumerate()
                .map(|(i, business)| HistoryItem {
                    business: (*business).into(),
                    ..item(i as i64 + 1, "av1")
                })
                .collect();
            let ticket = model.begin_load().expect("search ticket");
            let fresh = model
                .loaded_search(ticket, search_page(rows, 7))
                .expect("fresh");
            let actual: Vec<_> = fresh.iter().map(|item| item.business.as_str()).collect();
            let expected: &[&str] = match kind {
                HistoryKind::All => &businesses,
                HistoryKind::Archive => &["archive", "pgc", "cheese"],
                HistoryKind::Live => &["live"],
                HistoryKind::Article => &["article", "article-list"],
            };
            assert_eq!(actual, expected, "search category {kind:?}");
            assert_eq!(model.keyword(), "关键词");
            assert_eq!(model.kind(), kind);
        }
    }

    #[test]
    fn category_filtered_search_pages_continue_until_a_match_or_server_end() {
        let mut model = HistoryModel::new();
        model.set_keyword("关键词");
        model.set_kind(HistoryKind::Live);
        model.restart();
        for page_number in 1..=4 {
            let ticket = model.begin_load().expect("next search page");
            assert_eq!(ticket.page, page_number);
            let fresh = model
                .loaded_search(
                    ticket,
                    search_page(vec![item(i64::from(page_number), "av1")], 100),
                )
                .expect("fresh");
            assert!(
                fresh.is_empty(),
                "archive row is outside the selected category"
            );
            assert!(
                !model.end(),
                "filtered pages must not trigger the duplicate-page limit"
            );
            assert!(model.can_autofill());
        }
        let ticket = model.begin_load().expect("last search page");
        let fresh = model
            .loaded_search(
                ticket,
                search_page(
                    vec![HistoryItem {
                        business: "live".into(),
                        ..item(5, "live:5")
                    }],
                    100,
                ),
            )
            .expect("fresh");
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].business, "live");
        assert!(model.end(), "server total still ends pagination");
    }

    #[test]
    fn switching_category_keeps_search_and_clearing_search_keeps_category() {
        let mut model = HistoryModel::new();
        model.set_keyword("关键词");
        let stale = model.begin_load().expect("old category");
        model.set_kind(HistoryKind::Article);
        model.restart();
        assert_eq!(model.keyword(), "关键词");
        assert!(
            model
                .loaded_search(stale, search_page(vec![item(1, "av1")], 1))
                .is_none()
        );
        let ticket = model.begin_load().expect("new category");
        assert_eq!(ticket.kind, HistoryKind::Article);
        assert_eq!(ticket.page, 1);
        model.set_keyword("");
        model.restart();
        let ticket = model.begin_load().expect("cursor list after clearing");
        assert_eq!(ticket.kind, HistoryKind::Article);
        assert_eq!(ticket.cursor, HistoryCursor::default());
        assert_eq!(model.kind(), HistoryKind::Article);
    }

    #[test]
    fn search_empty_page_ends_despite_huge_total() {
        let mut m = HistoryModel::new();
        m.set_keyword("稿件");
        m.restart();
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 1);
        let fresh = m
            .loaded_search(t, search_page(Vec::new(), 10_000))
            .expect("fresh");
        assert!(fresh.is_empty());
        assert!(m.end(), "search empty list is the end, not a filter skip");
        assert!(m.begin_load().is_none());
        assert!(!m.can_autofill());
    }

    #[test]
    fn search_total_prestop() {
        let mut m = HistoryModel::new();
        m.set_keyword("foo");
        m.restart();
        let t = m.begin_load().expect("idle");
        m.loaded_search(t, search_page(vec![item(1, "av1")], 20))
            .expect("fresh");
        assert!(m.end(), "pn * 20 >= total ends search");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn search_continues_until_total() {
        let mut m = HistoryModel::new();
        m.set_keyword("foo");
        m.restart();
        let t = m.begin_load().expect("page 1");
        m.loaded_search(t, search_page(vec![item(1, "av1")], 40))
            .expect("fresh");
        assert!(!m.end());
        let t = m.begin_load().expect("page 2");
        assert_eq!(t.page, 2);
        m.loaded_search(t, search_page(vec![item(2, "av2")], 40))
            .expect("fresh");
        assert!(m.end());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn clearing_keyword_resets_cursor() {
        let mut m = HistoryModel::new();
        m.set_keyword("foo");
        m.restart();
        let t = m.begin_load().expect("search");
        m.loaded_search(t, search_page(vec![item(1, "av1")], 20))
            .expect("fresh");
        m.set_keyword("");
        m.restart();
        assert!(m.keyword().is_empty());
        let t = m.begin_load().expect("cursor after clear");
        assert_eq!(at(&t), (0, 0));
        assert_eq!(t.page, 1);
        assert!(!m.end());
    }

    #[test]
    fn restart_keeps_keyword_and_increments_generation() {
        let mut m = HistoryModel::new();
        m.set_keyword("  稿件  ");
        assert_eq!(m.keyword(), "稿件");
        let t = m.begin_load().expect("idle");
        let generation = t.generation;
        m.restart();
        assert_eq!(m.keyword(), "稿件");
        let t = m.begin_load().expect("idle after restart");
        assert_eq!(t.generation, generation.wrapping_add(1));
        assert_eq!(t.page, 1);
    }

    #[test]
    fn restart_drops_stale_search_answer() {
        let mut m = HistoryModel::new();
        m.set_keyword("foo");
        let stale = m.begin_load().expect("idle");
        m.restart();
        assert!(
            m.loaded_search(stale, search_page(vec![item(1, "av1")], 20))
                .is_none()
        );
        let t = m.begin_load().expect("idle after restart");
        let fresh = m
            .loaded_search(t, search_page(vec![item(2, "av2")], 20))
            .expect("fresh");
        assert_eq!(fresh.len(), 1, "seen was cleared by restart");
        assert_eq!(fresh[0].kid, 2);
    }

    #[test]
    fn dedup_key_isolates_same_kid_across_businesses() {
        let mut m = HistoryModel::new();
        let t = m.begin_load().expect("idle");
        let archive = item(26193, "av26193");
        let pgc = HistoryItem {
            title: "百妖谱".into(),
            cover: String::new(),
            input: String::new(),
            kid: 26193,
            business: "pgc".into(),
            oid: 370908663,
            view_at: 2,
            author_name: String::new(),
            duration: 0,
            progress: 0,
            live_status: None,
            pgc: Some(PgcId::Episode(326789)),
        };
        let pgc_dup = pgc.clone();
        let pgc_no_kid_a = HistoryItem {
            kid: 0,
            ..pgc.clone()
        };
        let pgc_no_kid_b = pgc_no_kid_a.clone();
        let pgc_ss_no_kid = HistoryItem {
            kid: 0,
            pgc: Some(PgcId::Season(26193)),
            ..pgc
        };
        let fresh = m
            .loaded(
                t,
                page(
                    vec![
                        archive,
                        pgc_dup,
                        pgc_no_kid_a,
                        pgc_no_kid_b,
                        pgc_ss_no_kid,
                        item(0, ""),
                        item(0, ""),
                    ],
                    1,
                    1,
                    false,
                ),
            )
            .expect("fresh");
        assert_eq!(fresh.len(), 6);
        assert_eq!(fresh[0].business, "archive");
        assert_eq!(fresh[1].business, "pgc");
        assert_eq!(fresh[2].pgc, Some(PgcId::Episode(326789)));
        assert_eq!(fresh[3].pgc, Some(PgcId::Season(26193)));
    }

    #[test]
    fn open_guard_rejects_stale_gen_or_guest_switch() {
        assert!(open_guard_valid(3, 3, 5, 5));
        assert!(!open_guard_valid(4, 3, 5, 5));
        assert!(!open_guard_valid(3, 3, 6, 5));
    }

    #[test]
    #[ignore = "requires an X11/Wayland display (run under xvfb-run)"]
    fn history_page_widget_checks() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};

        let criticals = Arc::new(AtomicU32::new(0));
        {
            let criticals = Arc::clone(&criticals);
            glib::log_set_writer_func(move |level, fields| {
                if level == glib::LogLevel::Critical {
                    criticals.fetch_add(1, Ordering::Relaxed);
                }
                glib::log_writer_default(level, fields)
            });
        }
        use adw::prelude::*;
        adw::init().expect("display");
        crate::theme::install();
        crate::widgets::history_card::section_tests::history_section_model_merges_removes_and_clears();

        let client =
            bili_api::Client::new(bili_api::ClientConfig::default()).expect("bili-api client");
        let cache = CoverCache::new(client.clone());
        let toasts = adw::ToastOverlay::new();
        let page_ui = HistoryPage::new_offline(client.clone(), Rc::clone(&cache), toasts.clone());
        let generation = page_ui.model.borrow().generation();
        page_ui.clearing.set(true);
        page_ui.refresh();
        assert_eq!(page_ui.model.borrow().generation(), generation);
        page_ui.clearing.set(false);

        assert!(!page_ui.status_spinner.is_spinning());
        assert!(
            page_ui
                .list
                .parent()
                .expect("list parent")
                .is::<adw::ClampScrollable>()
        );
        let search_clamp = page_ui.search_entry.parent().expect("search clamp");
        assert!(search_clamp.is::<adw::Clamp>());
        assert!(
            search_clamp
                .ancestor(adw::HeaderBar::static_type())
                .is_some()
        );
        assert!(
            page_ui
                .search_entry
                .ancestor(gtk4::SearchBar::static_type())
                .is_none()
        );
        // The banner and chips remain together below the header search field.
        let chip_bar = page_ui.banner.next_sibling().expect("category bar");
        assert!(chip_bar.has_css_class(crate::theme::LIBRARY_CHIP_BAR));
        assert!(chip_bar.is_visible());

        let nav = adw::NavigationView::new();
        nav.set_animate_transitions(false);
        nav.push(page_ui.nav_page());
        let win = adw::ApplicationWindow::builder()
            .default_width(480)
            .default_height(700)
            .content(&toasts)
            .build();
        toasts.set_child(Some(&nav));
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

        let now = glib::DateTime::now_local().expect("local now").to_unix();
        let timed = |kid: i64, view_at: i64| HistoryItem {
            view_at,
            ..item(kid, &format!("av{kid}"))
        };
        // Pagination merge + head/tail/middle-merge removal + remove_all on mapped ListView.
        let t1 = page_ui.model.borrow_mut().begin_load().expect("t1");
        page_ui.on_loaded(
            t1,
            page(
                vec![timed(1, now), timed(2, now - 5 * 86_400)],
                2,
                10,
                false,
            ),
        );
        let t2 = page_ui.model.borrow_mut().begin_load().expect("t2");
        spin(20);
        page_ui.on_loaded(
            t2,
            page(vec![timed(3, now - 6 * 86_400), timed(4, now)], 4, 20, true),
        );
        spin(20);
        assert_eq!(page_ui.items.n_items(), 4);
        assert_eq!(page_ui.items.section(1), (1, 3));
        let snapshot = page_ui.find_object("archive_2").unwrap();
        page_ui.start_remove(&snapshot, "archive_2");
        assert!(page_ui.find_object("archive_2").is_none());
        let undo = crate::toasts::undo_toast_for_test(&toasts);
        undo.emit_by_name::<()>("button-clicked", &[]);
        undo.dismiss();
        assert_eq!(page_ui.items.n_items(), 4);
        assert_eq!(page_ui.items.section(1), (1, 3));
        assert!(page_ui.pending_removes.borrow().is_empty());
        spin(900);
        fn collect_section_headers(
            root: &gtk4::Widget,
            w: &gtk4::Widget,
            out: &mut Vec<(f32, String, bool)>,
        ) {
            if let Some(lbl) = w.downcast_ref::<gtk4::Label>()
                && lbl.has_css_class(crate::theme::LIBRARY_SECTION_HEADER)
                && w.is_mapped()
            {
                let y = lbl.compute_bounds(root).map_or(0.0, |b| b.y());
                out.push((
                    y,
                    lbl.label().to_string(),
                    lbl.has_css_class(crate::theme::LIBRARY_SECTION_FIRST),
                ));
            }
            let mut c = w.first_child();
            while let Some(n) = c {
                collect_section_headers(root, &n, out);
                c = n.next_sibling();
            }
        }
        let headers_in_order = |list: &VirtualListView| -> Vec<(String, bool)> {
            let mut out = Vec::new();
            let root = list.upcast_ref::<gtk4::Widget>();
            collect_section_headers(root, root, &mut out);
            out.sort_by(|a, b| a.0.total_cmp(&b.0));
            out.into_iter()
                .map(|(_, text, first)| (text, first))
                .collect()
        };
        assert_eq!(
            headers_in_order(&page_ui.list),
            vec![
                ("今天".to_owned(), true),
                ("更早".to_owned(), false),
                ("今天".to_owned(), false),
            ],
            "HistorySlot must render real section header labels in order"
        );
        // Removing head promotes the next row's section header to first; undo restores it.
        let head = page_ui.find_object("archive_1").unwrap();
        page_ui.start_remove(&head, "archive_1");
        spin(20);
        assert_eq!(
            headers_in_order(&page_ui.list),
            vec![("更早".to_owned(), true), ("今天".to_owned(), false)],
            "removing head must promote the next section header to first"
        );
        let undo_head = crate::toasts::undo_toast_for_test(&toasts);
        undo_head.emit_by_name::<()>("button-clicked", &[]);
        undo_head.dismiss();
        spin(20);
        assert_eq!(
            headers_in_order(&page_ui.list),
            vec![
                ("今天".to_owned(), true),
                ("更早".to_owned(), false),
                ("今天".to_owned(), false),
            ],
            "undoing head removal must restore section headers"
        );
        page_ui.remove_kid("archive_1");
        page_ui.remove_kid("archive_4");
        page_ui.remove_kid("archive_2");
        spin(20);
        assert_eq!(page_ui.items.n_items(), 1);
        page_ui.items.remove_all();
        spin(20);
        assert_eq!(page_ui.items.n_items(), 0);
        page_ui.model.borrow_mut().restart();
        page_ui.items.restart();

        let rows = vec![
            item(11, "av11"),
            HistoryItem {
                title: "百妖谱".into(),
                cover: String::new(),
                input: String::new(),
                kid: 26193,
                business: "pgc".into(),
                oid: 370908663,
                view_at: 20,
                author_name: String::new(),
                duration: 0,
                progress: 0,
                live_status: None,
                pgc: Some(PgcId::Episode(326789)),
            },
            HistoryItem {
                title: "作品入口".into(),
                cover: String::new(),
                input: String::new(),
                kid: 42290,
                business: "pgc".into(),
                oid: 0,
                view_at: 19,
                author_name: String::new(),
                duration: 0,
                progress: 0,
                live_status: None,
                pgc: Some(PgcId::Season(42290)),
            },
            HistoryItem {
                title: "直播间".into(),
                cover: String::new(),
                input: String::new(),
                kid: 99,
                business: "live".into(),
                oid: 23929781,
                view_at: 18,
                author_name: String::new(),
                duration: 0,
                progress: 0,
                live_status: None,
                pgc: None,
            },
            HistoryItem {
                title: "无效 PGC".into(),
                cover: String::new(),
                input: String::new(),
                kid: 0,
                business: "pgc".into(),
                oid: 333,
                view_at: 17,
                author_name: String::new(),
                duration: 0,
                progress: 0,
                live_status: None,
                pgc: None,
            },
        ];
        let t = page_ui.model.borrow_mut().begin_load().expect("t");
        page_ui.on_loaded(t, page(rows, 0, 0, true));
        spin(10);
        assert_eq!(page_ui.items.n_items(), 5);
        assert!(!page_ui.status_spinner.is_spinning());

        let pgc_obj = page_ui
            .items
            .item(1)
            .and_downcast::<HistoryObject>()
            .expect("pgc obj");
        assert_eq!(pgc_obj.item().delete_kid().as_deref(), Some("pgc_26193"));
        let invalid_obj = page_ui
            .items
            .item(4)
            .and_downcast::<HistoryObject>()
            .expect("invalid obj");
        assert!(invalid_obj.item().delete_kid().is_none());

        page_ui.opening.set(true);
        page_ui.status_spinner.start();
        let before_gen = page_ui.open_gen.get();
        page_ui.teardown();
        assert_eq!(page_ui.open_gen.get(), before_gen.wrapping_add(1));
        assert!(!page_ui.opening.get());
        assert!(!page_ui.status_spinner.is_spinning());

        let (min_w, _, _, _) = page_ui
            .nav_page()
            .child()
            .expect("child")
            .measure(gtk4::Orientation::Horizontal, -1);
        assert!(min_w <= 480, "min width {min_w} exceeds 480");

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
        run_ms(5200);
        frames.set(0);
        run_ms(2000);
        assert_eq!(frames.get(), 0, "idle HistoryPage draws nothing");
        win.close();

        // Separate 1280px window verifies the permanent 520px header search field.
        let wide_toasts = adw::ToastOverlay::new();
        let wide_page = HistoryPage::new_offline(client, cache, wide_toasts.clone());
        let wide_win = adw::ApplicationWindow::builder()
            .default_width(1280)
            .default_height(700)
            .content(&wide_toasts)
            .build();
        wide_toasts.set_child(Some(wide_page.nav_page()));
        wide_win.present();
        run_ms(100);
        assert!(wide_page.search_entry.is_mapped());
        assert_eq!(wide_page.search_entry.width(), 506);
        assert_eq!(
            wide_page.search_entry.height(),
            wide_page
                .search_entry
                .measure(gtk4::Orientation::Vertical, -1)
                .1,
            "header search keeps its natural height instead of filling a search bar"
        );
        assert!(wide_page.chips.iter().all(|(chip, _)| chip.is_mapped()));
        wide_win.close();
        assert_eq!(
            criticals.load(Ordering::Relaxed),
            0,
            "GLib logged a CRITICAL during history model mutations"
        );
    }

    #[test]
    #[ignore = "isolated Xvfb + xdotool; verifies smooth fast-scroll curve and header click blocking"]
    fn history_fast_scroll_curve_widget_checks() {
        use crate::pages::settings::tests::settle;
        use adw::prelude::*;
        use std::process::Command;

        adw::init().expect("display");
        crate::theme::install();
        let settings = gtk4::Settings::default().expect("settings");
        settings.set_gtk_enable_animations(true);

        let client =
            bili_api::Client::new(bili_api::ClientConfig::default()).expect("bili-api client");
        let cache = CoverCache::new(client.clone());
        let toasts = adw::ToastOverlay::new();
        let page_ui = HistoryPage::new_offline(client, cache, toasts.clone());
        let activations = Rc::new(Cell::new(0u32));
        {
            let count = Rc::clone(&activations);
            page_ui.handlers.borrow_mut().on_activate = Some(Rc::new(move |_| {
                count.set(count.get() + 1);
            }));
        }

        let nav = adw::NavigationView::new();
        nav.set_animate_transitions(false);
        nav.push(page_ui.nav_page());
        let title = format!("bilinux-history-scroll-{}", std::process::id());
        let win = adw::ApplicationWindow::builder()
            .title(&title)
            .default_width(1200)
            .default_height(1000)
            .content(&toasts)
            .build();
        toasts.set_child(Some(&nav));
        win.present();
        settle(150);

        let now = glib::DateTime::now_local().expect("local now").to_unix();
        let make_batch = |start: i64, count: i64| -> Vec<HistoryItem> {
            (start..start + count)
                .map(|i| {
                    let view_at = if i < 5 {
                        now - i * 60
                    } else if i < 12 {
                        now - 86_400 - i * 60
                    } else {
                        now - 5 * 86_400 - i * 60
                    };
                    let title_text = if i % 2 == 0 {
                        format!(
                            "这是一个很长会在中文环境下换行到两行的视频标题用于验证变高列表滚动曲线 #{i} 补充文字确保触发换行"
                        )
                    } else {
                        format!("短标题 #{i}")
                    };
                    HistoryItem {
                        title: title_text,
                        author_name: format!("UP主_{i}"),
                        duration: 180,
                        progress: 42,
                        view_at,
                        ..item(i + 1, &format!("av{}", i + 1))
                    }
                })
                .collect()
        };

        let t1 = page_ui.model.borrow_mut().begin_load().expect("t1");
        page_ui.on_loaded(t1, page(make_batch(0, 300), 300, now - 9999, false));
        settle(200);
        assert_eq!(page_ui.items.n_items(), 300);

        // Locate a mapped section header and confirm clicking it does not emit activate.
        fn find_header(w: &gtk4::Widget) -> Option<gtk4::Label> {
            if let Some(lbl) = w.downcast_ref::<gtk4::Label>()
                && lbl.has_css_class(crate::theme::LIBRARY_SECTION_HEADER)
                && lbl.is_mapped()
            {
                return Some(lbl.clone());
            }
            let mut c = w.first_child();
            while let Some(n) = c {
                if let Some(found) = find_header(&n) {
                    return Some(found);
                }
                c = n.next_sibling();
            }
            None
        }
        let search = Command::new("xdotool")
            .args(["search", "--name", &title])
            .output()
            .expect("xdotool search");
        assert!(search.status.success());
        let ids = String::from_utf8(search.stdout).expect("utf8");
        let id = ids.lines().next().expect("window id");
        let xdo = |args: &[&str]| {
            assert!(
                Command::new("xdotool")
                    .args(args)
                    .status()
                    .expect("xdotool")
                    .success(),
                "xdotool {args:?}"
            );
        };
        let header = find_header(page_ui.list.upcast_ref()).expect("section header");
        let hbounds = header
            .compute_bounds(&win)
            .expect("header bounds in window");
        let hx = (hbounds.x() + 24.0).round() as i32;
        let hy = (hbounds.y() + hbounds.height() * 0.5).round() as i32;
        xdo(&[
            "mousemove",
            "--window",
            id,
            &hx.to_string(),
            &hy.to_string(),
        ]);
        settle(30);
        xdo(&["click", "1"]);
        settle(60);
        assert_eq!(
            activations.get(),
            0,
            "clicking a section header must not activate a history row"
        );

        // Real continuous wheel burst with mid-scroll batch append.
        let adj = page_ui.vadj.clone();
        let prev_val = Rc::new(Cell::new(adj.value()));
        let prev_upper = Rc::new(Cell::new(adj.upper()));
        let backward_jumps = Rc::new(Cell::new(0u32));
        let upper_shrinks = Rc::new(Cell::new(0u32));
        let samples = Rc::new(Cell::new(0u32));
        let vc_id = {
            let prev = Rc::clone(&prev_val);
            let back = Rc::clone(&backward_jumps);
            let samples = Rc::clone(&samples);
            adj.connect_value_changed(move |a| {
                let v = a.value();
                let p = prev.replace(v);
                samples.set(samples.get() + 1);
                if v < p - 0.5 {
                    back.set(back.get() + 1);
                }
            })
        };
        let ch_id = {
            let prev_u = Rc::clone(&prev_upper);
            let shrinks = Rc::clone(&upper_shrinks);
            adj.connect_changed(move |a| {
                let u = a.upper();
                let p = prev_u.replace(u);
                if u < p - 0.5 {
                    shrinks.set(shrinks.get() + 1);
                }
            })
        };

        xdo(&["mousemove", "--window", id, "600", "500"]);
        settle(30);
        let mut burst = Command::new("xdotool")
            .args(["click", "--repeat", "60", "--delay", "10", "5"])
            .spawn()
            .expect("wheel burst");
        settle(250);
        let mid_ticket = page_ui.model.borrow_mut().begin_load().expect("mid ticket");
        page_ui.on_loaded(
            mid_ticket,
            page(make_batch(300, 20), 320, now - 19999, true),
        );
        settle(450);
        assert!(burst.wait().expect("wait burst").success());
        settle(400);
        adj.disconnect(vc_id);
        adj.disconnect(ch_id);

        assert!(
            adj.value() > 1500.0 && samples.get() >= 20,
            "expected smooth downward scroll, got y={} samples={}",
            adj.value(),
            samples.get()
        );
        assert_eq!(
            backward_jumps.get(),
            0,
            "fast scroll must remain monotonic downward without anchor jump-backs"
        );
        assert_eq!(
            upper_shrinks.get(),
            0,
            "estimated_height=106 must never shrink upper while scrolling down"
        );
        assert_eq!(page_ui.items.n_items(), 320);

        win.close();
    }
}
