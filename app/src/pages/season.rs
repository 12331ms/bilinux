//! Season / series detail page: static collection header (cover, type tag,
//! title, optional description, total & update date, sort dropdown,
//! 「播放全部」), followed by a virtualized video grid (`FeedGridView`
//! with `hide_owner: true`).
//!
//! Pushed from a UP space page's 合集和系列 tab. Each push gets a unique
//! navigation tag so multiple collection pages can coexist in the stack.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use bili_api::{
    Client, CollectionArchive, CollectionArchivesPage, CollectionKind, CollectionMeta,
    CollectionSort, SEASON_ARCHIVES_PS, SpaceCollection,
};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::feed_model::{
    ScrollTrigger, content_shorter_than_viewport, format_card_pubdate, format_views,
};
use crate::pages::home::{FeedObject, GridOptions, install_css, watch_later_menu};
use crate::play_queue::{self, PlayQueue, QUEUE_MAX};
use crate::runtime;
use crate::subscribe_button::{OnSubscriptionChanged, SubTarget, SubscribeButton};
use crate::tab_open::TabOpenHooks;
use crate::theme;
use crate::vod::{self, VodRequest};
use crate::widgets::cover_picture::CoverPicture;
use crate::widgets::creator_button::CreatorButton;
use crate::widgets::feed_card::COVER_RADIUS;
use crate::widgets::feed_grid_view::FeedGridView;
use crate::widgets::filter_bar::style_dropdown;
use crate::widgets::grid_end::GridEndOverlay;
use crate::widgets::stats_row::local_now;

const HEADER_COVER_W: i32 = 176;
const HEADER_COVER_H: i32 = HEADER_COVER_W * 9 / 16;
const HEADER_CLAMP_MAX: i32 = 952;
const MAX_EMPTY_BATCHES: u32 = 3;

static SEASON_TAG_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeasonArchivesTicket {
    pub generation: u32,
    pub page: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeasonPhase {
    Idle,
    Loading,
    Failed,
}

/// Pagination state machine for one season/series + sort order.
#[derive(Debug)]
pub struct SeasonArchivesModel {
    phase: SeasonPhase,
    next_page: u32,
    generation: u32,
    seen: HashSet<String>,
    total: Option<u64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
    sort: CollectionSort,
}

impl Default for SeasonArchivesModel {
    fn default() -> Self {
        Self::new()
    }
}

impl SeasonArchivesModel {
    pub fn new() -> Self {
        Self {
            phase: SeasonPhase::Idle,
            next_page: 1,
            generation: 0,
            seen: HashSet::new(),
            total: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
            sort: CollectionSort::Default,
        }
    }

    pub fn sort(&self) -> CollectionSort {
        self.sort
    }

    pub fn set_sort(&mut self, sort: CollectionSort) {
        self.sort = sort;
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    fn past_last_page(&self) -> bool {
        self.total.is_some_and(|t| {
            u64::from(self.next_page.saturating_sub(1)) * u64::from(SEASON_ARCHIVES_PS) >= t
        })
    }

    pub fn begin_load(&mut self) -> Option<SeasonArchivesTicket> {
        if self.phase == SeasonPhase::Loading || self.end {
            return None;
        }
        if self.past_last_page() {
            self.end = true;
            return None;
        }
        self.phase = SeasonPhase::Loading;
        Some(SeasonArchivesTicket {
            generation: self.generation,
            page: self.next_page,
        })
    }

    pub fn loaded(
        &mut self,
        ticket: SeasonArchivesTicket,
        page: CollectionArchivesPage,
    ) -> Option<Vec<CollectionArchive>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = SeasonPhase::Idle;
        self.total = Some(page.total);
        let clamped = page.clamped(ticket.page);
        if !clamped {
            self.next_page = self.next_page.saturating_add(1);
        }
        let server_empty = page.items.is_empty();
        let mut fresh = Vec::new();
        for item in page.items {
            if self.seen.insert(item.bvid.clone()) {
                fresh.push(item);
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        let last = u64::from(ticket.page) * u64::from(SEASON_ARCHIVES_PS) >= page.total;
        self.end = clamped || last || server_empty || self.empty_streak >= MAX_EMPTY_BATCHES;
        Some(fresh)
    }

    pub fn failed(&mut self, ticket: SeasonArchivesTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = SeasonPhase::Failed;
        true
    }

    pub fn restart(&mut self) {
        self.phase = SeasonPhase::Idle;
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
        !self.end && self.phase != SeasonPhase::Loading && !self.past_last_page()
    }

    pub fn end(&self) -> bool {
        self.end
    }
}

#[derive(Default)]
struct Handlers {
    open_prepared: Option<Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>>,
    open_space: Option<Rc<dyn Fn(i64, String)>>,
}

pub struct SeasonPage {
    nav_page: adw::NavigationPage,
    toasts: adw::ToastOverlay,
    client: Client,
    cache: Rc<CoverCache>,
    mid: i64,
    kind: CollectionKind,
    collection_id: i64,
    owner_name: String,
    model: RefCell<SeasonArchivesModel>,
    handlers: Rc<RefCell<Handlers>>,
    opening: Cell<bool>,
    spinner: gtk4::Spinner,
    header_cover: CoverPicture,
    header_cover_url: RefCell<String>,
    header_cover_req: Rc<RefCell<Option<String>>>,
    header_title: gtk4::Label,
    header_creator: Rc<CreatorButton>,
    header_intro: gtk4::Label,
    header_meta: gtk4::Label,
    current_title: RefCell<String>,
    current_intro: RefCell<String>,
    current_total: Cell<u64>,
    current_updated_at: Cell<i64>,
    order_drop: gtk4::DropDown,
    play_all_btn: gtk4::Button,
    play_all_toast: RefCell<Option<adw::Toast>>,
    /// 「订阅」 / 「已订阅」 before 「播放全部」: someone else's season only.
    subscribe: Option<Rc<SubscribeButton>>,
    /// The one state lookup (first loaded archive's relation) was sent.
    sub_lookup: Cell<bool>,
    stack: gtk4::Stack,
    grid_end: GridEndOverlay,
    status: adw::StatusPage,
    status_spinner: gtk4::Spinner,
    retry_btn: gtk4::Button,
    items: gio::ListStore,
    grid: FeedGridView,
    vadj: gtk4::Adjustment,
}

impl Drop for SeasonPage {
    fn drop(&mut self) {
        if let Some(toast) = self.play_all_toast.get_mut().take() {
            toast.dismiss();
        }
    }
}

/// Who the page is for and what is known about the subscription.
#[derive(Debug, Clone, Copy)]
pub struct SeasonViewer {
    /// Logged-in mid; 0 when logged out.
    pub own_mid: i64,
    /// Subscription state the opener already knows (the subscription
    /// list: `Some(true)`); `None` looks it up once.
    pub subscribed_hint: Option<bool>,
}

impl SeasonPage {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        collection: SpaceCollection,
        owner_name: &str,
        owner_face: &str,
        viewer: SeasonViewer,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        Self::build(
            client, cache, toasts, collection, owner_name, owner_face, viewer, false, tab_open,
        )
    }

    #[cfg(test)]
    pub(crate) fn new_offline(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        collection: SpaceCollection,
        owner_name: &str,
        owner_face: &str,
        viewer: SeasonViewer,
    ) -> Rc<Self> {
        Self::build(
            client, cache, toasts, collection, owner_name, owner_face, viewer, true, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        collection: SpaceCollection,
        owner_name: &str,
        owner_face: &str,
        viewer: SeasonViewer,
        offline: bool,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        theme::install();
        install_css();

        let heading = collection.kind.label();
        let title_label = gtk4::Label::new(Some(heading));
        let spinner = gtk4::Spinner::builder().visible(false).build();
        let title_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        title_box.append(&title_label);
        title_box.append(&spinner);
        let header_bar = crate::widgets::page_chrome::header_bar();
        header_bar.set_title_widget(Some(&title_box));

        let header = build_season_header(&collection, owner_name, owner_face, &cache);
        let subscribe = season_shows_subscribe(collection.kind, collection.mid, viewer.own_mid)
            .then(|| {
                let button = SubscribeButton::new(
                    client.clone(),
                    toasts.clone(),
                    SubTarget::Season(collection.id),
                );
                if let Some(subscribed) = viewer.subscribed_hint {
                    button.set_subscribed(subscribed);
                }
                header
                    .controls
                    .insert_child_after(button.widget(), Some(&header.spacer));
                button
            });

        let items = gio::ListStore::new::<FeedObject>();
        let grid = FeedGridView::new(
            &items,
            &cache,
            GridOptions {
                on_owner: None,
                hide_owner: true,
                card_menu: Some(watch_later_menu(&client, &toasts, tab_open)),
            },
        );
        let scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&scrolled);
        scrolled.set_child(Some(&grid));
        scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        scrolled.set_vexpand(true);
        let vadj = scrolled.vadjustment().clone();
        let grid_end = GridEndOverlay::for_widget(&scrolled, &grid);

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
        stack.set_vexpand(true);
        stack.set_hexpand(true);
        stack.add_named(grid_end.widget(), Some("grid"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");

        let page_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        page_box.append(&header.wrap);
        page_box.append(&stack);

        let toolbar =
            crate::widgets::page_chrome::page_toolbar(&header_bar, &[], page_box.upcast_ref());

        let kind_slug = match collection.kind {
            CollectionKind::Season => "season",
            CollectionKind::Series => "series",
        };
        let tag = format!(
            "season-{kind_slug}-{}-{}",
            collection.id,
            SEASON_TAG_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let nav_page = adw::NavigationPage::with_tag(&toolbar, heading, &tag);

        let this = Rc::new(Self {
            nav_page,
            toasts,
            client,
            cache,
            mid: collection.mid,
            kind: collection.kind,
            collection_id: collection.id,
            owner_name: owner_name.to_owned(),
            model: RefCell::new(SeasonArchivesModel::new()),
            handlers: Rc::new(RefCell::new(Handlers::default())),
            opening: Cell::new(false),
            spinner,
            header_cover: header.cover,
            header_cover_url: RefCell::new(collection.cover.clone()),
            header_cover_req: Rc::new(RefCell::new(None)),
            header_title: header.title,
            header_creator: header.creator,
            header_intro: header.intro,
            header_meta: header.meta,
            current_title: RefCell::new(collection.title),
            current_intro: RefCell::new(collection.description),
            current_total: Cell::new(collection.total),
            current_updated_at: Cell::new(collection.updated_at),
            order_drop: header.order,
            play_all_btn: header.play_all,
            play_all_toast: RefCell::new(None),
            subscribe,
            sub_lookup: Cell::new(false),
            stack,
            grid_end,
            status,
            status_spinner,
            retry_btn: retry_btn.clone(),
            items,
            grid,
            vadj,
        });

        this.bind_widgets(retry_btn);
        if !offline {
            this.trigger_header_cover();
            this.load_page();
        }
        this
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    pub fn teardown(&self) {
        self.status_spinner.stop();
        self.spinner.stop();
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

    /// A subscribe / unsubscribe on this season went through.
    pub fn connect_subscription_changed(&self, f: OnSubscriptionChanged) {
        if let Some(button) = &self.subscribe {
            button.connect_changed(f);
        }
    }

    /// No hint from the opener: ask once, with the first loaded archive
    /// (there is no lookup by season id). Not repeated on a sort change;
    /// on failure the button stays hidden.
    fn lookup_subscription(self: &Rc<Self>, first: &CollectionArchive) {
        let Some(button) = &self.subscribe else {
            return;
        };
        if button.model().known() || self.sub_lookup.replace(true) {
            return;
        }
        let aid = u64::try_from(first.aid).unwrap_or(0);
        let bvid = first.bvid.clone();
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.archive_relation(aid, &bvid).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            let Some(button) = &this.subscribe else {
                return;
            };
            match result {
                Ok(Ok(relation)) => {
                    tracing::debug!(
                        season = this.collection_id,
                        subscribed = relation.season_fav,
                        "season subscription looked up"
                    );
                    if !button.model().known() {
                        button.set_subscribed(relation.season_fav);
                    }
                }
                Ok(Err(e)) => tracing::warn!(error = %e, "season subscription lookup failed"),
                Err(e) => tracing::warn!(error = %e, "season subscription lookup join failed"),
            }
        });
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
            let weak = Rc::downgrade(self);
            self.header_creator.connect_open_space(move |mid, name| {
                if let Some(this) = weak.upgrade()
                    && let Some(open) = this.handlers.borrow().open_space.clone()
                {
                    open(mid, name);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.header_cover.set_width_callback(move |w| {
                if let Some(this) = weak.upgrade() {
                    this.request_header_cover(w);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            retry_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.retry();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.order_drop.connect_selected_notify(move |drop| {
                if let Some(this) = weak.upgrade() {
                    this.on_sort_changed(drop.selected());
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.play_all_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.start_play_all();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.grid.connect_activate(move |_, position| {
                if let Some(this) = weak.upgrade() {
                    this.on_activate(position);
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.vadj.connect_value_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.on_scroll();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.vadj.connect_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.autofill_if_short();
                }
            });
        }
    }

    fn trigger_header_cover(&self) {
        let base = self.header_cover_url.borrow().clone();
        if base.is_empty() {
            return;
        }
        self.header_cover.forget_reported_width();
        self.header_cover.queue_draw();
        if self.header_cover.width() > 0 {
            self.request_header_cover(self.header_cover.width());
        }
    }

    fn request_header_cover(&self, cover_w: i32) {
        let base = self.header_cover_url.borrow().clone();
        if base.is_empty() {
            return;
        }
        self.cache.request_picture(
            &self.header_cover,
            &self.header_cover_req,
            &base,
            cover_w.max(HEADER_COVER_W),
        );
    }

    fn on_sort_changed(self: &Rc<Self>, selected: u32) {
        let Some(sort) = usize::try_from(selected)
            .ok()
            .and_then(|i| CollectionSort::ALL.get(i).copied())
        else {
            return;
        };
        {
            let mut model = self.model.borrow_mut();
            if model.sort() == sort {
                return;
            }
            model.set_sort(sort);
            model.restart();
        }
        self.reload_list();
    }

    fn retry(self: &Rc<Self>) {
        self.model.borrow_mut().restart();
        self.reload_list();
    }

    fn sync_end_footer(&self) {
        self.grid_end
            .set_end(self.model.borrow().end(), self.items.n_items() > 0);
    }

    pub fn refresh(self: &Rc<Self>) {
        if self.opening.get()
            || self
                .subscribe
                .as_ref()
                .is_some_and(|sub| sub.model().busy())
        {
            return;
        }
        self.retry();
    }

    fn reload_list(self: &Rc<Self>) {
        self.items.remove_all();
        self.sync_end_footer();
        self.vadj.set_value(0.0);
        self.show_status_loading();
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
        let mid = self.mid;
        let kind = self.kind;
        let id = self.collection_id;
        let sort = self.model.borrow().sort();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                client
                    .collection_archives(mid, kind, id, ticket.page, sort)
                    .await
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_loaded(ticket, page),
                Ok(Err(ref e)) => this.on_failed(ticket, &collection_error_message(e)),
                Err(e) => this.on_failed(ticket, &format!("season join: {e}")),
            }
        });
    }

    fn on_loaded(self: &Rc<Self>, ticket: SeasonArchivesTicket, page: CollectionArchivesPage) {
        let meta = page.meta.clone();
        let total = page.total;
        let Some(fresh) = self.model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        self.apply_meta(meta, total);
        if let Some(first) = fresh.first() {
            self.lookup_subscription(first);
        }
        for item in fresh {
            self.items.append(&FeedObject::new(
                item.into_feed_item(&self.owner_name, self.mid),
            ));
        }
        self.sync_end_footer();
        if self.items.n_items() > 0 {
            self.status_spinner.stop();
            self.stack.set_visible_child_name("grid");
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

    /// Fill any missing header fields from `data.meta` without clobbering an
    /// already-displayed title or cover on subsequent pages.
    fn apply_meta(&self, meta: Option<CollectionMeta>, page_total: u64) {
        let mut total = if page_total > 0 {
            page_total
        } else {
            self.current_total.get()
        };
        let mut updated_at = self.current_updated_at.get();

        if let Some(meta) = meta {
            if self.current_title.borrow().is_empty() && !meta.title.is_empty() {
                *self.current_title.borrow_mut() = meta.title.clone();
                self.header_title.set_label(&meta.title);
            }
            if self.current_intro.borrow().is_empty() && !meta.description.is_empty() {
                *self.current_intro.borrow_mut() = meta.description.clone();
                self.header_intro.set_label(&meta.description);
                self.header_intro.set_visible(true);
            }
            if self.header_cover_url.borrow().is_empty() && !meta.cover.is_empty() {
                *self.header_cover_url.borrow_mut() = meta.cover;
                self.trigger_header_cover();
            }
            if meta.total > 0 {
                total = meta.total;
            }
            if meta.updated_at > 0 && updated_at <= 0 {
                updated_at = meta.updated_at;
            }
        }

        self.current_total.set(total);
        self.current_updated_at.set(updated_at);
        let (now, offset) = local_now();
        self.header_meta
            .set_label(&format_season_meta(total, updated_at, now, offset));
    }

    fn on_failed(self: &Rc<Self>, ticket: SeasonArchivesTicket, message: &str) {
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

    fn on_activate(self: &Rc<Self>, position: u32) {
        let Some(object) = self.items.item(position).and_downcast::<FeedObject>() else {
            return;
        };
        if self.opening.replace(true) {
            return;
        }
        self.set_busy(true);
        self.launch(object.item().bvid.clone(), None);
    }

    /// 「播放全部」: collect every page in the current sort order (up to
    /// `QUEUE_MAX`), then open item 0 with the queue.
    fn start_play_all(self: &Rc<Self>) {
        if self.opening.replace(true) {
            return;
        }
        self.set_busy(true);
        *self.play_all_toast.borrow_mut() = Some(crate::toasts::show_persistent(
            &self.toasts,
            "正在准备播放列表…",
        ));
        let (generation, sort) = {
            let model = self.model.borrow();
            (model.generation(), model.sort())
        };
        let client = self.client.clone();
        let mid = self.mid;
        let kind = self.kind;
        let id = self.collection_id;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(
                    async move { collect_collection(&client, mid, kind, id, sort).await },
                )
                .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            let items = match result {
                Ok(Ok(items)) => items,
                Ok(Err(e)) => {
                    this.end_open();
                    this.toast(&collection_error_message(&e));
                    return;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "season play-all join failed");
                    this.end_open();
                    this.toast("后台任务失败");
                    return;
                }
            };
            if this.model.borrow().generation() != generation {
                tracing::debug!("season play-all: sort changed, queue dropped");
                this.end_open();
                return;
            }
            let title = format!("{}：{}", this.kind.label(), this.current_title.borrow());
            let Some(queue) = PlayQueue::new(&title, play_queue::from_collection(&items)) else {
                this.end_open();
                this.toast("没有可播放的视频");
                return;
            };
            tracing::debug!(items = queue.items.len(), "season play-all queue built");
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
                    tracing::debug!("season play-all: sort changed while preparing, queue dropped");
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

    fn set_busy(&self, busy: bool) {
        self.grid.set_sensitive(!busy);
        self.order_drop.set_sensitive(!busy);
        self.play_all_btn.set_sensitive(!busy);
        self.spinner.set_visible(busy);
        if busy {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
    }

    fn end_open(&self) {
        self.opening.set(false);
        if let Some(toast) = self.play_all_toast.borrow_mut().take() {
            toast.dismiss();
        }
        self.set_busy(false);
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
        let empty_title = match self.kind {
            CollectionKind::Season => "这个合集还没有视频",
            CollectionKind::Series => "这个系列还没有视频",
        };
        self.status.set_icon_name(Some(crate::icons::VIDEO));
        self.status.set_title(empty_title);
        self.status.set_description(None);
        self.status.set_child(None::<&gtk4::Widget>);
        self.stack.set_visible_child_name("status");
    }
}

struct SeasonHeader {
    wrap: gtk4::Box,
    cover: CoverPicture,
    title: gtk4::Label,
    creator: Rc<CreatorButton>,
    intro: gtk4::Label,
    meta: gtk4::Label,
    order: gtk4::DropDown,
    spacer: gtk4::Box,
    play_all: gtk4::Button,
    /// `[order] [spacer] [subscribe] [play_all]`: the subscribe button is
    /// inserted after `spacer` when applicable.
    controls: gtk4::Box,
}

/// Seasons can be subscribed, series cannot; never one's own, and only
/// with a session and a known creator.
fn season_shows_subscribe(kind: CollectionKind, owner_mid: i64, own_mid: i64) -> bool {
    kind == CollectionKind::Season && own_mid > 0 && owner_mid > 0 && owner_mid != own_mid
}

fn build_season_header(
    collection: &SpaceCollection,
    owner_name: &str,
    owner_face: &str,
    cache: &Rc<CoverCache>,
) -> SeasonHeader {
    let cover = CoverPicture::new();
    cover.add_css_class("bilinux-cover");
    cover.set_radius(COVER_RADIUS);
    cover.set_fixed_size(HEADER_COVER_W, HEADER_COVER_H);
    cover.set_hexpand(false);
    cover.set_vexpand(false);
    cover.set_valign(gtk4::Align::Start);

    let type_tag = gtk4::Label::builder()
        .label(collection.kind.label())
        .halign(gtk4::Align::Start)
        .valign(gtk4::Align::Center)
        .css_classes([theme::COLLECTION_TAG])
        .build();
    if collection.kind == CollectionKind::Series {
        type_tag.add_css_class(theme::COLLECTION_TAG_SERIES);
    }

    let title = gtk4::Label::builder()
        .label(&collection.title)
        .wrap(true)
        .lines(2)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .xalign(0.0)
        .hexpand(true)
        .css_classes([theme::FAV_HEADER_TITLE])
        .build();

    let creator = CreatorButton::new();
    creator.set_creator(collection.mid, owner_name, owner_face, cache);

    let intro_trimmed = collection.description.trim();
    let intro = gtk4::Label::builder()
        .label(intro_trimmed)
        .wrap(true)
        .lines(2)
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .xalign(0.0)
        .hexpand(true)
        .css_classes(["caption", "dim-label"])
        .visible(!intro_trimmed.is_empty())
        .build();

    let (now, offset) = local_now();
    let meta = gtk4::Label::builder()
        .label(format_season_meta(
            collection.total,
            collection.updated_at,
            now,
            offset,
        ))
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .xalign(0.0)
        .single_line_mode(true)
        .hexpand(true)
        .css_classes(["caption", "dim-label"])
        .build();

    let labels: Vec<&str> = CollectionSort::ALL.iter().map(|o| o.label()).collect();
    let order = gtk4::DropDown::from_strings(&labels);
    order.set_tooltip_text(Some("排序"));
    order.set_halign(gtk4::Align::Start);
    style_dropdown(&order);
    let spacer = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    let play_all = gtk4::Button::builder()
        .label("播放全部")
        .css_classes(["pill", "suggested-action"])
        .valign(gtk4::Align::Center)
        .build();
    let controls = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .margin_top(12)
        .build();
    controls.append(&order);
    controls.append(&spacer);
    controls.append(&play_all);

    let lines = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(6)
        .valign(gtk4::Align::Start)
        .hexpand(true)
        .build();
    lines.append(&type_tag);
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
        .build();
    wrap.append(&clamp);
    wrap.append(&gtk4::Separator::new(gtk4::Orientation::Horizontal));

    SeasonHeader {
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

pub(crate) fn format_season_meta(total: u64, updated_at: i64, now: i64, utc_offset: i64) -> String {
    let count = format!("共 {} 个视频", format_views(total));
    match format_card_pubdate(updated_at, now, utc_offset) {
        Some(date) => format!("{count} · 更新于 {date}"),
        None => count,
    }
}

async fn collect_collection(
    client: &Client,
    mid: i64,
    kind: CollectionKind,
    id: i64,
    sort: CollectionSort,
) -> bili_api::Result<Vec<CollectionArchive>> {
    let mut model = SeasonArchivesModel::new();
    model.set_sort(sort);
    let mut out = Vec::new();
    let mut queueable = 0usize;
    while let Some(ticket) = model.begin_load() {
        let page = client
            .collection_archives(mid, kind, id, ticket.page, sort)
            .await?;
        let Some(fresh) = model.loaded(ticket, page) else {
            break;
        };
        queueable += fresh
            .iter()
            .filter(|item| play_queue::collection_queueable(item))
            .count();
        out.extend(fresh);
        if queueable > QUEUE_MAX {
            break;
        }
    }
    Ok(out)
}

fn collection_error_message(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        e => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libadwaita::prelude::NavigationPageExt;

    const CST: i64 = 8 * 3600;

    fn archive(bvid: &str) -> CollectionArchive {
        CollectionArchive {
            aid: 1,
            bvid: bvid.to_owned(),
            title: bvid.to_owned(),
            cover: String::new(),
            duration: 60,
            view: 100,
            danmaku: None,
            pubdate: 1_700_000_000,
        }
    }

    fn page(echo: u32, total: u64, bvids: &[&str]) -> CollectionArchivesPage {
        CollectionArchivesPage {
            meta: None,
            items: bvids.iter().map(|b| archive(b)).collect(),
            page: echo,
            total,
        }
    }

    #[test]
    fn archives_model_dedups_and_stops_by_total() {
        let mut m = SeasonArchivesModel::new();
        let t1 = m.begin_load().expect("page 1");
        assert_eq!(t1.page, 1);
        assert!(m.begin_load().is_none(), "in flight blocks second load");
        let fresh = m
            .loaded(t1, page(1, 31, &["BV1a", "BV1b", "BV1a"]))
            .expect("fresh");
        assert_eq!(fresh.len(), 2);
        assert!(!m.end());
        assert!(m.can_autofill());

        let t2 = m.begin_load().expect("page 2");
        assert_eq!(t2.page, 2);
        let fresh = m.loaded(t2, page(2, 31, &["BV1b", "BV1c"])).expect("fresh");
        assert_eq!(fresh.len(), 1);
        assert!(m.end());
        assert!(!m.can_autofill());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn archives_model_sort_restart_drops_stale_and_handles_clamp() {
        let mut m = SeasonArchivesModel::new();
        let t1 = m.begin_load().expect("page 1");
        m.loaded(t1, page(1, 61, &["BV1a"])).expect("fresh");
        let stale = m.begin_load().expect("page 2");
        m.set_sort(CollectionSort::Reverse);
        m.restart();
        assert_eq!(m.sort(), CollectionSort::Reverse);
        assert!(m.loaded(stale, page(2, 61, &["BV1z"])).is_none());
        assert!(!m.failed(stale));

        let t1 = m.begin_load().expect("restarted page 1");
        assert_eq!(t1.page, 1);
        m.loaded(t1, page(1, 61, &["BV1a"])).expect("fresh");
        let t2 = m.begin_load().expect("page 2");
        m.loaded(t2, page(1, 61, &["BV1a", "BV1b"]))
            .expect("clamped");
        assert!(m.end());
    }

    #[test]
    fn subscribe_only_for_someone_elses_season() {
        use CollectionKind::{Season, Series};
        assert!(season_shows_subscribe(Season, 100, 7));
        assert!(!season_shows_subscribe(Series, 100, 7), "series cannot");
        assert!(!season_shows_subscribe(Season, 7, 7), "own season");
        assert!(!season_shows_subscribe(Season, 100, 0), "logged out");
        assert!(!season_shows_subscribe(Season, 0, 7), "creator unknown");
    }

    #[test]
    fn meta_formatting_handles_missing_and_present_date() {
        let now = 1_795_000_000;
        assert_eq!(format_season_meta(26, 0, now, CST), "共 26 个视频");
        assert_eq!(
            format_season_meta(26, now - 30, now, CST),
            "共 26 个视频 · 更新于 刚刚"
        );
    }

    // One test per process: GTK may only be initialised once.
    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux season_page_widget_checks -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn season_page_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();
        install_css();

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let col = SpaceCollection {
            id: 2046621,
            mid: 946974,
            kind: CollectionKind::Season,
            title: "样片日记".to_owned(),
            description: String::new(),
            cover: String::new(),
            total: 26,
            updated_at: 1_785_488_487,
        };
        let viewer = |own_mid, subscribed_hint| SeasonViewer {
            own_mid,
            subscribed_hint,
        };
        let page = SeasonPage::new_offline(
            client.clone(),
            Rc::clone(&cache),
            adw::ToastOverlay::new(),
            col.clone(),
            "影视飓风",
            "",
            viewer(42, None),
        );
        assert!(
            !page.status_spinner.is_spinning(),
            "unmapped page stops spinner"
        );
        assert_eq!(page.nav_page().title(), "合集");
        assert!(page.order_drop.has_css_class(theme::FILTER_DROP));
        assert!(page.play_all_btn.has_css_class("suggested-action"));
        assert!(page.play_all_btn.has_css_class("pill"));
        let button = page.subscribe.as_ref().expect("someone else's season");
        assert!(
            !button.widget().is_visible(),
            "hidden until the state is known"
        );
        assert!(button.widget().has_css_class("pill"));
        assert_eq!(
            button.widget().next_sibling().as_ref(),
            Some(page.play_all_btn.upcast_ref::<gtk4::Widget>())
        );
        // From the subscription list: known right away.
        let hinted = SeasonPage::new_offline(
            client.clone(),
            Rc::clone(&cache),
            adw::ToastOverlay::new(),
            col.clone(),
            "影视飓风",
            "",
            viewer(42, Some(true)),
        );
        let hinted_sub = hinted.subscribe.as_ref().expect("button");
        assert!(hinted_sub.widget().is_visible());
        assert_eq!(hinted_sub.label_text().as_str(), "已订阅");
        assert!(hinted_sub.has_check_icon());
        // Own season, logged out, series: no button at all.
        for (kind, own_mid) in [
            (CollectionKind::Season, col.mid),
            (CollectionKind::Season, 0),
            (CollectionKind::Series, 42),
        ] {
            let other = SeasonPage::new_offline(
                client.clone(),
                Rc::clone(&cache),
                adw::ToastOverlay::new(),
                SpaceCollection {
                    kind,
                    ..col.clone()
                },
                "影视飓风",
                "",
                viewer(own_mid, Some(true)),
            );
            assert!(other.subscribe.is_none(), "{kind:?} own_mid {own_mid}");
        }
        assert!(
            page.grid
                .parent()
                .expect("grid parent")
                .is::<gtk4::ScrolledWindow>(),
            "SeasonPage GridView must be a direct child of ScrolledWindow"
        );
        assert_eq!(page.header_title.text(), "样片日记");
        assert!(!page.header_intro.is_visible());

        page.apply_meta(
            Some(CollectionMeta {
                title: "不应覆盖".to_owned(),
                description: "补全简介".to_owned(),
                cover: String::new(),
                total: 28,
                updated_at: 1_785_488_487,
            }),
            28,
        );
        assert_eq!(page.header_title.text(), "样片日记");
        assert!(page.header_intro.is_visible());
        assert_eq!(page.header_intro.text(), "补全简介");

        page.on_sort_changed(1);
        assert_eq!(page.model.borrow().sort(), CollectionSort::Reverse);
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("status"));
        page.teardown();
        assert!(!page.status_spinner.is_spinning());
    }
}
