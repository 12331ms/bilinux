//! Own followings list: paginated UP rows, pushed from the mine overview's
//! following count. The group-chip bar filters the list to one follow tag
//! ("全部" keeps the unfiltered followings endpoint) and ends in 管理分组
//! (create / rename / delete, see `follow_dialogs`). Each row's menu sets
//! the user's groups (special follow included) or unfollows. The HeaderBar
//! search (Enter submits) lists `followings/search` matches over all
//! followings; clearing it returns to the chosen group.
//!
//! Loading mirrors the space upload list (see `pages/space.rs` and the
//! home-feed spec): scroll-driven pages behind the shared [`ScrollTrigger`]
//! hysteresis, idle autofill for short content, global mid dedup, and a
//! generation counter that discards in-flight responses. Switching groups
//! calls [`FollowModel::restart`]. No timers drive anything. `hidden` does
//! not cancel loads — covering this page with a space page must not empty
//! it.
//!
//! End detection is total-first: `data.total` from the first response tells
//! the last page, so requests never run past the end. An empty `list` and a
//! three-empty-batch streak are defensive fallbacks.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use bili_api::{Client, FOLLOWINGS_PS, FollowAct, FollowTag, FollowUser};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::feed_model::{ScrollTrigger, content_shorter_than_viewport};
use crate::follow_dialogs::{self, FollowDialogHost, TagsListener};
use crate::runtime;
use crate::theme;
use crate::widgets::chips::group_chip_with_count;
use crate::widgets::follow_card::{FollowCard, FollowObject};
use crate::widgets::grid_end::GridEndOverlay;

const CLAMP_MAX: i32 = 880;

/// Consecutive all-duplicate (or empty) batches after which pagination
/// stops. The total precheck is the primary end detector.
const MAX_EMPTY_BATCHES: u32 = 3;

/// Identifies one in-flight page request so a `restart()` during flight can
/// discard the late answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FollowTicket {
    pub generation: u32,
    pub page: u32,
}

/// Followings batch state. One request may be in flight at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowPhase {
    Idle,
    Loading,
    Failed,
}

/// Which followings endpoint the current list is drawn from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FollowSource {
    All,
    Tag(i64),
    /// `followings/search` over all followings (trimmed, non-empty).
    Search(String),
}

/// The chosen group (`base`, never `Search`) plus an optional search that
/// temporarily replaces it. Clearing the search returns to `base`.
#[derive(Debug)]
struct SourceState {
    base: FollowSource,
    search: Option<String>,
}

impl SourceState {
    fn new() -> Self {
        Self {
            base: FollowSource::All,
            search: None,
        }
    }

    fn current(&self) -> FollowSource {
        match &self.search {
            Some(keyword) => FollowSource::Search(keyword.clone()),
            None => self.base.clone(),
        }
    }

    fn searching(&self) -> bool {
        self.search.is_some()
    }

    fn base_tag(&self) -> Option<i64> {
        match self.base {
            FollowSource::Tag(id) => Some(id),
            _ => None,
        }
    }

    /// Pick a group (`All` / `Tag`). Ignored while searching (the chips
    /// are insensitive then). True when the list must restart.
    fn select(&mut self, source: FollowSource) -> bool {
        if matches!(source, FollowSource::Search(_)) || self.searching() || self.base == source {
            return false;
        }
        self.base = source;
        true
    }

    /// Start or change a search. True when the list must restart.
    fn start_search(&mut self, keyword: &str) -> bool {
        let keyword = keyword.trim();
        if keyword.is_empty() {
            return self.clear_search();
        }
        if self.search.as_deref() == Some(keyword) {
            return false;
        }
        self.search = Some(keyword.to_owned());
        true
    }

    /// Back to the group chosen before the search. True when the list must
    /// restart.
    fn clear_search(&mut self) -> bool {
        self.search.take().is_some()
    }

    /// A fresh group list arrived: a chosen group that no longer exists
    /// falls back to `All`. True when the visible list must restart (not
    /// while a search is shown; it returns to `All` later).
    fn retain_tags(&mut self, ids: &[i64]) -> bool {
        match self.base {
            FollowSource::Tag(id) if !ids.contains(&id) => {
                self.base = FollowSource::All;
                !self.searching()
            }
            _ => false,
        }
    }
}

/// Whether a user whose group set became `tags` still belongs in the
/// group view `tag`. On Bilibili, the default group (0) holds users
/// without any custom group (`id > 0`), including users who are only in
/// special follow (`-10`).
fn still_in_tag(tag: i64, tags: &[i64]) -> bool {
    if tag == bili_api::FOLLOW_TAG_DEFAULT {
        !tags.iter().any(|&id| bili_api::is_custom_follow_tag(id))
    } else {
        tags.contains(&tag)
    }
}

/// Clamp the undo re-insertion index to the current list length.
fn clamped_insert_index(original_index: u32, current_len: u32) -> u32 {
    original_index.min(current_len)
}

/// Whether the custom group `(id, name)` mapping changed between two
/// `follow_tags` responses. Row group labels depend only on custom tag ids
/// and names, never on member counts or server ordering.
fn custom_tag_names_changed(old: &[FollowTag], new: &[FollowTag]) -> bool {
    fn custom_pairs(tags: &[FollowTag]) -> Vec<(i64, &str)> {
        let mut pairs: Vec<(i64, &str)> = tags
            .iter()
            .filter(|t| bili_api::is_custom_follow_tag(t.id))
            .map(|t| (t.id, t.name.as_str()))
            .collect();
        pairs.sort_unstable();
        pairs
    }
    custom_pairs(old) != custom_pairs(new)
}

/// Captured state of a pending unfollow so clicking 「撤销」 (or rolling back
/// after a failed delayed commit) can restore the original `FollowObject`
/// (groups and special star intact) at its original index when the list
/// generation has not changed.
#[derive(Clone)]
struct UndoSnapshot {
    obj: FollowObject,
    index: u32,
    generation: u32,
}

/// Pagination state machine for one vmid. The page owns the widgets; this
/// struct owns every decision, so the rules are testable without a main
/// loop. Past-the-end requests are never sent (`total` math and `end`).
#[derive(Debug)]
pub struct FollowModel {
    phase: FollowPhase,
    next_page: u32,
    generation: u32,
    seen: HashSet<i64>,
    /// Total following count from the first response; `None` until then
    /// (the first request always goes out).
    total: Option<i64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl Default for FollowModel {
    fn default() -> Self {
        Self::new()
    }
}

impl FollowModel {
    pub fn new() -> Self {
        Self {
            phase: FollowPhase::Idle,
            next_page: 1,
            generation: 0,
            seen: HashSet::new(),
            total: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
        }
    }

    /// Page `p` exists iff its first slot `(p-1)*ps` is below `total`.
    fn past_last_page(&self) -> bool {
        self.total.is_some_and(|t| {
            let t = u64::try_from(t.max(0)).unwrap_or(0);
            u64::from(self.next_page.saturating_sub(1)) * u64::from(FOLLOWINGS_PS) >= t
        })
    }

    /// Begin loading the next page. Returns the ticket to hand back on
    /// completion, or `None` while a request is already in flight or the
    /// list is known to have ended (never request past the end).
    pub fn begin_load(&mut self) -> Option<FollowTicket> {
        if self.phase == FollowPhase::Loading || self.end {
            return None;
        }
        if self.past_last_page() {
            self.end = true;
            return None;
        }
        self.phase = FollowPhase::Loading;
        Some(FollowTicket {
            generation: self.generation,
            page: self.next_page,
        })
    }

    /// Merge a page: global mid dedup; the total math, an empty list, or a
    /// third consecutive all-duplicate batch marks the end. `None` means a
    /// `restart()` happened while the request was in flight.
    pub fn loaded(
        &mut self,
        ticket: FollowTicket,
        page: bili_api::FollowingsPage,
    ) -> Option<Vec<FollowUser>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = FollowPhase::Idle;
        self.total = Some(page.total);
        self.next_page = self.next_page.saturating_add(1);
        let server_empty = page.users.is_empty();
        let mut fresh = Vec::new();
        for user in page.users {
            if self.seen.insert(user.mid) {
                fresh.push(user);
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        let total = u64::try_from(page.total.max(0)).unwrap_or(0);
        let last = u64::from(ticket.page) * u64::from(FOLLOWINGS_PS) >= total;
        self.end = last || server_empty || self.empty_streak >= MAX_EMPTY_BATCHES;
        Some(fresh)
    }

    /// Mark the in-flight request failed. Loading may start again. Returns
    /// `false` for a stale ticket.
    pub fn failed(&mut self, ticket: FollowTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = FollowPhase::Failed;
        true
    }

    /// Forget every seen mid, restart from page 1, and invalidate any
    /// in-flight ticket. Production uses this on a group-chip switch so
    /// a late answer from the previous source cannot land in the new list.
    pub fn restart(&mut self) {
        self.phase = FollowPhase::Idle;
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
        !self.end && self.phase != FollowPhase::Loading && !self.past_last_page()
    }

    pub fn end(&self) -> bool {
        self.end
    }

    /// Bumped by every [`Self::restart`]; async row updates compare it.
    pub fn generation(&self) -> u32 {
        self.generation
    }
}

type OnCardMid = Rc<dyn Fn(&FollowCard, i64)>;

/// Shell callbacks, connected right after construction.
#[derive(Default)]
struct Handlers {
    open_space: Option<Rc<dyn Fn(i64, String)>>,
    on_following_delta: Option<Rc<dyn Fn(i32)>>,
    on_unfollow: Option<OnCardMid>,
    on_set_groups: Option<OnCardMid>,
}

pub struct FollowPage {
    nav_page: adw::NavigationPage,
    toasts: adw::ToastOverlay,
    client: Client,
    vmid: i64,
    model: RefCell<FollowModel>,
    source: RefCell<SourceState>,
    handlers: Rc<RefCell<Handlers>>,
    stack: gtk4::Stack,
    list_end: GridEndOverlay,
    list_view: gtk4::ListView,
    status: adw::StatusPage,
    status_spinner: gtk4::Spinner,
    retry_btn: gtk4::Button,
    items: gio::ListStore,
    vadj: gtk4::Adjustment,
    search_btn: gtk4::ToggleButton,
    search_bar: gtk4::SearchBar,
    search_entry: gtk4::SearchEntry,
    tag_bar: gtk4::Box,
    tag_scroll: gtk4::ScrolledWindow,
    tag_row: gtk4::Box,
    manage_btn: gtk4::Button,
    tags_error_row: gtk4::Box,
    tags_retry_btn: gtk4::Button,
    /// Group list from the last `follow_tags`; id → name for the rows and
    /// the dialogs' candidates. Shared with the row factory.
    tags: Rc<RefCell<Vec<FollowTag>>>,
    /// Total followings count from `FollowSource::All`, shown on the 「全部」 chip.
    all_total: Cell<Option<i64>>,
    /// Bumped per `follow_tags` request so an older answer cannot replace
    /// a newer one.
    tags_generation: Cell<u32>,
    /// A `follow_tags` answer has been applied at least once.
    tags_loaded: Cell<bool>,
    /// A `follow_tags` request is in flight (disables retry button).
    tags_loading: Cell<bool>,
    tags_listener: RefCell<Option<TagsListener>>,
    dialog_closer: RefCell<Option<Box<dyn Fn()>>>,
    /// Mids hidden by a delayed-commit unfollow toast whose request has not
    /// finished yet; skipped on `on_loaded` so group switches / reloads do not
    /// flash them back.
    pending_unfollows: Rc<RefCell<HashSet<i64>>>,
    #[cfg(test)]
    test_toasts: RefCell<Vec<String>>,
    #[cfg(test)]
    last_undo_toast: RefCell<Option<adw::Toast>>,
}

impl FollowPage {
    /// Build the page and fire the first request. Every widget callback
    /// holds a weak reference: the shell's slot is the only strong owner,
    /// so popping the page finalizes the whole subtree (see the widgets
    /// spec). Loads are not cancelled on `hidden`.
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        vmid: i64,
    ) -> Rc<Self> {
        let this = Self::build_page(client, cache, toasts, vmid);
        this.load_page();
        this.load_tags();
        this
    }

    #[cfg(test)]
    pub(crate) fn new_offline(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        vmid: i64,
    ) -> Rc<Self> {
        Self::build_page(client, cache, toasts, vmid)
    }

    fn build_page(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        vmid: i64,
    ) -> Rc<Self> {
        theme::install();

        let header = crate::widgets::page_chrome::header_bar();
        header.set_title_widget(Some(&gtk4::Label::new(Some("关注"))));
        let search_btn = gtk4::ToggleButton::builder()
            .icon_name(crate::icons::SEARCH)
            .tooltip_text("搜索关注")
            .css_classes(["flat", theme::ICON_BTN])
            .build();
        header.pack_end(&search_btn);
        let search_entry = crate::widgets::search_entry::new("搜索关注");
        let search_clamp = crate::widgets::search_entry::clamp(&search_entry);
        let search_bar = gtk4::SearchBar::builder()
            .show_close_button(true)
            .css_classes([theme::LIBRARY_SEARCHBAR])
            .child(&search_clamp)
            .build();
        search_bar.connect_entry(&search_entry);

        let items = gio::ListStore::new::<FollowObject>();
        let handlers = Rc::new(RefCell::new(Handlers::default()));
        let tags = Rc::new(RefCell::new(Vec::new()));
        let list_view = build_follow_list(&items, &cache, &handlers, &tags);
        let list_clamp = adw::ClampScrollable::builder()
            .maximum_size(CLAMP_MAX)
            .tightening_threshold(CLAMP_MAX)
            .child(&list_view)
            .build();
        let scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&scrolled);
        scrolled.set_child(Some(&list_clamp));
        scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        let vadj = scrolled.vadjustment().clone();
        let list_end = GridEndOverlay::for_widget(&scrolled, &list_view);

        let status_spinner = gtk4::Spinner::new();
        status_spinner.set_size_request(32, 32);
        let retry_btn = gtk4::Button::builder()
            .label("重试")
            .css_classes([theme::STATUS_PILL])
            .build();
        let status = adw::StatusPage::builder()
            .title("加载中")
            .css_classes([theme::STATUS_PAGE])
            .child(&status_spinner)
            .build();

        let stack = gtk4::Stack::new();
        stack.add_named(list_end.widget(), Some("list"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");

        let tag_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .margin_top(8)
            .margin_bottom(8)
            .build();
        let tag_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Automatic)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .overlay_scrolling(true)
            .propagate_natural_height(true)
            .propagate_natural_width(false)
            .hexpand(true)
            .css_classes([theme::FOLLOW_CHIP_SCROLL])
            .child(&tag_row)
            .visible(false)
            .build();
        let manage_btn = gtk4::Button::builder()
            .icon_name(crate::icons::EDIT)
            .tooltip_text("管理分组")
            .css_classes(["flat", theme::ICON_BTN])
            .valign(gtk4::Align::Center)
            .visible(false)
            .build();
        let tags_error_label = gtk4::Label::builder()
            .label("分组加载失败")
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["dim-label", "caption"])
            .build();
        let tags_retry_btn = gtk4::Button::builder()
            .label("重试")
            .valign(gtk4::Align::Center)
            .css_classes([theme::NEUTRAL_PILL])
            .build();
        let tags_error_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .margin_top(8)
            .margin_bottom(8)
            .hexpand(true)
            .visible(false)
            .build();
        tags_error_row.append(&tags_error_label);
        tags_error_row.append(&tags_retry_btn);
        let tag_inner = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .margin_start(16)
            .margin_end(16)
            .build();
        tag_inner.append(&tag_scroll);
        tag_inner.append(&manage_btn);
        tag_inner.append(&tags_error_row);
        let tag_clamp = adw::Clamp::builder()
            .maximum_size(CLAMP_MAX)
            .tightening_threshold(CLAMP_MAX)
            .child(&tag_inner)
            .build();
        let tag_bar = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .css_classes([theme::LIBRARY_CHIP_BAR])
            .visible(false)
            .build();
        tag_bar.append(&tag_clamp);

        let toolbar = crate::widgets::page_chrome::page_toolbar(
            &header,
            &[search_bar.upcast_ref(), tag_bar.upcast_ref()],
            stack.upcast_ref(),
        );

        let nav_page = adw::NavigationPage::with_tag(&toolbar, "关注", "follow");
        search_bar.set_key_capture_widget(Some(&nav_page));

        let this = Rc::new(Self {
            nav_page,
            toasts,
            client,
            vmid,
            model: RefCell::new(FollowModel::new()),
            source: RefCell::new(SourceState::new()),
            handlers,
            stack,
            list_end,
            list_view,
            status,
            status_spinner,
            retry_btn: retry_btn.clone(),
            items,
            vadj,
            search_btn,
            search_bar,
            search_entry,
            tag_bar,
            tag_scroll,
            tag_row,
            manage_btn,
            tags_error_row,
            tags_retry_btn,
            tags,
            all_total: Cell::new(None),
            tags_generation: Cell::new(0),
            tags_loaded: Cell::new(false),
            tags_loading: Cell::new(false),
            tags_listener: RefCell::new(None),
            dialog_closer: RefCell::new(None),
            pending_unfollows: Rc::new(RefCell::new(HashSet::new())),
            #[cfg(test)]
            test_toasts: RefCell::new(Vec::new()),
            #[cfg(test)]
            last_undo_toast: RefCell::new(None),
        });

        {
            let this_weak = Rc::downgrade(&this);
            this.handlers.borrow_mut().on_unfollow = Some(Rc::new(move |card, mid| {
                if let Some(this) = this_weak.upgrade() {
                    this.start_unfollow(card, mid);
                }
            }));
        }
        {
            let this_weak = Rc::downgrade(&this);
            this.handlers.borrow_mut().on_set_groups = Some(Rc::new(move |_card, mid| {
                if let Some(this) = this_weak.upgrade() {
                    this.open_set_groups(mid);
                }
            }));
        }
        this.bind_widgets(retry_btn);
        this
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    pub fn teardown(&self) {
        self.status_spinner.stop();
        self.close_dialog();
    }

    pub fn connect_open_space(&self, f: Rc<dyn Fn(i64, String)>) {
        self.handlers.borrow_mut().open_space = Some(f);
    }

    pub fn connect_following_delta(&self, f: Rc<dyn Fn(i32)>) {
        self.handlers.borrow_mut().on_following_delta = Some(f);
    }

    fn toast(&self, message: &str) {
        #[cfg(test)]
        self.test_toasts.borrow_mut().push(message.to_owned());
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
                    if !this.tags_loaded.get() && !this.tags_loading.get() {
                        this.load_tags();
                    }
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.tags_retry_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade()
                    && !this.tags_loading.get()
                {
                    this.load_tags();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.manage_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    follow_dialogs::present_manage(&this);
                }
            });
        }
        self.search_btn
            .bind_property("active", &self.search_bar, "search-mode-enabled")
            .bidirectional()
            .sync_create()
            .build();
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
                if let Some(this) = this.upgrade()
                    && entry.text().trim().is_empty()
                {
                    this.clear_search();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.search_bar
                .connect_search_mode_enabled_notify(move |bar| {
                    if let Some(this) = this.upgrade()
                        && !bar.is_search_mode()
                    {
                        this.clear_search();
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

    fn load_page(self: &Rc<Self>) {
        let Some(ticket) = self.model.borrow_mut().begin_load() else {
            return;
        };
        if self.items.n_items() == 0 {
            self.show_status_loading();
        }
        let client = self.client.clone();
        let vmid = self.vmid;
        let source = self.source.borrow().current();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let special_view = source == FollowSource::Tag(bili_api::FOLLOW_TAG_SPECIAL);
            let is_all_source = source == FollowSource::All;
            let result = runtime::spawn(async move {
                match source {
                    FollowSource::All => client.followings(vmid, ticket.page).await,
                    FollowSource::Tag(tagid) => {
                        client.followings_in_tag(vmid, tagid, ticket.page).await
                    }
                    FollowSource::Search(keyword) => {
                        client.followings_search(vmid, &keyword, ticket.page).await
                    }
                }
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_loaded(ticket, page, special_view, is_all_source),
                Ok(Err(ref e)) => this.on_failed(ticket, &follow_error_message(e)),
                Err(e) => this.on_failed(ticket, &format!("followings join: {e}")),
            }
        });
    }

    fn load_tags(self: &Rc<Self>) {
        let generation = self.tags_generation.get().wrapping_add(1);
        self.tags_generation.set(generation);
        self.tags_loading.set(true);
        self.sync_search_sensitivity();
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.follow_tags().await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.tags_generation.get() != generation {
                tracing::debug!("follow tags: stale answer dropped");
                return;
            }
            this.tags_loading.set(false);
            match result {
                Ok(Ok(tags)) => {
                    this.tags_loaded.set(true);
                    this.fill_tags(tags);
                }
                Ok(Err(ref e)) => {
                    this.on_tags_failed(&follow_error_message(e));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "follow tags join failed");
                    this.on_tags_failed("后台任务失败");
                }
            }
        });
    }

    /// The first load failing keeps `tag_bar` visible with an inline retry row
    /// (hiding the chip scroll and 管理分组 until tags succeed once); a later
    /// refresh failing (after a write) keeps the last good chips, so the
    /// chosen group and 管理分组 stay reachable.
    fn on_tags_failed(&self, message: &str) {
        if !self.tags_loaded.get() {
            self.tag_scroll.set_visible(false);
            self.manage_btn.set_visible(false);
            self.tags_error_row.set_visible(true);
            self.tag_bar.set_visible(true);
        }
        self.sync_search_sensitivity();
        self.toast(message);
    }

    fn rebuild_chips(self: &Rc<Self>) {
        let tags = self.tags.borrow().clone();
        let chosen = self.source.borrow().base_tag();
        while let Some(child) = self.tag_row.first_child() {
            self.tag_row.remove(&child);
        }
        let all = group_chip_with_count("全部", self.all_total.get());
        let mut chips = vec![(FollowSource::All, all.clone())];
        for tag in &tags {
            let label = if tag.name.is_empty() {
                "未命名"
            } else {
                tag.name.as_str()
            };
            let btn = group_chip_with_count(label, Some(tag.count));
            btn.set_group(Some(&all));
            chips.push((FollowSource::Tag(tag.id), btn));
        }
        // Activate before connecting so rebuilding does not count as a
        // user switch.
        let active = chosen.map_or(FollowSource::All, FollowSource::Tag);
        for (source, btn) in &chips {
            if *source == active {
                btn.set_active(true);
            }
        }
        for (source, btn) in chips {
            let this = Rc::downgrade(self);
            btn.connect_toggled(move |btn| {
                if !btn.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.select_source(source.clone());
                }
            });
            self.tag_row.append(&btn);
        }
        self.tags_error_row.set_visible(false);
        self.tag_scroll.set_visible(true);
        self.manage_btn.set_visible(true);
        self.tag_bar.set_visible(true);
        self.sync_search_sensitivity();
    }

    /// Rebuild the chips from a fresh group list, keeping the chosen group
    /// (back to 「全部」 when it is gone), refresh realized rows only when
    /// custom group names actually changed, and refresh an open 管理分组 dialog.
    /// The bar shows even without groups so 管理分组 can create the first one.
    fn fill_tags(self: &Rc<Self>, tags: Vec<FollowTag>) {
        self.tags_loaded.set(true);
        let ids: Vec<i64> = tags.iter().map(|t| t.id).collect();
        let restart = self.source.borrow_mut().retain_tags(&ids);
        let names_changed = custom_tag_names_changed(&self.tags.borrow(), &tags);
        *self.tags.borrow_mut() = tags.clone();
        self.rebuild_chips();

        if restart {
            self.reload_list();
        } else if names_changed {
            self.rebind_all_rows();
        }
        if let Some(listener) = self.tags_listener.borrow().as_ref() {
            listener(&tags);
        }
    }

    /// Refresh every realized row's group labels / star / busy state in place
    /// without splicing `ListStore` (which destroys `GtkListView` focus and
    /// resets scroll to the top). Unrealized rows read updated `tags` on bind.
    fn rebind_all_rows(&self) {
        if self.items.n_items() == 0 {
            return;
        }
        let tags = self.tags.borrow();
        let mut child = self.list_view.first_child();
        while let Some(row) = child {
            if let Some(card) = row.first_child().and_downcast::<FollowCard>()
                && let Some(mid) = card.bound_mid()
                && let Some(obj) = self.find_object(mid)
            {
                card.refresh_meta(&obj, &tags);
            }
            child = row.next_sibling();
        }
    }

    fn select_source(self: &Rc<Self>, source: FollowSource) {
        if !self.source.borrow_mut().select(source) {
            return;
        }
        self.reload_list();
    }

    fn on_search_activate(self: &Rc<Self>, text: &str) {
        if !self.source.borrow_mut().start_search(text) {
            return;
        }
        self.sync_search_sensitivity();
        self.reload_list();
    }

    fn clear_search(self: &Rc<Self>) {
        if !self.source.borrow_mut().clear_search() {
            return;
        }
        self.sync_search_sensitivity();
        self.reload_list();
    }

    /// Group chips, 管理分组 and the inline tag-retry button are greyed out
    /// while a search is shown; retry is also disabled while a tag fetch is in
    /// flight.
    fn sync_search_sensitivity(&self) {
        let searching = self.source.borrow().searching();
        self.tag_scroll.set_sensitive(!searching);
        self.manage_btn.set_sensitive(!searching);
        self.tags_retry_btn
            .set_sensitive(!searching && !self.tags_loading.get());
    }

    fn sync_end_footer(&self) {
        self.list_end
            .set_end(self.model.borrow().end(), self.items.n_items() > 0);
    }

    pub fn refresh(self: &Rc<Self>) {
        if !self.pending_unfollows.borrow().is_empty()
            || (0..self.items.n_items()).any(|i| {
                self.items
                    .item(i)
                    .and_downcast::<FollowObject>()
                    .is_some_and(|obj| obj.busy())
            })
        {
            return;
        }
        self.reload_list();
    }

    fn reload_list(self: &Rc<Self>) {
        self.model.borrow_mut().restart();
        self.items.remove_all();
        self.sync_end_footer();
        self.vadj.set_value(0.0);
        self.show_status_loading();
        self.load_page();
    }

    fn on_loaded(
        self: &Rc<Self>,
        ticket: FollowTicket,
        page: bili_api::FollowingsPage,
        special_view: bool,
        is_all_source: bool,
    ) {
        let total = page.total;
        let Some(fresh) = self.model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        if is_all_source {
            let pending_len = i64::try_from(self.pending_unfollows.borrow().len()).unwrap_or(0);
            let next_total = Some(total.max(0).saturating_sub(pending_len));
            if self.all_total.get() != next_total {
                self.all_total.set(next_total);
                if self.tags_loaded.get() {
                    self.rebuild_chips();
                }
            }
        }
        {
            let pending = self.pending_unfollows.borrow();
            for user in fresh {
                if pending.contains(&user.mid) {
                    continue;
                }
                let obj = FollowObject::new(user);
                if special_view {
                    obj.mark_special();
                }
                self.items.append(&obj);
            }
        }
        self.sync_end_footer();
        if self.items.n_items() > 0 {
            self.status_spinner.stop();
            self.stack.set_visible_child_name("list");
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

    fn on_failed(self: &Rc<Self>, ticket: FollowTicket, message: &str) {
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

    fn open_set_groups(self: &Rc<Self>, mid: i64) {
        let Some(obj) = self.find_object(mid) else {
            return;
        };
        if obj.busy() {
            return;
        }
        let uname = obj.item().uname.clone();
        follow_dialogs::present_set_groups(self, mid, &uname);
    }

    fn start_set_groups(self: &Rc<Self>, mid: i64, tags: Vec<i64>) {
        let Some(obj) = self.find_object(mid) else {
            return;
        };
        if obj.busy() {
            return;
        }
        obj.set_busy(true);
        self.refresh_row(mid);
        let generation = self.model.borrow().generation();
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let sent = tags.clone();
            let result =
                runtime::spawn(async move { client.follow_set_tags(mid, &sent).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if let Some(obj) = this.find_object(mid) {
                obj.set_busy(false);
            }
            match result {
                Ok(Ok(())) => {
                    this.toast("设置成功");
                    this.apply_groups(mid, tags, generation);
                    this.load_tags();
                }
                Ok(Err(e)) => {
                    this.refresh_row(mid);
                    this.toast(&follow_dialogs::follow_write_error_text(&e));
                }
                Err(e) => {
                    this.refresh_row(mid);
                    this.toast("后台任务失败");
                    tracing::warn!(error = %e, "follow set groups join failed");
                }
            }
        });
    }

    /// Update the row after 设置分组; in a group view the user leaves the
    /// list when no longer in that group (`seen` keeps them from coming
    /// back on the next page). A list rebuilt meanwhile is left alone.
    fn apply_groups(self: &Rc<Self>, mid: i64, tags: Vec<i64>, generation: u32) {
        if self.model.borrow().generation() != generation {
            tracing::debug!("follow set groups: list changed, row update dropped");
            return;
        }
        let Some(obj) = self.find_object(mid) else {
            return;
        };
        let leave = {
            let source = self.source.borrow();
            match source.current() {
                FollowSource::Tag(tag) => !still_in_tag(tag, &tags),
                _ => false,
            }
        };
        obj.set_groups(tags);
        if leave {
            self.remove_mid(mid);
            self.sync_end_footer();
            if self.items.n_items() == 0 {
                if self.model.borrow().end() {
                    self.show_status_empty();
                } else {
                    self.load_page();
                }
            }
        } else {
            self.refresh_row(mid);
        }
    }

    /// Refresh the realized row for `mid` in place (busy / groups / star
    /// changed) without splicing `ListStore`, preserving focus and scroll.
    fn refresh_row(&self, mid: i64) {
        let Some(obj) = self.find_object(mid) else {
            return;
        };
        let tags = self.tags.borrow();
        if let Some(row) = self.find_list_row_widget(mid)
            && let Some(card) = row.first_child().and_downcast::<FollowCard>()
        {
            card.refresh_meta(&obj, &tags);
        }
    }

    fn start_unfollow(self: &Rc<Self>, _card: &FollowCard, mid: i64) {
        if self.pending_unfollows.borrow().contains(&mid) {
            return;
        }
        let Some((original_index, obj)) = self.find_object_with_index(mid) else {
            return;
        };
        if obj.busy() {
            return;
        }
        let generation = self.model.borrow().generation();
        let snapshot_obj = obj.clone_with_state();
        snapshot_obj.set_busy(false);
        let snapshot = UndoSnapshot {
            obj: snapshot_obj,
            index: original_index,
            generation,
        };
        let _ = self.remove_mid_with_index(mid);
        self.pending_unfollows.borrow_mut().insert(mid);

        self.sync_end_footer();
        if let Some(total) = self.all_total.get() {
            self.all_total.set(Some(total.saturating_sub(1)));
            if self.tags_loaded.get() {
                self.rebuild_chips();
            }
        }
        let on_delta = self.handlers.borrow().on_following_delta.clone();
        if let Some(ref cb) = on_delta {
            cb(-1);
        }
        if self.items.n_items() == 0 {
            if self.model.borrow().end() {
                self.show_status_empty();
            } else {
                self.load_page();
            }
        }

        let uname = &snapshot.obj.item().uname;
        let message = if uname.is_empty() {
            "已取关".to_owned()
        } else {
            format!("已取关 {uname}")
        };
        #[cfg(test)]
        self.test_toasts.borrow_mut().push(message.clone());

        let pending = Rc::clone(&self.pending_unfollows);
        let page = Rc::downgrade(self);
        let toasts = self.toasts.downgrade();
        let client = self.client.clone();

        let on_undo = {
            let pending = Rc::clone(&pending);
            let page = page.clone();
            let on_delta = on_delta.clone();
            let snapshot = snapshot.clone();
            move || {
                tracing::debug!(fid = mid, "follow unfollow undone before commit");
                pending.borrow_mut().remove(&mid);
                rollback_unfollow(&page, on_delta.as_ref(), &snapshot, true);
            }
        };
        let on_commit = {
            move || {
                tracing::debug!(fid = mid, "follow unfollow committing");
                // Spawn onto the tokio runtime immediately so `flush_undo_toasts()`
                // during window close dispatches the HTTP request without waiting
                // for another GLib main-loop turn.
                let task = runtime::spawn(async move {
                    client.relation_modify(mid, FollowAct::Unfollow).await
                });
                glib::spawn_future_local(async move {
                    let result = task.await;
                    pending.borrow_mut().remove(&mid);
                    match result {
                        Ok(Ok(())) => {
                            if let Some(page) = page.upgrade() {
                                page.load_tags();
                            }
                        }
                        Ok(Err(e)) => {
                            rollback_unfollow(&page, on_delta.as_ref(), &snapshot, false);
                            let msg = follow_unfollow_error_text(&e);
                            show_fallback_toast(&page, &toasts, &msg);
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "followings unfollow join failed");
                            rollback_unfollow(&page, on_delta.as_ref(), &snapshot, false);
                            show_fallback_toast(&page, &toasts, "后台任务失败");
                        }
                    }
                });
            }
        };
        let toast =
            crate::toasts::show_with_undo(&self.toasts, &message, "撤销", on_undo, on_commit);
        #[cfg(test)]
        {
            *self.last_undo_toast.borrow_mut() = Some(toast);
        }
        #[cfg(not(test))]
        let _ = toast;
    }

    fn find_object(&self, mid: i64) -> Option<FollowObject> {
        self.find_object_with_index(mid).map(|(_, obj)| obj)
    }

    fn find_object_with_index(&self, mid: i64) -> Option<(u32, FollowObject)> {
        for i in 0..self.items.n_items() {
            if let Some(obj) = self.items.item(i).and_downcast::<FollowObject>()
                && obj.item().mid == mid
            {
                return Some((i, obj));
            }
        }
        None
    }

    /// Return the `GtkListItemWidget` child of `list_view` that currently holds
    /// window focus (either itself or a descendant), together with its bound `mid`.
    fn focused_list_row(&self) -> Option<(gtk4::Widget, Option<i64>)> {
        let win = self.nav_page.root().and_downcast::<gtk4::Window>()?;
        let mut cur = gtk4::prelude::GtkWindowExt::focus(&win)?;
        if !cur.is_ancestor(&self.list_view) {
            return None;
        }
        while let Some(parent) = cur.parent() {
            if parent == *self.list_view.upcast_ref::<gtk4::Widget>() {
                let mid = cur
                    .first_child()
                    .and_downcast::<FollowCard>()
                    .and_then(|c| c.bound_mid());
                return Some((cur, mid));
            }
            cur = parent;
        }
        None
    }

    fn find_list_row_widget(&self, mid: i64) -> Option<gtk4::Widget> {
        let mut child = self.list_view.first_child();
        while let Some(row) = child {
            if let Some(card) = row.first_child().and_downcast::<FollowCard>()
                && card.bound_mid() == Some(mid)
            {
                return Some(row);
            }
            child = row.next_sibling();
        }
        None
    }

    /// Whether `row` is mapped and lies inside the `list_view` viewport
    /// (`0..list_view.height()`). Off-screen realized buffer rows can stay
    /// mapped outside the viewport, so checking bounds prevents `grab_focus`
    /// from scrolling to them.
    fn is_row_in_viewport(&self, row: &gtk4::Widget, require_full: bool) -> bool {
        if !row.is_mapped() {
            return false;
        }
        let viewport_h = f64::from(self.list_view.height());
        if viewport_h <= 0.0 {
            return false;
        }
        let Some(bounds) = row.compute_bounds(&self.list_view) else {
            return false;
        };
        let y = f64::from(bounds.y());
        let h = f64::from(bounds.height());
        if h <= 0.0 {
            return false;
        }
        if require_full {
            y >= 0.0 && y + h <= viewport_h
        } else {
            y + h > 0.0 && y < viewport_h
        }
    }

    /// Find a currently mapped `GtkListItemWidget` inside the `list_view`
    /// viewport (`0..list_view.height()`). Prefers a row fully inside the
    /// viewport, then partially overlapping.
    fn find_visible_row_widget(&self, exclude_mid: Option<i64>) -> Option<gtk4::Widget> {
        let mut partial = None;
        let mut child = self.list_view.first_child();
        while let Some(row) = child {
            if row.is_mapped() {
                let mid = row
                    .first_child()
                    .and_downcast::<FollowCard>()
                    .and_then(|c| c.bound_mid());
                if mid.is_some() && mid != exclude_mid {
                    if self.is_row_in_viewport(&row, true) {
                        return Some(row);
                    }
                    if partial.is_none() && self.is_row_in_viewport(&row, false) {
                        partial = Some(row.clone());
                    }
                }
            }
            child = row.next_sibling();
        }
        partial
    }

    /// After an undo rollback triggered by a dismissing toast button, move
    /// focus back onto a visible mapped row without scrolling, but ONLY when
    /// the page and list are mapped, no follow dialog is open, and window focus
    /// is either `None` or inside a toast pill on `self.toasts` (never stealing
    /// focus from `search_entry`, header/chip controls, or the shell Rail).
    fn restore_focus_from_toast(&self) {
        if !self.nav_page.is_mapped()
            || !self.list_view.is_mapped()
            || self.dialog_closer.borrow().is_some()
        {
            return;
        }
        let Some(win) = self.nav_page.root().and_downcast::<gtk4::Window>() else {
            return;
        };
        let focus = gtk4::prelude::GtkWindowExt::focus(&win);
        let can_restore = match focus {
            None => true,
            Some(w) => {
                w.is_ancestor(&self.toasts)
                    && self
                        .toasts
                        .child()
                        .is_none_or(|c| w != c && !w.is_ancestor(&c))
            }
        };
        if !can_restore {
            return;
        }
        if let Some(row) = self.find_visible_row_widget(None) {
            let _ = row.grab_focus();
        }
    }

    fn remove_mid(&self, mid: i64) {
        let _ = self.remove_mid_with_index(mid);
    }

    fn remove_mid_with_index(&self, mid: i64) -> Option<u32> {
        let n = self.items.n_items();
        for i in 0..n {
            if let Some(obj) = self.items.item(i).and_downcast::<FollowObject>()
                && obj.item().mid == mid
            {
                // GTK4 `GtkListBase` falls back to focusing item 0 (scrolling
                // `vadj` to 0) when the focused `GtkListItemWidget` is removed.
                // Hand focus to a surviving adjacent visible row before
                // mutating the store.
                if n > 1
                    && let Some((focused_row, Some(focused_mid))) = self.focused_list_row()
                    && focused_mid == mid
                {
                    let neighbor_row = |idx: u32| {
                        self.items
                            .item(idx)
                            .and_downcast::<FollowObject>()
                            .and_then(|o| self.find_list_row_widget(o.item().mid))
                    };
                    let target = if self.is_row_in_viewport(&focused_row, false) {
                        let candidates = [(i + 1 < n).then_some(i + 1), i.checked_sub(1)];
                        candidates
                            .into_iter()
                            .flatten()
                            .filter_map(neighbor_row)
                            .find(|row| self.is_row_in_viewport(row, true))
                            .or_else(|| {
                                candidates
                                    .into_iter()
                                    .flatten()
                                    .filter_map(neighbor_row)
                                    .find(|row| self.is_row_in_viewport(row, false))
                            })
                            .or_else(|| self.find_visible_row_widget(Some(mid)))
                    } else {
                        self.find_visible_row_widget(Some(mid))
                    };
                    if let Some(target) = target {
                        let _ = target.grab_focus();
                    }
                }
                self.items.remove(i);
                return Some(i);
            }
        }
        None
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
        let (icon, title) = match self.source.borrow().current() {
            FollowSource::All => (crate::icons::GROUP, "还没有关注任何人"),
            FollowSource::Tag(_) => (crate::icons::GROUP, "这个分组是空的"),
            FollowSource::Search(_) => (crate::icons::SEARCH, "未找到相关用户"),
        };
        self.status.set_icon_name(Some(icon));
        self.status.set_title(title);
        self.status.set_description(None);
        self.status.set_child(None::<&gtk4::Widget>);
        self.stack.set_visible_child_name("status");
    }
}

impl follow_dialogs::FollowDialogHost for FollowPage {
    fn client(&self) -> &Client {
        &self.client
    }

    fn parent_window(&self) -> Option<gtk4::Window> {
        self.nav_page.root().and_downcast::<gtk4::Window>()
    }

    fn tags(&self) -> Vec<FollowTag> {
        self.tags.borrow().clone()
    }

    fn toast(&self, message: &str) {
        FollowPage::toast(self, message);
    }

    fn tags_changed(self: &Rc<Self>) {
        self.load_tags();
    }

    fn set_tags_listener(&self, listener: Option<TagsListener>) {
        *self.tags_listener.borrow_mut() = listener;
    }

    fn submit_groups(self: &Rc<Self>, mid: i64, tags: Vec<i64>) {
        self.start_set_groups(mid, tags);
    }

    fn set_dialog_closer(&self, closer: Option<Box<dyn Fn()>>) {
        *self.dialog_closer.borrow_mut() = closer;
    }

    fn close_dialog(&self) {
        // Take first: closing re-enters `set_dialog_closer(None)`.
        let closer = self.dialog_closer.borrow_mut().take();
        if let Some(closer) = closer {
            closer();
        }
    }
}

impl Drop for FollowPage {
    /// A dialog must not outlive the page it edits.
    fn drop(&mut self) {
        let closer = self.dialog_closer.get_mut().take();
        if let Some(closer) = closer {
            closer();
        }
    }
}

fn rollback_unfollow(
    page: &std::rc::Weak<FollowPage>,
    on_delta: Option<&Rc<dyn Fn(i32)>>,
    snapshot: &UndoSnapshot,
    restore_focus: bool,
) {
    if let Some(cb) = on_delta {
        cb(1);
    }
    let Some(page) = page.upgrade() else {
        return;
    };
    if let Some(total) = page.all_total.get() {
        page.all_total.set(Some(total.saturating_add(1)));
        if page.tags_loaded.get() {
            page.rebuild_chips();
        }
    }
    let mid = snapshot.obj.item().mid;
    if page.model.borrow().generation() == snapshot.generation && page.find_object(mid).is_none() {
        let pos = clamped_insert_index(snapshot.index, page.items.n_items());
        page.items.insert(pos, &snapshot.obj.clone_with_state());
        page.model.borrow_mut().seen.insert(mid);
        page.status_spinner.stop();
        page.stack.set_visible_child_name("list");
        page.sync_end_footer();
    }
    if restore_focus {
        page.restore_focus_from_toast();
    }
}

fn show_fallback_toast(
    page: &std::rc::Weak<FollowPage>,
    toasts: &glib::WeakRef<adw::ToastOverlay>,
    msg: &str,
) {
    if let Some(page) = page.upgrade() {
        page.toast(msg);
    } else if let Some(overlay) = toasts.upgrade() {
        crate::toasts::show(&overlay, msg);
    }
}

fn follow_unfollow_error_text(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::CsrfInvalid { .. } => "登录已过期，请重新登录".to_owned(),
        bili_api::Error::NotLoggedIn => "请先登录".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        e => e.to_string(),
    }
}

fn follow_error_message(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        bili_api::Error::NotLoggedIn => "请先登录".to_owned(),
        e => e.to_string(),
    }
}

fn build_follow_list(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    handlers: &Rc<RefCell<Handlers>>,
    tags: &Rc<RefCell<Vec<FollowTag>>>,
) -> gtk4::ListView {
    let selection = gtk4::NoSelection::new(Some(items.clone()));
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup({
        let handlers = Rc::clone(handlers);
        move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let card = FollowCard::new();
            {
                let handlers = Rc::clone(&handlers);
                card.connect_unfollow(move |card, mid| {
                    if let Some(un) = handlers.borrow().on_unfollow.clone() {
                        un(card, mid);
                    }
                });
            }
            {
                let handlers = Rc::clone(&handlers);
                card.connect_set_groups(move |card, mid| {
                    if let Some(set) = handlers.borrow().on_set_groups.clone() {
                        set(card, mid);
                    }
                });
            }
            list_item.set_child(Some(&card));
        }
    });
    {
        let cache = Rc::clone(cache);
        let tags = Rc::clone(tags);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let Some(card) = list_item.child().and_downcast::<FollowCard>() else {
                return;
            };
            let Some(follow_object) = list_item.item().and_downcast::<FollowObject>() else {
                return;
            };
            card.bind(&follow_object, &cache, &tags.borrow());
        });
    }
    factory.connect_unbind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        if let Some(card) = list_item.child().and_downcast::<FollowCard>() {
            card.unbind();
        }
    });
    let list_view = gtk4::ListView::builder()
        .model(&selection)
        .factory(&factory)
        .single_click_activate(true)
        .hexpand(true)
        .vexpand(true)
        .css_classes([theme::LIBRARY_LIST])
        .build();
    {
        let handlers = Rc::clone(handlers);
        list_view.connect_activate(move |view, position| {
            let Some(item) = view
                .model()
                .and_then(|m| m.item(position))
                .and_downcast::<FollowObject>()
            else {
                return;
            };
            if let Some(open) = handlers.borrow().open_space.clone() {
                let user = item.item();
                open(user.mid, user.uname.clone());
            }
        });
    }
    list_view
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(mid: i64) -> FollowUser {
        FollowUser {
            mid,
            uname: String::new(),
            face: String::new(),
            sign: String::new(),
            tags: None,
            special: false,
        }
    }

    fn page(total: i64, mids: &[i64]) -> bili_api::FollowingsPage {
        bili_api::FollowingsPage {
            users: mids.iter().copied().map(user).collect(),
            total,
        }
    }

    #[test]
    fn begin_load_pages_and_blocks_in_flight() {
        let mut m = FollowModel::new();
        let t1 = m.begin_load().expect("idle");
        assert_eq!(t1.page, 1);
        assert!(m.begin_load().is_none(), "second begin must merge");
        m.loaded(t1, page(41, &[1])).expect("fresh generation");
        let t2 = m.begin_load().expect("idle");
        assert_eq!(t2.page, 2);
    }

    #[test]
    fn loaded_dedups_mids_across_pages() {
        let mut m = FollowModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(41, &[1, 2, 1])).expect("fresh");
        assert_eq!(fresh.iter().map(|u| u.mid).collect::<Vec<_>>(), [1, 2]);
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(41, &[2, 3])).expect("fresh");
        assert_eq!(fresh.iter().map(|u| u.mid).collect::<Vec<_>>(), [3]);
    }

    #[test]
    fn total_ends_the_list_and_blocks_requests_past_it() {
        // total=41, ps=20: pages 1..=3 exist; after page 3 nothing follows.
        let mut m = FollowModel::new();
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
        let mut m = FollowModel::new();
        let t = m.begin_load().expect("first page always loads");
        let fresh = m.loaded(t, page(0, &[])).expect("fresh");
        assert!(fresh.is_empty());
        assert!(m.end(), "total 0: nothing to load");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn exact_multiple_total_ends_on_last_page() {
        // total=40, ps=20: page 2 is the last (2*20 >= 40).
        let mut m = FollowModel::new();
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
        let mut m = FollowModel::new();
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
        let mut m = FollowModel::new();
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
        let mut m = FollowModel::new();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        let t = m.begin_load().expect("idle after failure");
        assert_eq!(t.page, 1, "failed page is retried");
        m.loaded(t, page(20, &[1])).expect("fresh");
    }

    #[test]
    fn restart_drops_stale_in_flight_answer() {
        let mut m = FollowModel::new();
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

    #[test]
    fn autofill_blocked_while_loading() {
        let mut m = FollowModel::new();
        let t = m.begin_load().expect("idle");
        assert!(!m.can_autofill());
        m.loaded(t, page(40, &[1])).expect("fresh");
        assert!(m.can_autofill());
    }

    #[test]
    fn restart_after_end_loads_page_one() {
        let mut m = FollowModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(1, &[1])).expect("fresh");
        assert!(m.end());
        m.restart();
        let t = m.begin_load().expect("group switch after end");
        assert_eq!(t.page, 1);
        assert!(!m.end());
        let fresh = m.loaded(t, page(1, &[1])).expect("fresh generation");
        assert_eq!(fresh.len(), 1, "seen was cleared by restart");
    }

    #[test]
    fn search_replaces_and_restores_the_chosen_group() {
        let mut s = SourceState::new();
        assert!(s.select(FollowSource::Tag(7)));
        assert!(!s.select(FollowSource::Tag(7)), "same chip: no restart");
        assert!(s.start_search("  甲 "));
        assert_eq!(s.current(), FollowSource::Search("甲".to_owned()));
        assert!(!s.start_search("甲"), "same keyword: no restart");
        assert!(
            !s.select(FollowSource::All),
            "chips are locked while searching"
        );
        assert!(s.start_search("乙"));
        assert!(s.clear_search());
        assert_eq!(
            s.current(),
            FollowSource::Tag(7),
            "back to the chosen group"
        );
        assert!(!s.clear_search(), "nothing to clear");
        assert!(s.start_search("甲"));
        assert!(s.start_search("  "), "empty keyword clears");
        assert_eq!(s.current(), FollowSource::Tag(7));
    }

    #[test]
    fn deleted_chosen_group_falls_back_to_all() {
        let mut s = SourceState::new();
        assert!(s.select(FollowSource::Tag(7)));
        assert!(!s.retain_tags(&[-10, 0, 7]), "still there");
        assert!(s.retain_tags(&[-10, 0]), "gone: restart on 全部");
        assert_eq!(s.current(), FollowSource::All);
        assert!(!s.retain_tags(&[]), "全部 never goes away");

        let mut s = SourceState::new();
        s.select(FollowSource::Tag(8));
        s.start_search("甲");
        assert!(!s.retain_tags(&[]), "search list stays");
        assert!(s.clear_search());
        assert_eq!(s.current(), FollowSource::All);
    }

    #[test]
    fn group_view_membership_after_set_groups() {
        assert!(still_in_tag(7, &[-10, 7]));
        assert!(!still_in_tag(7, &[-10]));
        assert!(still_in_tag(bili_api::FOLLOW_TAG_SPECIAL, &[-10]));
        assert!(!still_in_tag(bili_api::FOLLOW_TAG_SPECIAL, &[7]));
        assert!(still_in_tag(0, &[]));
        assert!(still_in_tag(0, &[bili_api::FOLLOW_TAG_SPECIAL]));
        assert!(!still_in_tag(0, &[7]));
        assert!(!still_in_tag(0, &[bili_api::FOLLOW_TAG_SPECIAL, 7]));
    }

    #[test]
    fn restart_bumps_generation() {
        let mut m = FollowModel::new();
        let g = m.generation();
        m.restart();
        assert_ne!(m.generation(), g);
    }

    #[test]
    fn clamped_insert_index_caps_at_len() {
        assert_eq!(clamped_insert_index(2, 5), 2);
        assert_eq!(clamped_insert_index(10, 3), 3);
        assert_eq!(clamped_insert_index(0, 0), 0);
    }

    #[test]
    fn custom_tag_names_changed_ignores_count_and_order() {
        let t = |id: i64, name: &str, count: i64| FollowTag {
            id,
            name: name.to_owned(),
            count,
        };
        let a = [
            t(-10, "特别关注", 3),
            t(0, "默认分组", 10),
            t(7, "游戏区", 5),
            t(9, "科技", 2),
        ];
        // Same custom names with updated counts & different ordering -> false.
        let b = [
            t(-10, "特别关注", 2),
            t(9, "科技", 1),
            t(7, "游戏区", 4),
            t(0, "默认分组", 9),
        ];
        assert!(!custom_tag_names_changed(&a, &b));

        // Renamed custom tag -> true.
        let c = [t(-10, "特别关注", 3), t(7, "单机", 5), t(9, "科技", 2)];
        assert!(custom_tag_names_changed(&a, &c));

        // Added / removed custom tag -> true.
        let d = [t(-10, "特别关注", 3), t(7, "游戏区", 5)];
        assert!(custom_tag_names_changed(&a, &d));
        assert!(custom_tag_names_changed(&[], &d));
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux follow_page_widget_checks -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn follow_page_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let view = FollowPage::new_offline(client, cache, adw::ToastOverlay::new(), 42);

        assert!(
            !view.status_spinner.is_spinning(),
            "unmapped page stops spinner"
        );
        assert!(view.search_btn.has_css_class(theme::ICON_BTN));
        assert!(view.manage_btn.has_css_class(theme::ICON_BTN));
        assert!(view.tag_scroll.has_css_class(theme::FOLLOW_CHIP_SCROLL));
        assert!(view.list_view.has_css_class(theme::LIBRARY_LIST));
        assert!(
            view.list_view
                .parent()
                .expect("clamp")
                .is::<adw::ClampScrollable>()
        );
        assert!(
            view.list_view
                .parent()
                .expect("clamp")
                .parent()
                .expect("scroll")
                .is::<gtk4::ScrolledWindow>()
        );

        let ticket = view.model.borrow_mut().begin_load().expect("ticket");
        let mut u = user(101);
        u.uname = "UP甲".into();
        u.sign = "签名".into();
        u.tags = Some(vec![7]);
        view.on_loaded(ticket, page(1, &[101]), false, true);
        view.items.splice(0, 1, &[FollowObject::new(u)]);
        view.fill_tags(vec![FollowTag {
            id: 7,
            name: "游戏区".into(),
            count: 3,
        }]);
        assert!(view.tag_bar.is_visible());
        assert_eq!(view.all_total.get(), Some(1));

        view.search_btn.set_active(true);
        assert!(view.search_bar.is_search_mode());
        view.on_search_activate("UP");
        assert!(!view.tag_scroll.is_sensitive());
        assert!(!view.manage_btn.is_sensitive());

        view.search_btn.set_active(false);
        assert!(!view.search_bar.is_search_mode());
        assert!(view.tag_scroll.is_sensitive());
        assert!(view.manage_btn.is_sensitive());

        view.teardown();
        assert!(!view.status_spinner.is_spinning());

        follow_tags_retry_and_recovery_checks();
        follow_unfollow_undo_checks();
        follow_scroll_preservation_checks();
    }

    fn spin_until(pred: impl Fn() -> bool) {
        let ctx = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            while ctx.pending() {
                ctx.iteration(false);
            }
            if pred() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(pred(), "timed out waiting for follow async state");
    }

    fn follow_tags_retry_and_recovery_checks() {
        use std::collections::VecDeque;
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        listener.set_nonblocking(true).expect("nonblocking");
        let origin = format!("http://{}", listener.local_addr().expect("addr"));
        let stop = Arc::new(AtomicBool::new(false));
        let tag_replies = Arc::new(Mutex::new(VecDeque::<&'static str>::from([
            // Page 1: initial fail -> inline retry fails -> inline retry succeeds -> later refresh fails.
            r#"{"code":-500,"message":"tags fail 1"}"#,
            r#"{"code":-500,"message":"tags fail 1b"}"#,
            r#"{"code":0,"data":[{"tagid":7,"name":"游戏区","count":3}]}"#,
            r#"{"code":-500,"message":"tags fail 2"}"#,
            // Page 2: initial fail -> main retry succeeds.
            r#"{"code":-500,"message":"tags fail 3"}"#,
            r#"{"code":0,"data":[{"tagid":9,"name":"科技","count":1}]}"#,
        ])));
        let list_replies = Arc::new(Mutex::new(VecDeque::<&'static str>::from([
            // Page 1: all_total arrives while tags have not loaded yet.
            r#"{"code":0,"data":{"total":5,"list":[{"mid":101,"uname":"UP甲","face":"","sign":"s","tag":[],"special":0}]}}"#,
            // Page 2: initial list fail -> main retry succeeds.
            r#"{"code":-500,"message":"list fail"}"#,
            r#"{"code":0,"data":{"total":1,"list":[{"mid":202,"uname":"UP乙","face":"","sign":"s","tag":[9],"special":0}]}}"#,
        ])));
        let stop_bg = Arc::clone(&stop);
        let tags_bg = Arc::clone(&tag_replies);
        let list_bg = Arc::clone(&list_replies);
        let worker = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while !stop_bg.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                let (mut stream, _) = match listener.accept() {
                    Ok(conn) => conn,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                        continue;
                    }
                    Err(_) => return,
                };
                // Best-effort mock socket timeouts; tests assert via spin_until.
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
                let mut buf = Vec::new();
                let mut chunk = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16384 {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let line = String::from_utf8_lossy(&buf)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned();
                let path = line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .split('?')
                    .next()
                    .unwrap_or("");
                let body = match path {
                    "/x/relation/tags" => tags_bg
                        .lock()
                        .expect("tags lock")
                        .pop_front()
                        .unwrap_or(r#"{"code":0,"data":[]}"#),
                    "/x/relation/followings" => list_bg
                        .lock()
                        .expect("list lock")
                        .pop_front()
                        .unwrap_or(r#"{"code":0,"data":{"total":0,"list":[]}}"#),
                    _ => r#"{"code":0,"data":{"total":0,"list":[]}}"#,
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                // Best-effort mock response write; client assertions catch dropped replies.
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let client = Client::new(bili_api::ClientConfig {
            api_base: origin,
            persist_session: false,
            ..bili_api::ClientConfig::default()
        })
        .expect("mock client");
        let cache = CoverCache::new(client.clone());

        // Case 1: First tags failure shows inline retry row and hides manage_btn.
        let view = FollowPage::new_offline(
            client.clone(),
            Rc::clone(&cache),
            adw::ToastOverlay::new(),
            42,
        );
        assert!(view.tags_retry_btn.has_css_class(theme::NEUTRAL_PILL));
        view.load_tags();
        assert!(view.tags_loading.get());
        assert!(!view.tags_retry_btn.is_sensitive());
        spin_until(|| !view.tags_loading.get());
        assert!(!view.tags_loaded.get());
        assert!(view.tag_bar.is_visible());
        assert!(view.tags_error_row.is_visible());
        assert!(!view.tag_scroll.is_visible());
        assert!(!view.manage_btn.is_visible());
        assert!(view.tags_retry_btn.is_sensitive());
        assert_eq!(view.test_toasts.borrow().len(), 1);

        // Main list landing with `all_total` before `tags_loaded` keeps error row intact.
        view.load_page();
        spin_until(|| view.items.n_items() == 1);
        assert_eq!(view.all_total.get(), Some(5));
        assert!(!view.tags_loaded.get());
        assert!(view.tags_error_row.is_visible());
        assert!(!view.tag_scroll.is_visible());
        assert!(!view.manage_btn.is_visible());

        // Search mode disables the inline retry button too, then restores it.
        view.source.borrow_mut().start_search("UP");
        view.sync_search_sensitivity();
        assert!(!view.tags_retry_btn.is_sensitive());
        view.source.borrow_mut().clear_search();
        view.sync_search_sensitivity();
        assert!(view.tags_retry_btn.is_sensitive());

        // A failing inline retry keeps error row visible, re-enables retry, and toasts.
        let before_retry_fail = view.test_toasts.borrow().len();
        view.tags_retry_btn.emit_clicked();
        assert!(view.tags_loading.get());
        assert!(!view.tags_retry_btn.is_sensitive());
        spin_until(|| !view.tags_loading.get());
        assert!(!view.tags_loaded.get());
        assert!(view.tags_error_row.is_visible());
        assert!(!view.tag_scroll.is_visible());
        assert!(!view.manage_btn.is_visible());
        assert!(view.tags_retry_btn.is_sensitive());
        assert_eq!(view.test_toasts.borrow().len(), before_retry_fail + 1);

        // Clicking inline retry again recovers chips (including `all_total`) and manage_btn.
        view.tags_retry_btn.emit_clicked();
        spin_until(|| !view.tags_loading.get());
        assert!(view.tags_loaded.get());
        assert!(view.tag_bar.is_visible());
        assert!(!view.tags_error_row.is_visible());
        assert!(view.tag_scroll.is_visible());
        assert!(view.manage_btn.is_visible());
        assert_eq!(view.tags.borrow().len(), 1);
        assert_eq!(view.tags.borrow()[0].id, 7);

        // Subsequent failure after tags_loaded keeps old chips and manage_btn.
        let before_toasts = view.test_toasts.borrow().len();
        view.load_tags();
        spin_until(|| !view.tags_loading.get());
        assert!(view.tags_loaded.get());
        assert!(view.tag_bar.is_visible());
        assert!(!view.tags_error_row.is_visible());
        assert!(view.tag_scroll.is_visible());
        assert!(view.manage_btn.is_visible());
        assert_eq!(view.tags.borrow().len(), 1);
        assert_eq!(view.test_toasts.borrow().len(), before_toasts + 1);
        view.teardown();

        // Case 2: Both initial list and tags fail -> main retry reloads both.
        let view2 = FollowPage::new_offline(client, cache, adw::ToastOverlay::new(), 42);
        view2.load_page();
        view2.load_tags();
        spin_until(|| {
            !view2.tags_loading.get() && view2.model.borrow().phase == FollowPhase::Failed
        });
        assert!(!view2.tags_loaded.get());
        assert!(view2.tags_error_row.is_visible());
        assert!(view2.retry_btn.is_visible());

        view2.retry_btn.emit_clicked();
        spin_until(|| !view2.tags_loading.get() && view2.items.n_items() == 1);
        assert!(view2.tags_loaded.get());
        assert!(!view2.tags_error_row.is_visible());
        assert!(view2.tag_scroll.is_visible());
        assert!(view2.manage_btn.is_visible());
        assert_eq!(view2.tags.borrow().len(), 1);
        assert_eq!(view2.tags.borrow()[0].id, 9);
        assert_eq!(view2.stack.visible_child_name().as_deref(), Some("list"));
        view2.teardown();

        stop.store(true, Ordering::Release);
        // Mock listener thread exits on `stop`; join result is not load-bearing.
        let _ = worker.join();
    }

    fn follow_unfollow_undo_checks() {
        use std::collections::VecDeque;
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        listener.set_nonblocking(true).expect("nonblocking");
        let origin = format!("http://{}", listener.local_addr().expect("addr"));
        let stop = Arc::new(AtomicBool::new(false));
        let recorded = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let modify_replies = Arc::new(Mutex::new(VecDeque::<&'static str>::from([
            // Case 4: delayed commit succeeds.
            r#"{"code":0,"message":"0"}"#,
            // Case 5: delayed commit fails -> automatic rollback.
            r#"{"code":-500,"message":"unfollow failed"}"#,
            // Case 6b: post-drop commit succeeds.
            r#"{"code":0,"message":"0"}"#,
            // Case 6c: post-drop commit fails -> delta(+1) rollback + overlay toast.
            r#"{"code":-500,"message":"post-drop unfollow failed"}"#,
        ])));
        let stop_bg = Arc::clone(&stop);
        let rec_bg = Arc::clone(&recorded);
        let mod_bg = Arc::clone(&modify_replies);
        let worker = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while !stop_bg.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                let (mut stream, _) = match listener.accept() {
                    Ok(conn) => conn,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                        continue;
                    }
                    Err(_) => return,
                };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(2)));
                let mut buf = Vec::new();
                let mut chunk = [0u8; 2048];
                let mut header_end = None;
                let mut content_len = 0usize;
                while buf.len() < 32768 {
                    match stream.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    if header_end.is_none()
                        && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos + 4);
                        let headers = String::from_utf8_lossy(&buf[..pos]);
                        for h in headers.lines() {
                            if let Some((k, v)) = h.split_once(':')
                                && k.eq_ignore_ascii_case("content-length")
                            {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(end) = header_end
                        && buf.len() >= end + content_len
                    {
                        break;
                    }
                }
                let raw = String::from_utf8_lossy(&buf);
                let first_line = raw.lines().next().unwrap_or("");
                let path = first_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .split('?')
                    .next()
                    .unwrap_or("")
                    .to_owned();
                let req_body = header_end
                    .map(|end| String::from_utf8_lossy(&buf[end..]).into_owned())
                    .unwrap_or_default();
                rec_bg
                    .lock()
                    .expect("rec lock")
                    .push((path.clone(), req_body));
                let body = match path.as_str() {
                    "/x/relation/tags" => {
                        r#"{"code":0,"data":[{"tagid":-10,"name":"特别关注","count":1},{"tagid":7,"name":"游戏区","count":1}]}"#
                    }
                    "/x/relation/modify" => mod_bg
                        .lock()
                        .expect("mod lock")
                        .pop_front()
                        .unwrap_or(r#"{"code":0,"message":"0"}"#),
                    _ => r#"{"code":0,"data":{"total":0,"list":[]}}"#,
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let client = Client::new(bili_api::ClientConfig {
            api_base: origin,
            persist_session: false,
            ..bili_api::ClientConfig::default()
        })
        .expect("mock client");
        client.load_session(&bili_api::Session::new(
            bili_api::Secret::new("test-sess"),
            bili_api::Secret::new("test-csrf"),
            "42".into(),
            "test-md5".into(),
            None,
            bili_api::Secret::new("test-refresh"),
        ));
        let cache = CoverCache::new(client.clone());

        let click_undo = |toast: &adw::Toast| {
            toast.emit_by_name::<()>("button-clicked", &[]);
            toast.dismiss();
        };

        // Case 1 & 2: Unfollow hides row immediately (0 network requests),
        // decrements all_total & delta(-1), and clicking Undo restores exact
        // index, groups, special star, and counts with 0 network requests.
        let view = FollowPage::new_offline(
            client.clone(),
            Rc::clone(&cache),
            adw::ToastOverlay::new(),
            42,
        );
        let deltas: Rc<RefCell<Vec<i32>>> = Rc::default();
        {
            let deltas = Rc::clone(&deltas);
            view.connect_following_delta(Rc::new(move |d| deltas.borrow_mut().push(d)));
        }
        let ticket = view.model.borrow_mut().begin_load().expect("ticket");
        let mut u1 = user(101);
        u1.uname = "UP甲".into();
        u1.tags = Some(vec![7]);
        u1.special = true;
        let mut u2 = user(102);
        u2.uname = "UP乙".into();
        u2.tags = Some(vec![]);
        view.on_loaded(
            ticket,
            bili_api::FollowingsPage {
                users: vec![u1.clone(), u2.clone()],
                total: 2,
            },
            false,
            true,
        );
        view.fill_tags(vec![
            FollowTag {
                id: -10,
                name: "特别关注".into(),
                count: 1,
            },
            FollowTag {
                id: 7,
                name: "游戏区".into(),
                count: 1,
            },
        ]);
        assert_eq!(view.items.n_items(), 2);
        assert_eq!(view.all_total.get(), Some(2));

        let card = FollowCard::new();
        view.start_unfollow(&card, 101);
        assert_eq!(view.items.n_items(), 1, "row hidden immediately");
        assert_eq!(view.all_total.get(), Some(1));
        assert_eq!(*deltas.borrow(), vec![-1]);
        assert!(view.pending_unfollows.borrow().contains(&101));
        assert!(view.test_toasts.borrow().iter().any(|m| m == "已取关 UP甲"));
        assert!(
            recorded.lock().expect("rec lock").is_empty(),
            "delayed unfollow must send 0 requests before toast finishes"
        );

        let toast1 = view
            .last_undo_toast
            .borrow_mut()
            .take()
            .expect("undo toast");
        click_undo(&toast1);
        assert!(!view.pending_unfollows.borrow().contains(&101));
        assert_eq!(view.items.n_items(), 2);
        assert_eq!(view.all_total.get(), Some(2));
        assert_eq!(*deltas.borrow(), vec![-1, 1]);
        let restored = view
            .items
            .item(0)
            .and_downcast::<FollowObject>()
            .expect("restored at index 0");
        assert_eq!(restored.item().mid, 101);
        assert!(restored.special(), "special star preserved on undo");
        assert_eq!(restored.tags(), Some(vec![7]));
        assert_eq!(view.stack.visible_child_name().as_deref(), Some("list"));
        assert!(
            recorded.lock().expect("rec lock").is_empty(),
            "undo within countdown must send 0 network requests"
        );

        // Case 2b: Unfollowing the sole row shows empty status; Undo restores "list".
        view.remove_mid(102);
        view.start_unfollow(&card, 101);
        assert_eq!(view.items.n_items(), 0);
        assert_eq!(view.stack.visible_child_name().as_deref(), Some("status"));
        let toast2 = view
            .last_undo_toast
            .borrow_mut()
            .take()
            .expect("undo toast 2");
        click_undo(&toast2);
        assert_eq!(view.items.n_items(), 1);
        assert_eq!(view.stack.visible_child_name().as_deref(), Some("list"));
        assert!(recorded.lock().expect("rec lock").is_empty());

        // Case 3: Reloading while mid is in pending_unfollows skips mid (no flash-back)
        // and keeps all_total adjusted.
        view.start_unfollow(&card, 101);
        assert!(view.pending_unfollows.borrow().contains(&101));
        view.model.borrow_mut().restart();
        view.items.remove_all();
        let reload_ticket = view.model.borrow_mut().begin_load().expect("reload ticket");
        view.on_loaded(
            reload_ticket,
            bili_api::FollowingsPage {
                users: vec![u1.clone(), u2.clone()],
                total: 2,
            },
            false,
            true,
        );
        assert_eq!(
            view.items.n_items(),
            1,
            "pending unfollow mid must be skipped on reload"
        );
        assert_eq!(
            view.items
                .item(0)
                .and_downcast::<FollowObject>()
                .expect("only u2")
                .item()
                .mid,
            102
        );
        assert_eq!(
            view.all_total.get(),
            Some(1),
            "all_total excludes pending unfollows on reload"
        );
        // Undo after generation changed restores count & clears pending without
        // inserting into the newer list generation.
        let toast3 = view
            .last_undo_toast
            .borrow_mut()
            .take()
            .expect("undo toast 3");
        click_undo(&toast3);
        assert!(!view.pending_unfollows.borrow().contains(&101));
        assert_eq!(view.all_total.get(), Some(2));
        assert_eq!(
            view.items.n_items(),
            1,
            "generation mismatch must not insert row into reloaded list"
        );
        assert!(recorded.lock().expect("rec lock").is_empty());

        // Case 4: Dismissing toast without Undo commits exactly 1 Unfollow
        // request, clears pending_unfollows, and refreshes tags.
        let before_reqs = recorded.lock().expect("rec lock").len();
        view.start_unfollow(&card, 102);
        assert!(view.pending_unfollows.borrow().contains(&102));
        let toast4 = view
            .last_undo_toast
            .borrow_mut()
            .take()
            .expect("undo toast 4");
        toast4.dismiss();
        spin_until(|| {
            !view.pending_unfollows.borrow().contains(&102)
                && !view.tags_loading.get()
                && recorded
                    .lock()
                    .expect("rec lock")
                    .iter()
                    .skip(before_reqs)
                    .any(|(p, _)| p == "/x/relation/tags")
        });
        {
            let reqs = recorded.lock().expect("rec lock");
            let new_reqs: Vec<_> = reqs.iter().skip(before_reqs).collect();
            let modify_reqs: Vec<_> = new_reqs
                .iter()
                .filter(|(p, _)| p == "/x/relation/modify")
                .collect();
            assert_eq!(modify_reqs.len(), 1, "exactly one unfollow commit");
            assert!(modify_reqs[0].1.contains("fid=102"));
            assert!(modify_reqs[0].1.contains("act=2"));
            assert!(
                new_reqs.iter().any(|(p, _)| p == "/x/relation/tags"),
                "successful commit must refresh tags"
            );
        }

        // Case 5: Delayed commit failure automatically rolls back row, stack,
        // all_total, delta(+1), clears pending_unfollows, and shows error toast.
        view.model.borrow_mut().restart();
        view.items.remove_all();
        let t5 = view.model.borrow_mut().begin_load().expect("t5");
        view.on_loaded(
            t5,
            bili_api::FollowingsPage {
                users: vec![u1.clone()],
                total: 1,
            },
            false,
            true,
        );
        let deltas_before_fail = deltas.borrow().len();
        let toasts_before_fail = view.test_toasts.borrow().len();
        view.start_unfollow(&card, 101);
        assert_eq!(view.items.n_items(), 0);
        assert_eq!(view.stack.visible_child_name().as_deref(), Some("status"));
        assert_eq!(view.all_total.get(), Some(0));
        // F5 must preserve the generation so a failed unfollow can restore its row.
        let generation = view.model.borrow().generation();
        view.refresh();
        assert_eq!(view.model.borrow().generation(), generation);
        let toast5 = view
            .last_undo_toast
            .borrow_mut()
            .take()
            .expect("undo toast 5");
        toast5.dismiss();
        spin_until(|| {
            !view.pending_unfollows.borrow().contains(&101)
                && view.items.n_items() == 1
                && view.test_toasts.borrow().len() >= toasts_before_fail + 2
        });
        assert_eq!(view.all_total.get(), Some(1));
        assert_eq!(view.stack.visible_child_name().as_deref(), Some("list"));
        assert_eq!(
            &deltas.borrow()[deltas_before_fail..],
            &[-1, 1],
            "failed commit must roll back delta(+1)"
        );
        let rolled = view
            .items
            .item(0)
            .and_downcast::<FollowObject>()
            .expect("rolled back row");
        assert_eq!(rolled.item().mid, 101);
        assert!(rolled.special(), "rollback keeps special star");
        assert_eq!(rolled.tags(), Some(vec![7]));
        assert!(
            view.test_toasts
                .borrow()
                .last()
                .is_some_and(|m| m.contains("-500") && !m.contains("unfollow failed")),
            "failed commit must show the error code without the server message"
        );
        view.teardown();
        drop(view);

        // Case 6a: After FollowPage is dropped (while AppWindow's ToastOverlay
        // survives), Undo still fires delta(+1) with 0 network calls.
        let reqs_before_6a = recorded.lock().expect("rec lock").len();
        let overlay_6a = adw::ToastOverlay::new();
        let deltas_6a: Rc<RefCell<Vec<i32>>> = Rc::default();
        let toast_6a = {
            let v =
                FollowPage::new_offline(client.clone(), Rc::clone(&cache), overlay_6a.clone(), 42);
            {
                let d = Rc::clone(&deltas_6a);
                v.connect_following_delta(Rc::new(move |delta| d.borrow_mut().push(delta)));
            }
            let t = v.model.borrow_mut().begin_load().expect("t6a");
            let mut u = user(303);
            u.uname = "UP丙".into();
            v.on_loaded(
                t,
                bili_api::FollowingsPage {
                    users: vec![u],
                    total: 1,
                },
                false,
                true,
            );
            v.start_unfollow(&FollowCard::new(), 303);
            let toast = v.last_undo_toast.borrow_mut().take().expect("toast 6a");
            v.teardown();
            toast
        };
        assert_eq!(*deltas_6a.borrow(), vec![-1]);
        click_undo(&toast_6a);
        assert_eq!(*deltas_6a.borrow(), vec![-1, 1]);
        assert_eq!(
            recorded.lock().expect("rec lock").len(),
            reqs_before_6a,
            "post-drop undo sends 0 network requests"
        );
        drop(overlay_6a);

        // Case 6b: After FollowPage is dropped (while AppWindow's ToastOverlay
        // survives), Commit still executes Unfollow.
        let reqs_before_6b = recorded.lock().expect("rec lock").len();
        let overlay_6b = adw::ToastOverlay::new();
        let deltas_6b: Rc<RefCell<Vec<i32>>> = Rc::default();
        let toast_6b = {
            let v =
                FollowPage::new_offline(client.clone(), Rc::clone(&cache), overlay_6b.clone(), 42);
            {
                let d = Rc::clone(&deltas_6b);
                v.connect_following_delta(Rc::new(move |delta| d.borrow_mut().push(delta)));
            }
            let t = v.model.borrow_mut().begin_load().expect("t6b");
            let mut u = user(404);
            u.uname = "UP丁".into();
            v.on_loaded(
                t,
                bili_api::FollowingsPage {
                    users: vec![u],
                    total: 1,
                },
                false,
                true,
            );
            v.start_unfollow(&FollowCard::new(), 404);
            let toast = v.last_undo_toast.borrow_mut().take().expect("toast 6b");
            v.teardown();
            toast
        };
        toast_6b.dismiss();
        spin_until(|| {
            recorded
                .lock()
                .expect("rec lock")
                .iter()
                .skip(reqs_before_6b)
                .any(|(p, body)| p == "/x/relation/modify" && body.contains("fid=404"))
        });
        assert_eq!(*deltas_6b.borrow(), vec![-1]);
        drop(overlay_6b);

        // Case 6c: After FollowPage is dropped, failed Commit rolls back delta(+1)
        // and posts an error toast to the surviving overlay.
        let overlay_6c = adw::ToastOverlay::new();
        let deltas_6c: Rc<RefCell<Vec<i32>>> = Rc::default();
        let toast_6c = {
            let v =
                FollowPage::new_offline(client.clone(), Rc::clone(&cache), overlay_6c.clone(), 42);
            {
                let d = Rc::clone(&deltas_6c);
                v.connect_following_delta(Rc::new(move |delta| d.borrow_mut().push(delta)));
            }
            let t = v.model.borrow_mut().begin_load().expect("t6c");
            let mut u = user(505);
            u.uname = "UP戊".into();
            v.on_loaded(
                t,
                bili_api::FollowingsPage {
                    users: vec![u],
                    total: 1,
                },
                false,
                true,
            );
            v.start_unfollow(&FollowCard::new(), 505);
            let toast = v.last_undo_toast.borrow_mut().take().expect("toast 6c");
            v.teardown();
            toast
        };
        toast_6c.dismiss();
        spin_until(|| *deltas_6c.borrow() == vec![-1, 1]);
        assert!(
            crate::toasts::any(),
            "post-drop failed commit must show error toast on overlay"
        );
        drop(overlay_6c);

        stop.store(true, Ordering::Release);
        let _ = worker.join();
    }

    fn follow_scroll_preservation_checks() {
        let client = Client::new(bili_api::ClientConfig {
            api_base: "http://127.0.0.1:1".into(),
            persist_session: false,
            ..bili_api::ClientConfig::default()
        })
        .expect("client");
        let cache = CoverCache::new(client.clone());
        let overlay = adw::ToastOverlay::new();
        let view = FollowPage::new_offline(client, cache, overlay.clone(), 42);
        let nav = adw::NavigationView::new();
        nav.add(view.nav_page());
        nav.set_hexpand(true);
        let rail_btn = gtk4::Button::with_label("Rail");
        let shell = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        shell.append(&rail_btn);
        shell.append(&nav);
        overlay.set_child(Some(&shell));

        let win = adw::ApplicationWindow::builder()
            .default_width(900)
            .default_height(700)
            .content(&overlay)
            .build();
        crate::app_window::reset_stale_focus_chain(win.upcast_ref());
        win.present();

        let ctx = glib::MainContext::default();
        let run_ms = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                glib::timeout_add_local_once(std::time::Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        let find_row_by_mid = |m: i64| -> Option<(gtk4::Widget, FollowCard)> {
            let row = view.find_list_row_widget(m)?;
            let card = row.first_child().and_downcast::<FollowCard>()?;
            Some((row, card))
        };
        fn find_button_by_label(w: &gtk4::Widget, label: &str) -> Option<gtk4::Button> {
            if let Some(b) = w.downcast_ref::<gtk4::Button>()
                && b.label().as_deref() == Some(label)
            {
                return Some(b.clone());
            }
            let mut c = w.first_child();
            while let Some(child) = c {
                if let Some(found) = find_button_by_label(&child, label) {
                    return Some(found);
                }
                c = child.next_sibling();
            }
            None
        }

        let users: Vec<FollowUser> = (1001..=1040)
            .map(|mid| {
                let mut u = user(mid);
                u.uname = format!("UP{mid}");
                u.sign = format!("简介 {mid}");
                u.tags = Some(vec![7]);
                u
            })
            .collect();
        let ticket = view.model.borrow_mut().begin_load().expect("ticket");
        // Mark `total = FOLLOWINGS_PS` so `FollowModel::end()` is true and
        // scrolling to the bottom in Case F does not trigger a page-2 fetch.
        view.on_loaded(
            ticket,
            bili_api::FollowingsPage {
                users,
                total: i64::from(FOLLOWINGS_PS),
            },
            false,
            true,
        );
        view.fill_tags(vec![FollowTag {
            id: 7,
            name: "游戏区".into(),
            count: 40,
        }]);
        run_ms(200);
        assert!(
            view.vadj.upper() > view.vadj.page_size() + 1000.0,
            "list must be tall enough to scroll (upper={}, page={})",
            view.vadj.upper(),
            view.vadj.page_size()
        );

        let frames = Rc::new(Cell::new(0u32));
        {
            let frames = Rc::clone(&frames);
            win.frame_clock()
                .expect("clock")
                .connect_after_paint(move |_| frames.set(frames.get() + 1));
        }

        // Case A: Scroll to middle, focus a visible middle row, open its UserRow
        // popover and click 「取关」 -> scroll stays near 900 (no jump to 0).
        view.vadj.set_value(900.0);
        run_ms(150);
        let (target_row, target_card) = find_row_by_mid(1014).expect("visible row 1014");
        let _ = target_row.grab_focus();
        run_ms(60);
        let before_unfollow = view.vadj.value();
        assert!(
            before_unfollow >= 600.0,
            "precondition: scrolled to middle (got {before_unfollow})"
        );

        let more: gtk4::MenuButton = target_card
            .user_row()
            .last_child()
            .and_downcast()
            .expect("more MenuButton");
        more.set_active(true);
        run_ms(80);
        let popover = more.popover().expect("popover");
        let unfollow_btn: gtk4::Button = popover
            .child()
            .expect("menu box")
            .last_child()
            .and_downcast()
            .expect("unfollow button");
        unfollow_btn.emit_clicked();
        run_ms(200);

        let after_unfollow = view.vadj.value();
        assert!(
            (after_unfollow - before_unfollow).abs() <= 90.0,
            "unfollow must stay near scroll offset (before={before_unfollow}, after={after_unfollow})"
        );
        assert!(
            view.focused_list_row().is_some(),
            "focus must stay on a surviving list row after unfollow"
        );

        // Case B: Click the real Toast 「撤销」 button -> row returns at original
        // index, scroll stays near pre-unfollow offset, focus returns to list,
        // and reopening a row popover works cleanly without jumping.
        let toast_w = overlay.last_child().expect("toast widget");
        let undo_btn = find_button_by_label(&toast_w, "撤销").expect("toast undo btn");
        let _ = undo_btn.grab_focus();
        run_ms(50);
        undo_btn.emit_clicked();
        run_ms(200);
        let after_undo = view.vadj.value();
        assert!(
            (after_undo - before_unfollow).abs() <= 90.0,
            "undo must preserve scroll offset (before={before_unfollow}, after={after_undo})"
        );
        assert_eq!(
            view.find_object_with_index(1014).map(|(idx, _)| idx),
            Some(13),
            "undone row must return to original index"
        );
        assert!(
            view.focused_list_row().is_some(),
            "undo from toast button must restore focus inside the list"
        );
        let (_, restored_card) = find_row_by_mid(1014).expect("restored row 1014 realized");
        let more_restored: gtk4::MenuButton = restored_card
            .user_row()
            .last_child()
            .and_downcast()
            .expect("restored more");
        more_restored.set_active(true);
        run_ms(60);
        more_restored.set_active(false);
        run_ms(60);
        assert!(
            (view.vadj.value() - after_undo).abs() <= 20.0,
            "reopening popover after undo must not jump scroll"
        );

        // Case C: `fill_tags` with only count updated keeps scroll & focus intact.
        let (row_1015, _) = find_row_by_mid(1015).expect("row 1015");
        let _ = row_1015.grab_focus();
        run_ms(60);
        let before_tags_count = view.vadj.value();
        view.fill_tags(vec![FollowTag {
            id: 7,
            name: "游戏区".into(),
            count: 39,
        }]);
        run_ms(150);
        assert!(
            (view.vadj.value() - before_tags_count).abs() <= 1.0,
            "count-only fill_tags must not disturb scroll (before={before_tags_count}, after={})",
            view.vadj.value()
        );
        assert_eq!(
            view.focused_list_row().and_then(|(_, mid)| mid),
            Some(1015),
            "count-only fill_tags must keep focus on row 1015"
        );

        // Case D: `fill_tags` with renamed custom tag updates visible row label
        // in place while keeping scroll & focus intact.
        let before_tags_rename = view.vadj.value();
        view.fill_tags(vec![FollowTag {
            id: 7,
            name: "单机游戏".into(),
            count: 39,
        }]);
        run_ms(150);
        assert!(
            (view.vadj.value() - before_tags_rename).abs() <= 20.0,
            "rename fill_tags must preserve scroll (before={before_tags_rename}, after={})",
            view.vadj.value()
        );
        assert_eq!(
            view.focused_list_row().and_then(|(_, mid)| mid),
            Some(1015),
            "rename fill_tags must keep focus on row 1015"
        );
        let (_, card_1015) = find_row_by_mid(1015).expect("row 1015 after rename");
        assert_eq!(
            card_1015.user_row().groups_label_text(),
            "单机游戏",
            "rename fill_tags must update visible row group text in place"
        );

        // Case E: `refresh_row` (used by 设置分组) on focused row preserves scroll & focus.
        let before_refresh = view.vadj.value();
        view.refresh_row(1015);
        run_ms(150);
        assert!(
            (view.vadj.value() - before_refresh).abs() <= 1.0,
            "refresh_row must preserve scroll (before={before_refresh}, after={})",
            view.vadj.value()
        );
        assert_eq!(
            view.focused_list_row().and_then(|(_, mid)| mid),
            Some(1015),
            "refresh_row must keep focus on row 1015"
        );

        // Case F: Unfollowing the last row at the bottom of the list stays at bottom.
        view.vadj
            .set_value(view.vadj.upper() - view.vadj.page_size());
        run_ms(150);
        let last_before = view.vadj.value();
        assert!(last_before > 1500.0, "scrolled to bottom ({last_before})");
        let (last_row, last_card) = find_row_by_mid(1040).expect("last row 1040");
        let _ = last_row.grab_focus();
        run_ms(60);
        view.start_unfollow(&last_card, 1040);
        run_ms(150);
        let last_after = view.vadj.value();
        assert!(
            (last_after - last_before).abs() <= 120.0 && last_after > 1500.0,
            "unfollowing last row must stay at bottom (before={last_before}, after={last_after})"
        );
        // Case G: `remove_mid_with_index` does NOT steal focus from `search_entry`,
        // and `restore_focus_from_toast` never steals focus from `rail_btn` (outside
        // `nav_page` but inside `overlay.child()`) or on background commit failure.
        view.search_btn.set_active(true);
        let _ = view.search_entry.grab_focus();
        run_ms(50);
        assert!(
            gtk4::prelude::GtkWindowExt::focus(&win)
                .is_some_and(|w| w.is_ancestor(&view.search_entry)
                    || w == *view.search_entry.upcast_ref::<gtk4::Widget>()),
            "precondition: search_entry holds focus"
        );
        view.remove_mid(1039);
        run_ms(50);
        assert!(
            gtk4::prelude::GtkWindowExt::focus(&win)
                .is_some_and(|w| w.is_ancestor(&view.search_entry)
                    || w == *view.search_entry.upcast_ref::<gtk4::Widget>()),
            "removing a row must not steal focus from search_entry"
        );
        view.search_btn.set_active(false);
        run_ms(50);

        let _ = rail_btn.grab_focus();
        run_ms(50);
        assert_eq!(
            gtk4::prelude::GtkWindowExt::focus(&win),
            Some(rail_btn.clone().upcast::<gtk4::Widget>()),
            "precondition: rail_btn holds focus"
        );
        view.restore_focus_from_toast();
        assert_eq!(
            gtk4::prelude::GtkWindowExt::focus(&win),
            Some(rail_btn.clone().upcast::<gtk4::Widget>()),
            "restore_focus_from_toast must not steal focus from shell Rail"
        );
        // Simulate a delayed commit failure rollback while focus is None: must not grab focus.
        gtk4::prelude::GtkWindowExt::set_focus(&win, None::<&gtk4::Widget>);
        let snap_1039 = UndoSnapshot {
            obj: FollowObject::new(user(1039)),
            index: 38,
            generation: view.model.borrow().generation(),
        };
        rollback_unfollow(&Rc::downgrade(&view), None, &snap_1039, false);
        assert!(
            gtk4::prelude::GtkWindowExt::focus(&win).is_none(),
            "failed delayed commit rollback must not steal focus"
        );

        // Case H: Deleting a custom tag updates realized rows to clear its label,
        // and removing the first row (index 0) while focused hands focus to row 1.
        view.vadj.set_value(0.0);
        run_ms(150);
        view.fill_tags(vec![]);
        run_ms(100);
        let (first_row, first_card) = find_row_by_mid(1001).expect("first row 1001");
        assert_eq!(
            first_card.user_row().groups_label_text(),
            "",
            "deleting custom tag must clear group label on realized rows"
        );
        let _ = first_row.grab_focus();
        run_ms(50);
        view.remove_mid(1001);
        run_ms(100);
        assert_eq!(
            view.focused_list_row().and_then(|(_, mid)| mid),
            Some(1002),
            "removing focused first row must move focus to row 1"
        );
        assert!(
            view.vadj.value() <= 1.0,
            "removing first row must keep scroll at top"
        );

        // Clean up the pending undo toast so no network task lingers and check idle paints.
        crate::toasts::discard_undo_toasts();
        run_ms(900);
        frames.set(0);
        run_ms(600);
        assert_eq!(
            frames.get(),
            0,
            "follow page must emit 0 paints once unfollow/undo settles"
        );

        view.teardown();
        win.close();
    }
}
