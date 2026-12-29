//! Own watch-later list: paginated cover rows with play and remove,
//! pushed from the mine overview's "稍后待看" heading. No groups.
//!
//! Loading mirrors the followings list (see `pages/follow.rs` and the
//! home-feed spec): scroll-driven pages behind the shared [`ScrollTrigger`]
//! hysteresis, idle autofill for short content, aid dedup, and a
//! generation counter that discards in-flight responses. No timers drive
//! anything. `hidden` does not cancel loads — covering this page with a
//! player page must not empty it.
//!
//! End detection is total-first: `data.count` from the first response tells
//! the last page, so requests never run past the end. An empty `list` and a
//! three-all-duplicate streak are defensive fallbacks. Title search and
//! watching/finished filters run after each page; a page whose rows are
//! all dropped is not the end. HeaderBar search submits on Enter.
//! The HeaderBar "清除" menu has "清除已看完" (scans the full server list
//! then one multi-aid `toview_del`) and "清空全部" (destructive confirm,
//! then `toview_clear`).
//! The HeaderBar 「播放全部」 queues the videos the current chip and
//! search keep and opens the first (`crate::play_queue`).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use bili_api::{Client, TOVIEW_PS, ToviewItem, ToviewPage, ToviewWatchState};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::feed_model::{ScrollTrigger, content_shorter_than_viewport};
use crate::play_queue::{self, PlayQueue, QUEUE_MAX};
use crate::runtime;
use crate::tab_open::TabOpenHooks;
use crate::vod::{self, VodRequest};
use crate::widgets::chips::group_chip;
use crate::widgets::later_card::{BUSY, LaterObject, bind_later_row};
use crate::widgets::library_row::LibraryRow;

/// Consecutive all-duplicate batches after which pagination stops. The
/// total precheck is the primary end detector. Filtered-empty pages do
/// not count toward this streak.
const MAX_EMPTY_BATCHES: u32 = 3;

/// Local list filter. Unseen rows (`progress == 0`) only appear in [`Self::All`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LaterFilter {
    #[default]
    All,
    Watching,
    Finished,
}

/// Identifies one in-flight page request so a late answer from a previous
/// generation can be discarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LaterTicket {
    pub generation: u32,
    pub page: u32,
}

/// Watch-later batch state. One request may be in flight at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaterPhase {
    Idle,
    Loading,
    Failed,
}

/// Pagination state machine. The page owns the widgets; this struct owns
/// every decision, so the rules are testable without a main loop.
/// Past-the-end requests are never sent (`count` math and `end`).
#[derive(Debug)]
pub struct LaterModel {
    phase: LaterPhase,
    next_page: u32,
    generation: u32,
    seen: HashSet<i64>,
    /// Total item count from the first response; `None` until then
    /// (the first request always goes out).
    total: Option<i64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
    /// Title substring (trimmed). Empty means no keyword filter.
    /// [`Self::restart`] keeps this; write the new value first.
    keyword: String,
    filter: LaterFilter,
}

impl Default for LaterModel {
    fn default() -> Self {
        Self::new()
    }
}

impl LaterModel {
    pub fn new() -> Self {
        Self {
            phase: LaterPhase::Idle,
            next_page: 1,
            generation: 0,
            seen: HashSet::new(),
            total: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
            keyword: String::new(),
            filter: LaterFilter::All,
        }
    }

    pub fn keyword(&self) -> &str {
        &self.keyword
    }

    pub fn filter(&self) -> LaterFilter {
        self.filter
    }

    /// Bumped by [`Self::restart`]; 「播放全部」 drops a queue fetched for
    /// an older view.
    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// Trim and store the title substring. Empty restores an unfiltered
    /// title match. Call before [`Self::restart`].
    pub fn set_keyword(&mut self, keyword: &str) {
        self.keyword = keyword.trim().to_string();
    }

    /// Store the watch-state filter. Call before [`Self::restart`].
    pub fn set_filter(&mut self, filter: LaterFilter) {
        self.filter = filter;
    }

    fn keep(&self, item: &ToviewItem) -> bool {
        if !self.keyword.is_empty() {
            let title = item.title.to_lowercase();
            let needle = self.keyword.to_lowercase();
            if !title.contains(&needle) {
                return false;
            }
        }
        match self.filter {
            LaterFilter::All => true,
            LaterFilter::Watching => item.watch_state() == ToviewWatchState::Watching,
            LaterFilter::Finished => item.watch_state() == ToviewWatchState::Finished,
        }
    }

    /// Page `p` exists iff its first slot `(p-1)*ps` is below `total`.
    fn past_last_page(&self) -> bool {
        self.total.is_some_and(|t| {
            let t = u64::try_from(t.max(0)).unwrap_or(0);
            u64::from(self.next_page.saturating_sub(1)) * u64::from(TOVIEW_PS) >= t
        })
    }

    /// Begin loading the next page. Returns the ticket to hand back on
    /// completion, or `None` while a request is already in flight or the
    /// list is known to have ended (never request past the end).
    pub fn begin_load(&mut self) -> Option<LaterTicket> {
        if self.phase == LaterPhase::Loading || self.end {
            return None;
        }
        if self.past_last_page() {
            self.end = true;
            return None;
        }
        self.phase = LaterPhase::Loading;
        Some(LaterTicket {
            generation: self.generation,
            page: self.next_page,
        })
    }

    /// Merge a page: aid dedup (`aid == 0` is kept, not keyed), then
    /// keyword / watch-state filter. The total math, an empty server
    /// `list`, or a third consecutive all-duplicate batch marks the end.
    /// A page whose new rows are all filtered out is not the end.
    /// `None` means the ticket's generation no longer matches.
    pub fn loaded(&mut self, ticket: LaterTicket, page: ToviewPage) -> Option<Vec<ToviewItem>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = LaterPhase::Idle;
        self.total = Some(page.count);
        self.next_page = self.next_page.saturating_add(1);
        let server_empty = page.items.is_empty();
        let mut fresh = Vec::new();
        let mut new_keys = 0u32;
        for item in page.items {
            let is_new = if item.aid > 0 {
                self.seen.insert(item.aid)
            } else {
                true
            };
            if !is_new {
                continue;
            }
            new_keys = new_keys.saturating_add(1);
            if self.keep(&item) {
                fresh.push(item);
            }
        }
        if new_keys == 0 && !server_empty {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        let total = u64::try_from(page.count.max(0)).unwrap_or(0);
        let last = u64::from(ticket.page) * u64::from(TOVIEW_PS) >= total;
        self.end = last || server_empty || self.empty_streak >= MAX_EMPTY_BATCHES;
        Some(fresh)
    }

    /// Mark the in-flight request failed. Loading may start again. Returns
    /// `false` for a stale ticket.
    pub fn failed(&mut self, ticket: LaterTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = LaterPhase::Failed;
        true
    }

    /// Forget seen aids and start again at page 1. Used by search, chip
    /// switches, clear-watched, and retry so a late answer from the
    /// previous attempt cannot land in the new list. Keeps [`Self::keyword`]
    /// and [`Self::filter`].
    pub fn restart(&mut self) {
        self.phase = LaterPhase::Idle;
        self.next_page = 1;
        self.generation = self.generation.wrapping_add(1);
        self.seen.clear();
        self.total = None;
        self.end = false;
        self.empty_streak = 0;
        self.scroll = ScrollTrigger::new();
    }

    /// Near-bottom scroll trigger with hysteresis (see [`ScrollTrigger`]).
    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    /// Whether an unfilled viewport may pull the next page: false while a
    /// request is in flight or after the end was detected.
    pub fn can_autofill(&self) -> bool {
        !self.end && self.phase != LaterPhase::Loading && !self.past_last_page()
    }

    pub fn end(&self) -> bool {
        self.end
    }

    pub fn total_count(&self) -> Option<i64> {
        self.total
    }

    pub fn note_restored(&mut self) {
        if let Some(total) = &mut self.total {
            *total = total.saturating_add(1);
        }
    }

    pub fn note_removed(&mut self) {
        if let Some(total) = &mut self.total {
            *total = (*total - 1).max(0);
        }
    }
}

type OnRemove = Rc<dyn Fn(&LaterObject, i64)>;
type OnActivate = Rc<dyn Fn(&LaterObject)>;

/// Shell callbacks, connected right after construction.
#[derive(Default)]
struct Handlers {
    open_prepared: Option<Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>>,
    on_activate: Option<OnActivate>,
    on_remove: Option<OnRemove>,
}

pub struct LaterPage {
    nav_page: adw::NavigationPage,
    toasts: adw::ToastOverlay,
    client: Client,
    model: RefCell<LaterModel>,
    pending_removes: Rc<RefCell<HashSet<i64>>>,
    handlers: Rc<RefCell<Handlers>>,
    opening: Cell<bool>,
    writing: Cell<bool>,
    search_bar: gtk4::SearchBar,
    search_entry: gtk4::SearchEntry,
    search_btn: gtk4::ToggleButton,
    clear_btn: gtk4::MenuButton,
    play_all_btn: gtk4::Button,
    /// 「正在准备播放列表…」 while 「播放全部」 fetches and prepares.
    play_all_toast: RefCell<Option<adw::Toast>>,
    chip_all: gtk4::ToggleButton,
    chip_watching: gtk4::ToggleButton,
    chip_finished: gtk4::ToggleButton,
    count_label: gtk4::Label,
    stack: gtk4::Stack,
    status: adw::StatusPage,
    status_spinner: gtk4::Spinner,
    retry_btn: gtk4::Button,
    items: gio::ListStore,
    #[cfg(test)]
    list: gtk4::ListView,
    vadj: gtk4::Adjustment,
}

/// A page popped while 「播放全部」 still runs must not leave the
/// persistent 「正在准备播放列表…」 toast behind (the futures only hold weak
/// references and stop when the page is gone).
impl Drop for LaterPage {
    fn drop(&mut self) {
        if let Some(toast) = self.play_all_toast.get_mut().take() {
            toast.dismiss();
        }
    }
}

impl LaterPage {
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
        let page = Self::build_page(client, cache, toasts, tab_open);
        page.load_page();
        page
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
        crate::theme::install();
        let header = crate::widgets::page_chrome::header_bar();
        header.set_title_widget(Some(&gtk4::Label::new(Some("稍后再看"))));
        let clear_menu = gio::Menu::new();
        clear_menu.append(Some("清除已看完"), Some("later.clear-finished"));
        clear_menu.append(Some("清空全部"), Some("later.clear-all"));
        let clear_btn = crate::theme::menu_button(&clear_menu);
        clear_btn.set_label("清除");
        clear_btn.set_always_show_arrow(true);
        clear_btn.add_css_class("flat");
        let search_btn = gtk4::ToggleButton::builder()
            .icon_name(crate::icons::SEARCH)
            .tooltip_text("搜索")
            .css_classes(["flat", crate::theme::ICON_BTN])
            .build();
        let play_all_btn = gtk4::Button::builder()
            .label("播放全部")
            .css_classes(["flat"])
            .build();
        header.pack_end(&search_btn);
        header.pack_end(&clear_btn);
        header.pack_end(&play_all_btn);

        let search_entry = gtk4::SearchEntry::builder()
            .placeholder_text("搜索稍后再看")
            .hexpand(true)
            .max_width_chars(80)
            .css_classes([crate::theme::LIBRARY_SEARCH])
            .build();
        let search_clamp = adw::Clamp::builder()
            .maximum_size(520)
            .tightening_threshold(520)
            .hexpand(true)
            .child(&search_entry)
            .build();
        let search_bar = gtk4::SearchBar::builder()
            .show_close_button(true)
            .css_classes([crate::theme::LIBRARY_SEARCHBAR])
            .child(&search_clamp)
            .build();
        search_bar.connect_entry(&search_entry);

        let chip_all = group_chip("全部");
        chip_all.set_active(true);
        let chip_watching = group_chip("正在看");
        chip_watching.set_group(Some(&chip_all));
        let chip_finished = group_chip("已看完");
        chip_finished.set_group(Some(&chip_all));
        let chip_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .margin_start(16)
            .margin_end(16)
            .margin_top(8)
            .margin_bottom(8)
            .build();
        chip_row.append(&chip_all);
        chip_row.append(&chip_watching);
        chip_row.append(&chip_finished);
        chip_row.append(&gtk4::Box::builder().hexpand(true).build());
        let count_label = gtk4::Label::builder()
            .css_classes(["caption", "dim-label"])
            .visible(false)
            .build();
        chip_row.append(&count_label);
        let chip_bar = gtk4::ScrolledWindow::new();
        chip_bar.set_policy(gtk4::PolicyType::Automatic, gtk4::PolicyType::Never);
        chip_bar.set_propagate_natural_height(true);
        chip_bar.set_child(Some(&chip_row));
        let chip_clamp = adw::Clamp::builder()
            .maximum_size(880)
            .tightening_threshold(880)
            .child(&chip_bar)
            .build();
        chip_clamp.add_css_class(crate::theme::LIBRARY_CHIP_BAR);

        let items = gio::ListStore::new::<LaterObject>();
        let handlers = Rc::new(RefCell::new(Handlers::default()));
        let list = build_later_list(&items, &cache, &handlers, tab_open);
        list.set_single_click_activate(true);
        list.add_css_class(crate::theme::LIBRARY_LIST);
        let clamp = adw::ClampScrollable::builder()
            .maximum_size(880)
            .tightening_threshold(880)
            .child(&list)
            .build();
        let scrolled = gtk4::ScrolledWindow::new();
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
            &[search_bar.upcast_ref(), chip_clamp.upcast_ref()],
            stack.upcast_ref(),
        );

        let nav_page = adw::NavigationPage::with_tag(&toolbar, "稍后再看", "later");
        search_bar.set_key_capture_widget(Some(&nav_page));

        let this = Rc::new(Self {
            nav_page,
            toasts,
            client,
            model: RefCell::new(LaterModel::new()),
            pending_removes: Rc::default(),
            handlers,
            opening: Cell::new(false),
            writing: Cell::new(false),
            search_bar: search_bar.clone(),
            search_entry: search_entry.clone(),
            search_btn: search_btn.clone(),
            clear_btn: clear_btn.clone(),
            play_all_btn: play_all_btn.clone(),
            play_all_toast: RefCell::new(None),
            chip_all: chip_all.clone(),
            chip_watching: chip_watching.clone(),
            chip_finished: chip_finished.clone(),
            count_label,
            stack,
            status,
            status_spinner,
            retry_btn: retry_btn.clone(),
            items,
            #[cfg(test)]
            list,
            vadj,
        });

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
            this.handlers.borrow_mut().on_remove = Some(Rc::new(move |object, aid| {
                if let Some(this) = this_weak.upgrade() {
                    this.start_remove(object, aid);
                }
            }));
        }
        this.bind_widgets(retry_btn, search_btn);
        this
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    pub fn teardown(&self) {
        self.status_spinner.stop();
    }

    pub fn connect_prepared(&self, f: Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>) {
        self.handlers.borrow_mut().open_prepared = Some(f);
    }

    fn toast(&self, message: &str) {
        crate::toasts::show(&self.toasts, message);
    }

    fn bind_widgets(self: &Rc<Self>, retry_btn: gtk4::Button, search_btn: gtk4::ToggleButton) {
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
                    this.retry();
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
            search_btn.connect_toggled(move |btn| {
                if let Some(this) = this.upgrade() {
                    this.search_bar.set_search_mode(btn.is_active());
                }
            });
        }
        {
            let group = gio::SimpleActionGroup::new();
            let finished = gio::SimpleAction::new("clear-finished", None);
            let this = Rc::downgrade(self);
            finished.connect_activate(move |_, _| {
                if let Some(this) = this.upgrade() {
                    this.prompt_clear_finished();
                }
            });
            group.add_action(&finished);
            let all = gio::SimpleAction::new("clear-all", None);
            let this = Rc::downgrade(self);
            all.connect_activate(move |_, _| {
                if let Some(this) = this.upgrade() {
                    this.prompt_clear_all();
                }
            });
            group.add_action(&all);
            self.nav_page.insert_action_group("later", Some(&group));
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
            self.search_bar
                .connect_search_mode_enabled_notify(move |bar| {
                    if let Some(this) = this.upgrade() {
                        let enabled = bar.is_search_mode();
                        if this.search_btn.is_active() != enabled {
                            this.search_btn.set_active(enabled);
                        }
                        this.on_search_mode(enabled);
                    }
                });
        }
        bind_chip(&self.chip_all, LaterFilter::All, self);
        bind_chip(&self.chip_watching, LaterFilter::Watching, self);
        bind_chip(&self.chip_finished, LaterFilter::Finished, self);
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

    fn retry(self: &Rc<Self>) {
        if self.writing.get() {
            return;
        }
        self.model.borrow_mut().restart();
        self.reload_list();
    }

    fn on_search_activate(self: &Rc<Self>, text: &str) {
        if self.writing.get() {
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
        if self.writing.get() {
            return;
        }
        if !text.trim().is_empty() {
            return;
        }
        self.clear_search();
    }

    fn on_search_mode(self: &Rc<Self>, enabled: bool) {
        if self.writing.get() {
            return;
        }
        if enabled {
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

    fn select_filter(self: &Rc<Self>, filter: LaterFilter) {
        if self.writing.get() {
            return;
        }
        if self.model.borrow().filter() == filter {
            return;
        }
        {
            let mut model = self.model.borrow_mut();
            model.set_filter(filter);
            model.restart();
        }
        self.reload_list();
    }

    fn reload_list(self: &Rc<Self>) {
        self.park_focus();
        self.count_label.set_visible(false);
        self.items.remove_all();
        self.vadj.set_value(0.0);
        self.load_page();
    }

    fn load_page(self: &Rc<Self>) {
        if self.writing.get() {
            return;
        }
        let Some(ticket) = self.model.borrow_mut().begin_load() else {
            return;
        };
        if self.items.n_items() == 0 {
            self.show_status_loading();
        }
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.toview(ticket.page).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_loaded(ticket, page),
                Ok(Err(ref e)) => this.on_failed(ticket, &later_error_message(e)),
                Err(e) => this.on_failed(ticket, &format!("toview join: {e}")),
            }
        });
    }

    fn on_loaded(self: &Rc<Self>, ticket: LaterTicket, page: ToviewPage) {
        let Some(fresh) = self.model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        for item in fresh {
            self.items.append(&LaterObject::new(item));
        }
        self.sync_count();
        if self.items.n_items() == 0 {
            if self.model.borrow().end() {
                self.show_status_empty();
            } else {
                // Filter dropped the whole page. The status page has no
                // viewport (`page_size == 0`), so `autofill_if_short` cannot
                // run; keep pulling until count-end or a row survives.
                self.load_page();
            }
            return;
        }
        self.status_spinner.stop();
        self.stack.set_visible_child_name("list");
        if self.model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short();
                }
            });
        }
    }

    fn on_failed(self: &Rc<Self>, ticket: LaterTicket, message: &str) {
        if !self.model.borrow_mut().failed(ticket) {
            return;
        }
        if self.items.n_items() == 0 {
            self.show_status_failed(message);
        } else {
            self.toast(message);
        }
    }

    fn sync_count(&self) {
        let model = self.model.borrow();
        let unfiltered = model.keyword().is_empty() && model.filter() == LaterFilter::All;
        let count = if unfiltered {
            model.total_count()
        } else if model.end() {
            Some(i64::from(self.items.n_items()))
        } else {
            None
        };
        if let Some(count) = count {
            self.count_label.set_label(&format!("{count} 条"));
            self.count_label.set_visible(true);
        } else {
            self.count_label.set_visible(false);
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

    fn start_open(self: &Rc<Self>, item: &ToviewItem) {
        if !item.playable() {
            self.toast("暂不支持");
            return;
        }
        if self.opening.replace(true) {
            return;
        }
        self.launch(item.input.clone(), None);
    }

    /// 「播放全部」: every page of the list through the current chip and
    /// title search (same filter and stop rules as the list), then item 0
    /// opens with the queue. A changed view (chip, search, clear, retry)
    /// drops the result.
    fn start_play_all(self: &Rc<Self>) {
        if self.writing.get() || self.opening.replace(true) {
            return;
        }
        self.play_all_btn.set_sensitive(false);
        *self.play_all_toast.borrow_mut() = Some(crate::toasts::show_persistent(
            &self.toasts,
            "正在准备播放列表…",
        ));
        let (generation, keyword, filter) = {
            let model = self.model.borrow();
            (
                model.generation(),
                model.keyword().to_owned(),
                model.filter(),
            )
        };
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { collect_later(&client, &keyword, filter).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            let items = match result {
                Ok(Ok(items)) => items,
                Ok(Err(e)) => {
                    this.end_open();
                    this.toast(&later_error_message(&e));
                    return;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "later play-all join failed");
                    this.end_open();
                    this.toast("后台任务失败");
                    return;
                }
            };
            if this.model.borrow().generation() != generation {
                tracing::debug!("later play-all: view changed, queue dropped");
                this.end_open();
                return;
            }
            let Some(queue) = PlayQueue::new("稍后再看", play_queue::from_later(&items)) else {
                this.end_open();
                this.toast("没有可播放的视频");
                return;
            };
            tracing::debug!(items = queue.items.len(), "later play-all queue built");
            let first = queue.items[0].bvid.clone();
            this.launch(first, Some((queue, generation)));
        });
    }

    /// Prepares `input` and hands it to the shell (with `queue` for
    /// 「播放全部」, built for list generation `.1`; a view change during
    /// prepare drops it). The caller has set `opening`.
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

    /// An open (single or 「播放全部」) settled: clear `opening`, drop the
    /// preparing toast and re-enable 「播放全部」 (unless a write runs).
    fn end_open(&self) {
        self.opening.set(false);
        if let Some(toast) = self.play_all_toast.borrow_mut().take() {
            toast.dismiss();
        }
        self.play_all_btn.set_sensitive(!self.writing.get());
    }

    fn start_remove(self: &Rc<Self>, _object: &LaterObject, aid: i64) {
        if aid <= 0 || self.pending_removes.borrow().contains(&aid) {
            return;
        }
        let Some((orig_idx, snapshot)) = (0..self.items.n_items()).find_map(|i| {
            let obj = self.items.item(i).and_downcast::<LaterObject>()?;
            (obj.item().aid == aid).then_some((i, obj))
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
        self.remove_aid(aid);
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
        let overlay = self.toasts.downgrade();
        let on_commit = move || {
            let task = runtime::spawn(async move { client.toview_del(aid).await });
            runtime::spawn_for_identity(async move {
                let message = match task.await {
                    Ok(Ok(())) => {
                        pending.finish();
                        return;
                    }
                    Ok(Err(e)) => later_error_message(&e),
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
        crate::toasts::show_with_undo(&self.toasts, "已从稍后再看移除", "撤销", on_undo, on_commit);
    }

    fn restore_removed(&self, orig_idx: u32, obj: &LaterObject, generation: u32) {
        if self.model.borrow().generation() != generation
            || self.find_object(obj.item().aid).is_some()
        {
            return;
        }
        self.items.insert(orig_idx.min(self.items.n_items()), obj);
        self.model.borrow_mut().note_restored();
        self.sync_count();
        self.status_spinner.stop();
        self.stack.set_visible_child_name("list");
    }

    fn find_object(&self, aid: i64) -> Option<LaterObject> {
        for i in 0..self.items.n_items() {
            if let Some(obj) = self.items.item(i).and_downcast::<LaterObject>()
                && obj.item().aid == aid
            {
                return Some(obj);
            }
        }
        None
    }

    fn window(&self) -> Option<gtk4::Window> {
        self.nav_page.root().and_downcast::<gtk4::Window>()
    }

    fn remove_aid(&self, aid: i64) {
        for i in 0..self.items.n_items() {
            if self
                .items
                .item(i)
                .and_downcast::<LaterObject>()
                .is_some_and(|obj| obj.item().aid == aid)
            {
                self.items.remove(i);
                self.model.borrow_mut().note_removed();
                self.sync_count();
                break;
            }
        }
    }

    fn park_focus(&self) {
        let focus = self.nav_page.root().and_then(|root| RootExt::focus(&root));
        if focus.is_some_and(|widget| widget.is_ancestor(&self.stack)) {
            if self.search_bar.is_search_mode() {
                self.search_entry.grab_focus();
                self.search_entry.set_position(-1);
            } else {
                self.search_btn.grab_focus();
            }
        }
    }

    fn set_writing(&self, writing: bool) {
        self.writing.set(writing);
        self.clear_btn.set_sensitive(!writing);
        self.play_all_btn
            .set_sensitive(!writing && !self.opening.get());
        self.search_btn.set_sensitive(!writing);
        self.search_bar.set_sensitive(!writing);
        self.chip_all.set_sensitive(!writing);
        self.chip_watching.set_sensitive(!writing);
        self.chip_finished.set_sensitive(!writing);
        self.retry_btn.set_sensitive(!writing);
    }

    fn prompt_clear_finished(self: &Rc<Self>) {
        if self.writing.get() {
            return;
        }
        let this = Rc::downgrade(self);
        present_clear_confirm(
            self.window().as_ref(),
            "清除已看完",
            "将从稍后再看中移除所有已看完的视频。正在看和未看的条目会保留。",
            move || {
                if let Some(this) = this.upgrade() {
                    this.start_clear_finished();
                }
            },
        );
    }

    fn prompt_clear_all(self: &Rc<Self>) {
        if self.writing.get() {
            return;
        }
        let this = Rc::downgrade(self);
        present_clear_confirm(
            self.window().as_ref(),
            "清空全部",
            "将清空稍后再看列表里的所有视频，包括正在看和未看的条目。",
            move || {
                if let Some(this) = this.upgrade() {
                    this.start_clear_all();
                }
            },
        );
    }

    /// `toview_clear`: success restarts into the (now empty) list; failure
    /// toasts and leaves the list as it was.
    fn start_clear_all(self: &Rc<Self>) {
        if self.writing.get() {
            return;
        }
        self.set_writing(true);
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move { client.toview_clear().await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.set_writing(false);
            match result {
                Ok(Ok(())) => {
                    this.toast("已清空稍后再看");
                    this.model.borrow_mut().restart();
                    this.reload_list();
                }
                Ok(Err(e)) => this.toast(&later_error_message(&e)),
                Err(e) => {
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "toview clear join failed");
                }
            }
        });
    }

    fn start_clear_finished(self: &Rc<Self>) {
        if self.writing.get() {
            return;
        }
        self.set_writing(true);
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move { clear_finished(&client).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(ClearOutcome::Empty)) => {
                    this.set_writing(false);
                    this.toast("没有已看完的视频");
                }
                Ok(Ok(ClearOutcome::Deleted)) => {
                    this.set_writing(false);
                    this.model.borrow_mut().restart();
                    this.reload_list();
                }
                Ok(Err(e)) => {
                    this.set_writing(false);
                    this.toast(&later_error_message(&e));
                }
                Err(e) => {
                    this.set_writing(false);
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "toview clear finished join failed");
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
                match model.filter() {
                    LaterFilter::All => "稍后再看是空的",
                    LaterFilter::Watching => "没有正在看的视频",
                    LaterFilter::Finished => "没有已看完的视频",
                }
            }
        };
        self.status.set_icon_name(Some(crate::icons::HISTORY));
        self.status.set_title(title);
        self.status.set_description(None);
        self.status.set_child(None::<&gtk4::Widget>);
        self.stack.set_visible_child_name("status");
    }
}

fn later_error_message(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::CsrfInvalid { .. } => "登录已过期，请重新登录".to_owned(),
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        bili_api::Error::NotLoggedIn => "请先登录".to_owned(),
        e => e.to_string(),
    }
}

fn bind_chip(chip: &gtk4::ToggleButton, filter: LaterFilter, page: &Rc<LaterPage>) {
    let this = Rc::downgrade(page);
    chip.connect_toggled(move |btn| {
        if !btn.is_active() {
            return;
        }
        if let Some(this) = this.upgrade() {
            this.select_filter(filter);
        }
    });
}

enum ClearOutcome {
    Empty,
    Deleted,
}

/// Every row of the list through the current chip and title search for
/// 「播放全部」, through a fresh [`LaterModel`] (same filter and stop rules
/// as the list). Stops early once more than [`QUEUE_MAX`] rows are
/// queueable (the queue cuts at the limit).
async fn collect_later(
    client: &Client,
    keyword: &str,
    filter: LaterFilter,
) -> bili_api::Result<Vec<ToviewItem>> {
    let mut model = LaterModel::new();
    model.set_keyword(keyword);
    model.set_filter(filter);
    let mut out = Vec::new();
    let mut queueable = 0usize;
    while let Some(ticket) = model.begin_load() {
        let page = client.toview(ticket.page).await?;
        let Some(fresh) = model.loaded(ticket, page) else {
            break;
        };
        queueable += fresh
            .iter()
            .filter(|item| play_queue::later_queueable(item))
            .count();
        out.extend(fresh);
        if queueable > QUEUE_MAX {
            break;
        }
    }
    Ok(out)
}

async fn clear_finished(client: &Client) -> bili_api::Result<ClearOutcome> {
    let mut page = 1u32;
    let mut aids = Vec::new();
    let mut seen = HashSet::new();
    loop {
        let result = client.toview(page).await?;
        for item in &result.items {
            if item.aid > 0
                && item.watch_state() == ToviewWatchState::Finished
                && seen.insert(item.aid)
            {
                aids.push(item.aid);
            }
        }
        if result.items.is_empty() {
            break;
        }
        let total = u64::try_from(result.count.max(0)).unwrap_or(0);
        if u64::from(page) * u64::from(TOVIEW_PS) >= total {
            break;
        }
        let Some(next) = page.checked_add(1) else {
            break;
        };
        page = next;
    }
    if aids.is_empty() {
        return Ok(ClearOutcome::Empty);
    }
    client.toview_del_many(&aids).await?;
    Ok(ClearOutcome::Deleted)
}

pub(crate) fn present_clear_confirm(
    parent: Option<&impl glib::object::IsA<gtk4::Window>>,
    heading: &str,
    body: &str,
    on_clear: impl Fn() + 'static,
) {
    crate::confirm_dialog::present_confirm(
        parent,
        crate::confirm_dialog::ConfirmSpec {
            heading,
            body,
            warning: Some(crate::confirm_dialog::IRREVERSIBLE_NOTE),
            confirm_id: "clear",
            confirm_label: "清除",
            tone: crate::confirm_dialog::ConfirmTone::DestructiveFill,
        },
        on_clear,
    );
}

fn build_later_list(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    handlers: &Rc<RefCell<Handlers>>,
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
            let weak_item = list_item.downgrade();
            watch_later_busy(list_item, BUSY);
            {
                let handlers = Rc::clone(&handlers);
                row.connect_action_clicked(move |_| {
                    let Some(list_item) = weak_item.upgrade() else {
                        return;
                    };
                    let Some(item) = list_item.item().and_downcast::<LaterObject>() else {
                        return;
                    };
                    if let Some(remove) = handlers.borrow().on_remove.clone()
                        && item.item().aid > 0
                    {
                        remove(&item, item.item().aid);
                    }
                });
            }
            list_item.set_child(Some(&row));
        }
    });
    {
        let cache = Rc::clone(cache);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let Some(row) = list_item.child().and_downcast::<LibraryRow>() else {
                return;
            };
            let Some(later_object) = list_item.item().and_downcast::<LaterObject>() else {
                return;
            };
            bind_later_row(&later_object, &row, &cache);
            row.set_bound_tab(crate::tab_open::spec_from_toview_item(later_object.item()));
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
    let list = gtk4::ListView::new(Some(selection), Some(factory));
    if has_tab_open {
        crate::tab_open::install_list_menu_keys::<LibraryRow>(&list, |row| {
            row.popup_tab_menu(None);
        });
    }
    let handlers = Rc::clone(handlers);
    list.connect_activate(move |list, position| {
        let Some(item) = list
            .model()
            .and_then(|model| model.item(position))
            .and_downcast::<LaterObject>()
        else {
            return;
        };
        if let Some(open) = handlers.borrow().on_activate.clone() {
            open(&item);
        }
    });
    list
}

fn watch_later_busy(list_item: &gtk4::ListItem, property: &str) {
    let weak = list_item.downgrade();
    gtk4::ListItem::this_expression("item")
        .chain_property::<LaterObject>(property)
        .watch(Some(list_item), move || {
            let Some(list_item) = weak.upgrade() else {
                return;
            };
            if let (Some(row), Some(object)) = (
                list_item.child().and_downcast::<LibraryRow>(),
                list_item.item().and_downcast::<LaterObject>(),
            ) {
                row.set_action_busy(object.busy());
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn later_page_widget_checks() {
        use adw::prelude::*;
        gtk4::init().expect("display");
        adw::init().expect("adw");
        crate::theme::install();

        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("API client");
        let cache = CoverCache::new(client.clone());
        let object = LaterObject::new(ToviewItem {
            title: "title".into(),
            cover: String::new(),
            input: String::new(),
            aid: 7,
            owner_name: "owner".into(),
            add_at: 0,
            progress: 50,
            duration: 100,
        });
        let row = LibraryRow::new();
        bind_later_row(&object, &row, &cache);
        assert!(row.has_css_class(crate::theme::LIBRARY_ROW));
        assert_eq!(row.test_captions().sub1.text(), "owner");
        assert!(row.test_captions().sub2.text().starts_with("看到 0:50"));
        let progress = row.test_progress_bar();
        assert!(progress.is_visible());
        assert!((progress.fraction() - 0.5).abs() < 0.001);
        assert_eq!(row.test_cover_overlay().overflow(), gtk4::Overflow::Hidden);
        let text_box = row
            .first_child()
            .and_then(|child| child.next_sibling())
            .and_then(|child| child.next_sibling())
            .and_downcast::<gtk4::Box>()
            .expect("row text box");
        assert_eq!(text_box.valign(), gtk4::Align::Start);
        assert_eq!(text_box.margin_top(), 2);
        row.set_type_badge_with_icon(Some(crate::icons::VIDEO), Some("直播"), false);
        assert!(row.test_captions().type_badge.is_visible());
        assert_eq!(row.test_captions().type_badge_icon.pixel_size(), 12);
        object.set_busy(true);
        assert!(object.busy());
        row.unbind();
        assert!(!progress.is_visible());
        assert_eq!(progress.fraction(), 0.0);
        assert!(!row.test_captions().type_badge.is_visible());
        assert!(!row.test_captions().type_badge_icon.is_visible());

        // Mounted LaterPage checks: ListView + ClampScrollable(880), SearchBar(520),
        // action button isolation, park_focus, teardown, and 2000ms idle 0-frame.
        let page = LaterPage::new_offline(client, cache, adw::ToastOverlay::new());
        page.show_status_loading();
        assert!(
            !page.status_spinner.is_spinning(),
            "unmapped spinner stays stopped"
        );
        assert!(
            page.list
                .parent()
                .is_some_and(|p| p.is::<adw::ClampScrollable>())
        );
        assert!(page.list.is_single_click_activate());
        assert!(page.list.has_css_class(crate::theme::LIBRARY_LIST));
        assert!(
            page.search_bar
                .child()
                .is_some_and(|c| c.is::<adw::Clamp>()),
            "SearchBar wraps adw::Clamp(520)"
        );

        let win = gtk4::Window::builder()
            .default_width(1280)
            .default_height(700)
            .child(page.nav_page())
            .build();
        win.present();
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
        run_ms(100);

        assert!(
            page.status_spinner.is_spinning(),
            "mapped loading spinner starts"
        );
        page.teardown();
        assert!(!page.status_spinner.is_spinning(), "teardown stops spinner");

        page.search_btn.set_active(true);
        run_ms(200);
        assert!(page.search_bar.is_search_mode());
        assert_eq!(page.search_entry.width(), 506);
        page.search_bar.set_search_mode(false);
        run_ms(150);
        assert!(!page.search_btn.is_active());

        let ticket = page.model.borrow_mut().begin_load().expect("ticket");
        page.on_loaded(
            ticket,
            bili_api::ToviewPage {
                items: vec![
                    ToviewItem {
                        title: "第一条".into(),
                        cover: String::new(),
                        input: "BV1xx411c7mD".into(),
                        aid: 11,
                        owner_name: "UP1".into(),
                        add_at: 1_700_000_000,
                        progress: 45,
                        duration: 90,
                    },
                    ToviewItem {
                        title: "第二条".into(),
                        cover: String::new(),
                        input: "BV1yy411c7mD".into(),
                        aid: 12,
                        owner_name: "UP2".into(),
                        add_at: 1_700_000_000,
                        progress: -1,
                        duration: 90,
                    },
                ],
                count: 2,
            },
        );
        run_ms(100);
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("list"));
        assert!(!page.status_spinner.is_spinning());
        assert_eq!(page.count_label.label(), "2 条");

        let snapshot = page.find_object(11).unwrap();
        page.start_remove(&snapshot, 11);
        assert!(page.find_object(11).is_none());
        assert_eq!(page.count_label.label(), "1 条");
        assert!(page.pending_removes.borrow().contains(&11));
        let undo = crate::toasts::undo_toast_for_test(&page.toasts);
        assert!(undo.custom_title().is_some());
        undo.emit_by_name::<()>("button-clicked", &[]);
        undo.dismiss();
        assert!(page.pending_removes.borrow().is_empty());
        assert_eq!(
            page.items
                .item(0)
                .and_downcast::<LaterObject>()
                .unwrap()
                .item()
                .aid,
            11
        );
        assert_eq!(page.count_label.label(), "2 条");
        run_ms(100);

        let removed = Rc::new(Cell::new(0u32));
        let activated = Rc::new(Cell::new(0u32));
        {
            let removed = Rc::clone(&removed);
            page.handlers.borrow_mut().on_remove = Some(Rc::new(move |_, _| {
                removed.set(removed.get() + 1);
            }));
            let activated = Rc::clone(&activated);
            page.handlers.borrow_mut().on_activate = Some(Rc::new(move |_| {
                activated.set(activated.get() + 1);
            }));
        }
        fn find_row(w: &gtk4::Widget) -> Option<LibraryRow> {
            if let Some(r) = w.downcast_ref::<LibraryRow>() {
                return Some(r.clone());
            }
            let mut c = w.first_child();
            while let Some(n) = c {
                if let Some(found) = find_row(&n) {
                    return Some(found);
                }
                c = n.next_sibling();
            }
            None
        }
        let first_row = find_row(page.list.upcast_ref()).expect("bound LibraryRow");
        // GTK4 `height()` is content-box: 90 + padding (8 + 8) = 106 px row height.
        assert_eq!(first_row.height(), 90);
        assert_eq!(first_row.parent().expect("list item").height(), 106);
        first_row.test_parts().2.emit_clicked();
        run_ms(40);
        assert_eq!(removed.get(), 1);
        assert_eq!(
            activated.get(),
            0,
            "trailing remove button must not activate row"
        );

        // Park focus when reloading / removing the last item, and verify count decrements.
        first_row.parent().expect("list item").grab_focus();
        run_ms(20);
        page.remove_aid(11);
        assert_eq!(page.count_label.label(), "1 条");
        page.remove_aid(12);
        assert_eq!(page.count_label.label(), "0 条");
        run_ms(40);
        assert!(!GtkWindowExt::focus(&win).is_some_and(|f| f.is_ancestor(&page.stack)));

        // Re-populate and measure 2000ms idle 0 frames.
        page.items.append(&LaterObject::new(item(99)));
        page.stack.set_visible_child_name("list");
        page.search_btn.grab_focus();
        run_ms(500);
        let frames = Rc::new(Cell::new(0u32));
        if let Some(clock) = win.frame_clock() {
            let frames = Rc::clone(&frames);
            clock.connect_after_paint(move |_| {
                frames.set(frames.get() + 1);
            });
        }
        frames.set(0);
        run_ms(2000);
        assert_eq!(frames.get(), 0, "idle LaterPage draws nothing");
        win.close();
    }

    fn item(aid: i64) -> ToviewItem {
        item_at(aid, 0, 0, &aid.to_string())
    }

    fn item_at(aid: i64, progress: i64, duration: i64, title: &str) -> ToviewItem {
        ToviewItem {
            title: title.to_owned(),
            cover: String::new(),
            input: if aid > 0 {
                format!("av{aid}")
            } else {
                String::new()
            },
            aid,
            owner_name: String::new(),
            add_at: 0,
            progress,
            duration,
        }
    }

    fn page(count: i64, aids: &[i64]) -> ToviewPage {
        ToviewPage {
            items: aids.iter().copied().map(item).collect(),
            count,
        }
    }

    fn page_items(count: i64, items: Vec<ToviewItem>) -> ToviewPage {
        ToviewPage { items, count }
    }

    #[test]
    fn begin_load_pages_and_blocks_in_flight() {
        let mut m = LaterModel::new();
        let t1 = m.begin_load().expect("idle");
        assert_eq!(t1.page, 1);
        assert!(m.begin_load().is_none(), "second begin must merge");
        m.loaded(t1, page(41, &[1])).expect("fresh generation");
        let t2 = m.begin_load().expect("idle");
        assert_eq!(t2.page, 2);
    }

    #[test]
    fn loaded_dedups_aids_across_pages() {
        let mut m = LaterModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(41, &[1, 2, 1])).expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.aid).collect::<Vec<_>>(), [1, 2]);
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(41, &[2, 3])).expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.aid).collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn zero_aid_rows_are_kept() {
        let mut m = LaterModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(2, &[0, 0])).expect("fresh");
        assert_eq!(fresh.len(), 2, "aid 0 is not a dedup key");
    }

    #[test]
    fn total_ends_the_list_and_blocks_requests_past_it() {
        // total=41, ps=20: pages 1..=3 exist; after page 3 nothing follows.
        let mut m = LaterModel::new();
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
        assert!(
            m.begin_load().is_none(),
            "total says nothing exists past the last page"
        );
    }

    #[test]
    fn zero_total_ends_after_first_page() {
        let mut m = LaterModel::new();
        let t = m.begin_load().expect("first page always loads");
        let fresh = m.loaded(t, page(0, &[])).expect("fresh");
        assert!(fresh.is_empty());
        assert!(m.end(), "total 0: nothing to load");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn exact_multiple_total_ends_on_last_page() {
        // total=40, ps=20: page 2 is the last (2*20 >= 40).
        let mut m = LaterModel::new();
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
        let mut m = LaterModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(100, &[])).expect("fresh");
        assert!(m.end(), "empty list is the end");
        assert!(
            m.begin_load().is_none(),
            "must not probe past an empty page"
        );
    }

    #[test]
    fn three_duplicate_batches_end() {
        let mut m = LaterModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(i64::MAX, &[1])).expect("fresh");
        for i in 2..=3 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, page(i64::MAX, &[1])).expect("fresh");
            assert!(m.can_autofill(), "chain continues before three empties {i}");
        }
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(i64::MAX, &[1])).expect("fresh");
        assert!(m.end(), "third duplicate batch ends");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn failed_allows_retry_of_same_page() {
        let mut m = LaterModel::new();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        let t = m.begin_load().expect("idle after failure");
        assert_eq!(t.page, 1, "failed page is retried");
        m.loaded(t, page(20, &[1])).expect("fresh");
    }

    #[test]
    fn autofill_blocked_while_loading() {
        let mut m = LaterModel::new();
        let t = m.begin_load().expect("idle");
        assert!(!m.can_autofill());
        m.loaded(t, page(40, &[1])).expect("fresh");
        assert!(m.can_autofill());
    }

    #[test]
    fn filtered_empty_page_is_not_end() {
        let mut m = LaterModel::new();
        m.set_filter(LaterFilter::Finished);
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(41, &[1, 2, 3])).expect("fresh");
        assert!(fresh.is_empty());
        assert!(!m.end(), "filtered empty is not the server end");
        assert!(m.can_autofill());
        let t = m.begin_load().expect("page 2");
        assert_eq!(t.page, 2);
    }

    #[test]
    fn filtered_still_ends_on_count() {
        let mut m = LaterModel::new();
        m.set_filter(LaterFilter::Finished);
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(20, &[1])).expect("fresh");
        assert!(m.end(), "1*20 >= 20");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn three_filtered_pages_do_not_end_while_count_remains() {
        let mut m = LaterModel::new();
        m.set_filter(LaterFilter::Finished);
        for p in 1..=3 {
            let t = m.begin_load().expect("page exists");
            m.loaded(t, page(100, &[i64::from(p)])).expect("fresh");
            assert!(
                !m.end(),
                "filtered empty must not trip the duplicate streak"
            );
            assert!(m.can_autofill());
        }
    }

    #[test]
    fn watching_filter_drops_unseen_and_finished() {
        let mut m = LaterModel::new();
        m.set_filter(LaterFilter::Watching);
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(
                t,
                page_items(
                    20,
                    vec![
                        item_at(1, 0, 100, "unseen"),
                        item_at(2, 10, 100, "watching"),
                        item_at(3, -1, 100, "finished"),
                        item_at(4, 100, 100, "done"),
                    ],
                ),
            )
            .expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.aid).collect::<Vec<_>>(), [2]);
    }

    #[test]
    fn finished_filter_drops_unseen_and_watching() {
        let mut m = LaterModel::new();
        m.set_filter(LaterFilter::Finished);
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(
                t,
                page_items(
                    20,
                    vec![
                        item_at(1, 0, 100, "unseen"),
                        item_at(2, 10, 100, "watching"),
                        item_at(3, -1, 100, "finished"),
                        item_at(4, 100, 100, "done"),
                    ],
                ),
            )
            .expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.aid).collect::<Vec<_>>(), [3, 4]);
    }

    #[test]
    fn keyword_stacks_on_filter() {
        let mut m = LaterModel::new();
        m.set_filter(LaterFilter::Watching);
        m.set_keyword("foo");
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(
                t,
                page_items(
                    20,
                    vec![
                        item_at(1, 10, 100, "foo watching"),
                        item_at(2, 10, 100, "other watching"),
                        item_at(3, -1, 100, "foo finished"),
                    ],
                ),
            )
            .expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.aid).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn keyword_filters_title_case_insensitive() {
        let mut m = LaterModel::new();
        m.set_keyword("Foo");
        let t = m.begin_load().expect("idle");
        let fresh = m
            .loaded(
                t,
                page_items(
                    20,
                    vec![item_at(1, 0, 0, "a FOO bar"), item_at(2, 0, 0, "miss")],
                ),
            )
            .expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.aid).collect::<Vec<_>>(), [1]);
    }

    #[test]
    fn clearing_keyword_keeps_filter() {
        let mut m = LaterModel::new();
        m.set_filter(LaterFilter::Watching);
        m.set_keyword("foo");
        m.set_keyword("");
        m.restart();
        assert!(m.keyword().is_empty());
        assert_eq!(m.filter(), LaterFilter::Watching);
    }

    #[test]
    fn restart_keeps_keyword_and_increments_generation() {
        let mut m = LaterModel::new();
        m.set_keyword("  稿件  ");
        let t = m.begin_load().expect("idle");
        assert_eq!(t.generation, 0);
        m.restart();
        assert_eq!(m.keyword(), "稿件");
        let t = m.begin_load().expect("idle after restart");
        assert_eq!(t.generation, 1);
        assert_eq!(t.page, 1);
        assert!(!m.end());
    }

    #[test]
    fn restart_drops_stale_in_flight_answer() {
        let mut m = LaterModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(40, &[1])).expect("fresh");
        let stale = m.begin_load().expect("idle");
        m.restart();
        assert!(m.loaded(stale, page(40, &[99])).is_none(), "stale dropped");
        assert!(!m.failed(stale));
        let t = m.begin_load().expect("idle after restart");
        assert_eq!(t.page, 1);
        let again = m.loaded(t, page(40, &[1])).expect("fresh");
        assert_eq!(again.len(), 1, "seen was cleared by restart");
    }
}
