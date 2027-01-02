//! UP space page: cardless profile header, upload-list grid with an order
//! switch, preloaded section counts and lazy grids for the other tabs. Pushed
//! onto the main window's `adw::NavigationView` from a card's owner name
//! or the player's top bar.
//!
//! Upload loading mirrors the search page (see `pages/search/` and the
//! home-feed spec): scroll-driven pages behind the shared [`ScrollTrigger`]
//! hysteresis, idle autofill for short content, global bvid dedup, and a
//! generation counter discarding in-flight responses after an order
//! change. No timers drive anything.
//!
//! The dynamics tab reuses the home dynamics machinery (see the
//! dynamics-view spec): its own store / grid / adjustment, the shared
//! [`DynamicsModel`] cursor loader, and `feed/space` (WBI-signed, login-
//! mandatory, pinned posts first).

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use bili_api::{
    Client, CollectionKind, DynamicsPage, FavFolderPage, PgcChannel,
    PgcFollowPage as ApiFollowPage, PgcId, PgcRef, SPACE_ARC_PS, SPACE_ARTICLE_PS,
    SPACE_SEASONS_PS, SpaceArcItem, SpaceArcOrder, SpaceArticleItem, SpaceArticleOrder,
    SpaceArticlesPage, SpaceCollection, SpaceCollectionsPage, SpaceNavNum,
};
use gtk4::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::cover_cache::CoverCache;
use crate::dyn_interact::{DynActions, DynStateStore};
use crate::feed_model::{
    DynAction, DynTicket, DynamicsModel, ScrollTrigger, content_shorter_than_viewport, dyn_action,
    format_views,
};
use crate::follow_button::FollowButton;
use crate::layout_config::LayoutStore;
use crate::link_open::{LinkFn, RichLink};
use crate::pages::fav_folders::{FavFoldersModel as SpaceFavModel, FavFoldersTicket};
use crate::pages::home::{
    DynGrid, DynOrigFn, DynPicFn, FeedObject, GridOptions, build_dyn_grid, host_viewer, install_css,
};
use crate::pages::pgc_follow::{PgcFollowListModel, PgcFollowTicket};
use crate::pages::search::build_result_grid;
use crate::pgc_follow::{PgcFollowEvent, PgcFollowStore, follow_error_message, is_private_error};
use crate::runtime;
use crate::tab_open::TabOpenHooks;
use crate::theme;
use crate::vod::{self, VodRequest};
use crate::widgets::chips::group_chip;
use crate::widgets::collection_card::{CollectionCard, CollectionObject};
use crate::widgets::dyn_card::DynObject;
use crate::widgets::fav_folder_card::FavFolderObject;
use crate::widgets::feed_grid_view::FeedGridView;
use crate::widgets::image_viewer::ImageViewer;
use crate::widgets::pgc_card::{PgcFollowObject, build_pgc_grid};
use crate::widgets::search_result_card::SpaceArticleObject;
use crate::widgets::space_header::SpaceHeader;

/// Narrow breakpoint matching the space design draft (`max-width: 560sp`).
const NARROW_BREAKPOINT: &str = "max-width: 560sp";

/// Scroll offset (px) past which the banner collapses; expands again at 0.
pub(crate) const SPACE_BANNER_COLLAPSE_AT: f64 = 64.0;

fn shows_space_follow(mid: i64, own_mid: i64) -> bool {
    mid > 0 && mid != own_mid
}

fn shows_space_whisper(mid: i64, own_mid: i64) -> bool {
    own_mid > 0 && mid > 0 && own_mid != mid
}

/// Decide whether the banner should collapse or expand. Reserve enough
/// scroll travel for the banner's height so collapsing cannot bounce back
/// to zero. Profile actions stay visible and may keep keyboard focus.
pub(crate) fn space_banner_reveal(
    revealed: bool,
    value: f64,
    upper: f64,
    page_size: f64,
    banner_height: f64,
) -> Option<bool> {
    if revealed
        && value > SPACE_BANNER_COLLAPSE_AT
        && (upper - page_size) > banner_height + SPACE_BANNER_COLLAPSE_AT
    {
        Some(false)
    } else if !revealed && value <= 0.0 {
        Some(true)
    } else {
        None
    }
}

/// Consecutive all-duplicate batches after which pagination stops
/// (defensive; the count math is the primary end detector).
const MAX_EMPTY_BATCHES: u32 = 3;

/// Disambiguates NavigationPage tags: several space pages can be in the
/// navigation stack at once (home entry, then the player's owner row above
/// the player), and AdwNavigationView rejects duplicate tags.
static SPACE_TAG_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Identifies one in-flight page request so an order change during flight
/// can discard the late answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceTicket {
    pub generation: u32,
    pub page: u32,
}

/// Upload-list batch state. One request may be in flight at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpacePhase {
    Idle,
    Loading,
    Failed,
}

/// Pagination state machine for one mid + order combination. The page owns
/// the widgets; this struct owns every decision, so the rules are testable
/// without a main loop.
#[derive(Debug)]
pub struct SpaceModel {
    phase: SpacePhase,
    next_page: u32,
    generation: u32,
    seen: HashSet<String>,
    /// Total upload count from the first response's `page.count`; `None`
    /// until then (the first request always goes out).
    count: Option<u64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl Default for SpaceModel {
    fn default() -> Self {
        Self::new()
    }
}

impl SpaceModel {
    pub fn new() -> Self {
        Self {
            phase: SpacePhase::Idle,
            next_page: 1,
            generation: 0,
            seen: HashSet::new(),
            count: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
        }
    }

    /// Page `p` exists iff its first slot `(p-1)*ps` is below `count`.
    fn past_last_page(&self) -> bool {
        self.count.is_some_and(|c| {
            u64::from(self.next_page.saturating_sub(1)) * u64::from(SPACE_ARC_PS) >= c
        })
    }

    /// Begin loading the next page. Returns the ticket to hand back on
    /// completion, or `None` while a request is already in flight or the
    /// count says the page does not exist (never request past the end).
    pub fn begin_load(&mut self) -> Option<SpaceTicket> {
        if self.phase == SpacePhase::Loading {
            return None;
        }
        if self.past_last_page() {
            self.end = true;
            return None;
        }
        self.phase = SpacePhase::Loading;
        Some(SpaceTicket {
            generation: self.generation,
            page: self.next_page,
        })
    }

    /// Merge a page: global bvid dedup; the count math, a clamped echo, or
    /// a third consecutive all-duplicate batch marks the end. `None` means
    /// a `restart()` happened while the request was in flight.
    pub fn loaded(
        &mut self,
        ticket: SpaceTicket,
        page: bili_api::SpaceArcPage,
    ) -> Option<Vec<SpaceArcItem>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = SpacePhase::Idle;
        self.count = Some(page.count);
        let clamped = page.clamped(ticket.page);
        // A clamped page does not exist; keep requesting the same number so
        // a manual retry re-probes the boundary, not beyond it.
        if !clamped {
            self.next_page = self.next_page.saturating_add(1);
        }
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
        // Count-first end: after page p nothing follows iff p*ps >= count.
        // (With a clamp echo, next_page was not advanced, so compare the
        // requested page itself.)
        let last = u64::from(ticket.page) * u64::from(SPACE_ARC_PS) >= page.count;
        self.end = clamped || last || self.empty_streak >= MAX_EMPTY_BATCHES;
        Some(fresh)
    }

    /// Mark the in-flight request failed. Loading may start again. Returns
    /// `false` for a stale ticket.
    pub fn failed(&mut self, ticket: SpaceTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = SpacePhase::Failed;
        true
    }

    /// Order change: forget every seen bvid, restart from page 1 with the
    /// count unknown again, and invalidate any in-flight ticket.
    pub fn restart(&mut self) {
        self.phase = SpacePhase::Idle;
        self.next_page = 1;
        self.generation = self.generation.wrapping_add(1);
        self.seen.clear();
        self.count = None;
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
        !self.end && self.phase != SpacePhase::Loading && !self.past_last_page()
    }

    pub fn end(&self) -> bool {
        self.end
    }
}

/// Shell callbacks, connected right after construction. The prepared
/// player hand-off is needed; back navigation stays in the NavigationView.
type OnOpenCollection = Rc<dyn Fn(SpaceCollection, String, String)>;
type OnOpenWhisper = Rc<dyn Fn(u64, String, String)>;

#[derive(Default)]
struct Handlers {
    open_prepared: Option<Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>>,
    /// Open a UP's upload list from a dynamics video card's owner line.
    open_space: Option<Rc<dyn Fn(i64, String)>>,
    /// Open a picture / text dynamic's detail page (by `dyn_id`).
    open_dynamic: Option<Rc<dyn Fn(String)>>,
    /// Open the article reader.
    open_article: Option<Rc<dyn Fn(bili_api::ArticleRef)>>,
    /// Open a prepared live room (live dynamic cards).
    open_live: Option<Rc<dyn Fn(crate::live::LiveSession) -> anyhow::Result<()>>>,
    /// Open a favourite folder's contents (space grid or medialist dynamic cards).
    open_fav: Option<Rc<dyn Fn(i64, String)>>,
    /// Open an @ / link clicked in a dynamic body.
    open_link: Option<LinkFn>,
    /// Open a season / series detail page: `(collection, owner_name, owner_face)`.
    open_collection: Option<OnOpenCollection>,
    /// Open private-message conversation with this UP: `(talker_id, name, face)`.
    open_whisper: Option<OnOpenWhisper>,
}

/// Identifies one in-flight seasons_series_list page request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceSeasonsTicket {
    pub page: u32,
}

/// Pagination state machine for the space 合集和系列 tab.
#[derive(Debug)]
pub struct SpaceSeasonsModel {
    phase: SpacePhase,
    next_page: u32,
    seen: HashSet<(CollectionKind, i64)>,
    total: Option<u64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl Default for SpaceSeasonsModel {
    fn default() -> Self {
        Self::new()
    }
}

impl SpaceSeasonsModel {
    pub fn new() -> Self {
        Self {
            phase: SpacePhase::Idle,
            next_page: 1,
            seen: HashSet::new(),
            total: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
        }
    }

    fn past_last_page(&self) -> bool {
        self.total.is_some_and(|t| {
            u64::from(self.next_page.saturating_sub(1)) * u64::from(SPACE_SEASONS_PS) >= t
        })
    }

    pub fn begin_load(&mut self) -> Option<SpaceSeasonsTicket> {
        if self.phase == SpacePhase::Loading || self.end {
            return None;
        }
        if self.past_last_page() {
            self.end = true;
            return None;
        }
        self.phase = SpacePhase::Loading;
        Some(SpaceSeasonsTicket {
            page: self.next_page,
        })
    }

    pub fn loaded(
        &mut self,
        ticket: SpaceSeasonsTicket,
        page: SpaceCollectionsPage,
    ) -> Vec<SpaceCollection> {
        self.phase = SpacePhase::Idle;
        self.total = Some(page.total);
        let clamped = page.clamped(ticket.page);
        if !clamped {
            self.next_page = self.next_page.saturating_add(1);
        }
        let server_empty = page.items.is_empty();
        let mut fresh = Vec::new();
        for item in page.items {
            if self.seen.insert((item.kind, item.id)) {
                fresh.push(item);
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        let last = u64::from(ticket.page) * u64::from(SPACE_SEASONS_PS) >= page.total;
        self.end = clamped || last || server_empty || self.empty_streak >= MAX_EMPTY_BATCHES;
        fresh
    }

    pub fn failed(&mut self) {
        self.phase = SpacePhase::Failed;
    }

    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    pub fn can_autofill(&self) -> bool {
        !self.end && self.phase != SpacePhase::Loading && !self.past_last_page()
    }

    pub fn end(&self) -> bool {
        self.end
    }
}

/// Identifies one in-flight space/article page request so a sort change
/// during flight can discard the late answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpaceArticlesTicket {
    pub generation: u32,
    pub page: u32,
}

/// Pagination state machine for the space 专栏 tab.
#[derive(Debug)]
pub struct SpaceArticlesModel {
    phase: SpacePhase,
    next_page: u32,
    generation: u32,
    seen: HashSet<u64>,
    count: Option<u64>,
    end: bool,
    empty_streak: u32,
    scroll: ScrollTrigger,
}

impl Default for SpaceArticlesModel {
    fn default() -> Self {
        Self::new()
    }
}

impl SpaceArticlesModel {
    pub fn new() -> Self {
        Self {
            phase: SpacePhase::Idle,
            next_page: 1,
            generation: 0,
            seen: HashSet::new(),
            count: None,
            end: false,
            empty_streak: 0,
            scroll: ScrollTrigger::new(),
        }
    }

    fn past_last_page(&self) -> bool {
        self.count.is_some_and(|c| {
            u64::from(self.next_page.saturating_sub(1)) * u64::from(SPACE_ARTICLE_PS) >= c
        })
    }

    pub fn begin_load(&mut self) -> Option<SpaceArticlesTicket> {
        if self.phase == SpacePhase::Loading || self.end {
            return None;
        }
        if self.past_last_page() {
            self.end = true;
            return None;
        }
        self.phase = SpacePhase::Loading;
        Some(SpaceArticlesTicket {
            generation: self.generation,
            page: self.next_page,
        })
    }

    pub fn loaded(
        &mut self,
        ticket: SpaceArticlesTicket,
        page: SpaceArticlesPage,
    ) -> Option<Vec<SpaceArticleItem>> {
        if ticket.generation != self.generation {
            return None;
        }
        self.phase = SpacePhase::Idle;
        self.count = Some(page.count);
        let clamped = page.clamped(ticket.page);
        if !clamped {
            self.next_page = self.next_page.saturating_add(1);
        }
        let server_empty = page.items.is_empty();
        let mut fresh = Vec::new();
        for item in page.items {
            if self.seen.insert(item.cv) {
                fresh.push(item);
            }
        }
        if fresh.is_empty() {
            self.empty_streak = self.empty_streak.saturating_add(1);
        } else {
            self.empty_streak = 0;
        }
        let last = u64::from(ticket.page) * u64::from(SPACE_ARTICLE_PS) >= page.count;
        self.end = clamped || last || server_empty || self.empty_streak >= MAX_EMPTY_BATCHES;
        Some(fresh)
    }

    pub fn failed(&mut self, ticket: SpaceArticlesTicket) -> bool {
        if ticket.generation != self.generation {
            return false;
        }
        self.phase = SpacePhase::Failed;
        true
    }

    pub fn restart(&mut self) {
        self.phase = SpacePhase::Idle;
        self.next_page = 1;
        self.generation = self.generation.wrapping_add(1);
        self.seen.clear();
        self.count = None;
        self.end = false;
        self.empty_streak = 0;
        self.scroll = ScrollTrigger::new();
    }

    pub fn scroll_should_load(&mut self, upper: f64, value: f64, page: f64) -> bool {
        self.scroll.on_scroll(upper, value, page)
    }

    pub fn can_autofill(&self) -> bool {
        !self.end && self.phase != SpacePhase::Loading && !self.past_last_page()
    }

    pub fn end(&self) -> bool {
        self.end
    }
}

/// Which tab the space page shows. Switching keeps each side's content and
/// scroll position (all grids live in the stack the whole time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpaceMode {
    Arc,
    Dynamics,
    Seasons,
    Articles,
    Fav,
    PgcBangumi,
    PgcCinema,
}

struct BannerScrollAnchor {
    adjustment: gtk4::Adjustment,
    page_size: f64,
    value: f64,
}

pub struct SpacePage {
    nav_page: adw::NavigationPage,
    header_bar: adw::HeaderBar,
    toasts: adw::ToastOverlay,
    client: Client,
    cache: Rc<CoverCache>,
    offline: bool,
    mid: i64,
    own_mid: i64,
    owner_name: RefCell<String>,
    owner_face: RefCell<String>,
    top_photo_settled: Cell<bool>,
    top_photo_banner: RefCell<Option<String>>,
    card_banner: RefCell<Option<String>>,
    model: RefCell<SpaceModel>,
    handlers: Rc<RefCell<Handlers>>,
    pgc_follow: Rc<PgcFollowStore>,
    // Header
    spinner: gtk4::Spinner,
    order: gtk4::DropDown,
    article_order: gtk4::DropDown,
    header: Rc<SpaceHeader>,
    banner_scroll_anchor: RefCell<Option<BannerScrollAnchor>>,
    mode_bar: gtk4::Box,
    /// Drives `header`'s follow button; kept alive by the page.
    _follow: Option<Rc<FollowButton>>,
    // Content
    stack: gtk4::Stack,
    status: adw::StatusPage,
    status_spinner: gtk4::Spinner,
    retry_btn: gtk4::Button,
    items: gio::ListStore,
    grid: FeedGridView,
    vadj: gtk4::Adjustment,
    /// A `vod::prepare` for this page is running; cards must not trigger a
    /// second one.
    opening: Cell<bool>,
    open_gen: Cell<u64>,
    // Dynamics tab (own store / grid / adjustment, see `SpaceMode`).
    mode: Cell<SpaceMode>,
    /// 投稿 / 动态 / 合集和系列 / 专栏 / 收藏 / 追番 / 追剧 chips (one group).
    chip_arc: gtk4::ToggleButton,
    chip_dyn: gtk4::ToggleButton,
    chip_seasons: gtk4::ToggleButton,
    chip_articles: gtk4::ToggleButton,
    chip_fav: gtk4::ToggleButton,
    chip_bangumi: gtk4::ToggleButton,
    chip_cinema: gtk4::ToggleButton,
    arc_count: ChipCount,
    seasons_count: ChipCount,
    articles_count: ChipCount,
    fav_count: ChipCount,
    bangumi_count: ChipCount,
    cinema_count: ChipCount,
    dyn_model: RefCell<DynamicsModel>,
    /// Window-wide like / forward states (shared with home and detail).
    dyn_store: Rc<DynStateStore>,
    dyn_items: gio::ListStore,
    dyn_grid: DynGrid,
    dyn_clamp: adw::ClampScrollable,
    dyn_end: crate::widgets::grid_end::GridEndOverlay,
    dvadj: gtk4::Adjustment,
    // Seasons & series tab (own store / grid / adjustment).
    seasons_model: RefCell<SpaceSeasonsModel>,
    seasons_items: gio::ListStore,
    seasons_grid: gtk4::GridView,
    svadj: gtk4::Adjustment,
    // Articles tab (own store / grid / adjustment).
    articles_model: RefCell<SpaceArticlesModel>,
    articles_items: gio::ListStore,
    articles_grid: gtk4::GridView,
    avadj: gtk4::Adjustment,
    fav_model: RefCell<SpaceFavModel>,
    fav_items: gio::ListStore,
    fav_grid: gtk4::GridView,
    fvadj: gtk4::Adjustment,
    // PGC Bangumi / Cinema follow tabs (own store / grid / adjustment).
    pgc_bangumi_model: RefCell<PgcFollowListModel>,
    pgc_bangumi_items: gio::ListStore,
    pgc_bangumi_grid: gtk4::GridView,
    bvadj: gtk4::Adjustment,
    pgc_bangumi_started: Cell<bool>,
    pgc_bangumi_private: Cell<bool>,
    pgc_bangumi_stale: Cell<bool>,
    pgc_cinema_model: RefCell<PgcFollowListModel>,
    pgc_cinema_items: gio::ListStore,
    pgc_cinema_grid: gtk4::GridView,
    cvadj: gtk4::Adjustment,
    pgc_cinema_started: Cell<bool>,
    pgc_cinema_private: Cell<bool>,
    pgc_cinema_stale: Cell<bool>,
    /// Picture viewer over the whole page (header + both tabs). Closed on
    /// leaving the dynamics tab and in `teardown`.
    viewer: Rc<ImageViewer>,
}

struct PgcTabRefs<'a> {
    mode: SpaceMode,
    grid_name: &'static str,
    model: &'a RefCell<PgcFollowListModel>,
    items: &'a gio::ListStore,
    grid: &'a gtk4::GridView,
    adj: &'a gtk4::Adjustment,
    count_lbl: &'a ChipCount,
    started: &'a Cell<bool>,
    private: &'a Cell<bool>,
    stale: &'a Cell<bool>,
}

impl SpacePage {
    /// Build the page and fire the first request. Every widget callback
    /// holds a weak reference: the shell's slot is the only strong owner,
    /// so popping the page finalizes the whole subtree (see the widgets
    /// spec). The grid hides the owner line: the whole page is one UP.
    /// The dynamics tab follows `home.dynamics_columns` from `layout`.
    #[allow(
        clippy::too_many_arguments,
        reason = "page dependencies injected from AppWindow"
    )]
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        layout: &Rc<LayoutStore>,
        dyn_store: Rc<DynStateStore>,
        pgc_follow: Rc<PgcFollowStore>,
        own_mid: i64,
        mid: i64,
        owner_name: &str,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        Self::build(
            client, cache, toasts, layout, dyn_store, pgc_follow, own_mid, mid, owner_name, false,
            tab_open,
        )
    }

    #[cfg(test)]
    #[allow(
        clippy::too_many_arguments,
        reason = "shared offline constructor matching SpacePage::new"
    )]
    pub(crate) fn new_offline(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        layout: &Rc<LayoutStore>,
        dyn_store: Rc<DynStateStore>,
        pgc_follow: Rc<PgcFollowStore>,
        own_mid: i64,
        mid: i64,
        owner_name: &str,
    ) -> Rc<Self> {
        Self::build(
            client, cache, toasts, layout, dyn_store, pgc_follow, own_mid, mid, owner_name, true,
            None,
        )
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "shared page builder for live and offline tests"
    )]
    fn build(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        layout: &Rc<LayoutStore>,
        dyn_store: Rc<DynStateStore>,
        pgc_follow: Rc<PgcFollowStore>,
        own_mid: i64,
        mid: i64,
        owner_name: &str,
        offline: bool,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        install_css();

        let title = gtk4::Label::builder()
            .label(owner_name)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .max_width_chars(30)
            .build();
        let spinner = gtk4::Spinner::builder().visible(false).build();
        let title_box = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        title_box.append(&title);
        title_box.append(&spinner);
        let header_bar = crate::widgets::page_chrome::header_bar();
        header_bar.set_title_widget(Some(&title_box));

        // Second top bar: horizontally scrollable tab chips (with optional counts),
        // then the active tab's order switch at the far end.
        let (chip_arc, arc_count) = count_chip("投稿");
        chip_arc.set_active(true);
        let chip_dyn = group_chip("动态");
        chip_dyn.set_group(Some(&chip_arc));
        let (chip_seasons, seasons_count) = count_chip("合集和系列");
        chip_seasons.set_group(Some(&chip_arc));
        let (chip_articles, articles_count) = count_chip("专栏");
        chip_articles.set_group(Some(&chip_arc));
        let (chip_fav, fav_count) = count_chip("收藏");
        chip_fav.set_group(Some(&chip_arc));
        let (chip_bangumi, bangumi_count) = count_chip("追番");
        chip_bangumi.set_group(Some(&chip_arc));
        let (chip_cinema, cinema_count) = count_chip("追剧");
        chip_cinema.set_group(Some(&chip_arc));
        let order = gtk4::DropDown::from_strings(&["最新发布", "最多播放", "最多收藏"]);
        order.set_valign(gtk4::Align::Center);
        let article_order = gtk4::DropDown::from_strings(&["最新发布", "最多阅读", "最多收藏"]);
        article_order.set_valign(gtk4::Align::Center);
        article_order.set_visible(false);
        let chip_strip = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        chip_strip.append(&chip_arc);
        chip_strip.append(&chip_dyn);
        chip_strip.append(&chip_seasons);
        chip_strip.append(&chip_articles);
        chip_strip.append(&chip_fav);
        chip_strip.append(&chip_bangumi);
        chip_strip.append(&chip_cinema);
        let chip_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Automatic)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_height(true)
            .overlay_scrolling(true)
            .hexpand(true)
            .child(&chip_strip)
            .build();
        let mode_bar = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .css_classes([theme::SPACE_BAR])
            .build();
        mode_bar.append(&chip_scroll);
        mode_bar.append(&order);
        mode_bar.append(&article_order);

        let items = gio::ListStore::new::<FeedObject>();
        let handlers = Rc::new(RefCell::new(Handlers::default()));
        let grid = FeedGridView::new(
            &items,
            &cache,
            GridOptions {
                on_owner: None,
                hide_owner: true,
                card_menu: Some(crate::pages::home::watch_later_menu(
                    &client,
                    &toasts,
                    tab_open.clone(),
                )),
            },
        );
        // Dynamics tab: card authors stay clickable; a click
        // on this very UP would re-open this page, so same-mid clicks are
        // ignored (no self-nesting), anything else goes to the shell.
        let dyn_items = gio::ListStore::new::<DynObject>();
        let dyn_on_owner: Rc<dyn Fn(i64, String)> = {
            let handlers = Rc::clone(&handlers);
            Rc::new(move |owner_mid, name| {
                if owner_mid == mid {
                    return;
                }
                if let Some(open) = handlers.borrow().open_space.clone() {
                    open(owner_mid, name);
                }
            })
        };
        let viewer = ImageViewer::new(client.clone());
        let dyn_on_pic: DynPicFn = {
            let viewer = Rc::downgrade(&viewer);
            Rc::new(move |pics, index| {
                if let Some(viewer) = viewer.upgrade() {
                    viewer.open(pics, index);
                }
            })
        };
        // `Self` does not exist yet: the original block resolves it at click
        // time.
        let page_ref: Rc<OnceCell<std::rc::Weak<Self>>> = Rc::default();
        let dyn_on_orig: DynOrigFn = {
            let page_ref = Rc::clone(&page_ref);
            Rc::new(move |action| {
                if let Some(this) = page_ref.get().and_then(std::rc::Weak::upgrade) {
                    this.run_dyn_action(action);
                }
            })
        };
        // An @ of this very UP would re-open this page: ignored like the
        // card owner click.
        let dyn_on_link: LinkFn = {
            let handlers = Rc::clone(&handlers);
            let viewer = Rc::downgrade(&viewer);
            Rc::new(move |link: &RichLink| {
                if let RichLink::Open(bili_api::RichTarget::Pictures(pics)) = link {
                    if !pics.is_empty()
                        && let Some(viewer) = viewer.upgrade()
                    {
                        viewer.open(Rc::from(pics.as_slice()), 0);
                    }
                    return;
                }
                if matches!(link, RichLink::User { mid: m, .. } if *m == mid) {
                    return;
                }
                let open = handlers.borrow().open_link.clone();
                if let Some(open) = open {
                    open(link);
                }
            })
        };
        let dyn_grid = build_dyn_grid(
            &dyn_items,
            &cache,
            Some(dyn_on_owner),
            Some(dyn_on_pic),
            Some(dyn_on_orig),
            Some(dyn_on_link),
            Some(DynActions::new(client.clone(), &toasts)),
            tab_open.clone(),
        );
        // Same scrollable clamp as the home dynamics grid: the ScrolledWindow
        // hands its adjustments through to the GridView (recycling and the
        // dvadj scroll / autofill contracts unchanged; a plain adw::Clamp
        // would lose recycling).
        let dyn_clamp = adw::ClampScrollable::builder()
            .child(&dyn_grid.view)
            .hexpand(true)
            .vexpand(true)
            .unit(adw::LengthUnit::Px)
            .build();
        let dyn_scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&dyn_scrolled);
        dyn_scrolled.set_child(Some(&dyn_clamp));
        dyn_scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        let dyn_end =
            crate::widgets::grid_end::GridEndOverlay::for_widget(&dyn_scrolled, &dyn_grid.view);
        let dvadj = dyn_scrolled.vadjustment().clone();

        // Only the banner collapses; profile information and actions stay
        // above the tabs. Grids retain their ScrolledWindow virtualization.
        let header = SpaceHeader::new(mid, owner_name);
        let show_follow = shows_space_follow(mid, own_mid);
        header.set_action_visibility(show_follow, shows_space_whisper(mid, own_mid));
        let follow = show_follow.then(|| {
            let toasts = toasts.clone();
            FollowButton::attach_with_icons(
                header.follow_button().clone(),
                header.follow_content().clone(),
                client.clone(),
                mid,
                Rc::new(move |message: &str| crate::toasts::show(&toasts, message)),
                None,
            )
        });

        // Keep the scrollable grid directly inside the viewport.
        let scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&scrolled);
        scrolled.set_child(Some(&grid));
        scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        scrolled.set_vexpand(true);
        let vadj = scrolled.vadjustment().clone();

        // Seasons & series GridView is also a direct child of its
        // ScrolledWindow so GTK keeps widget recycling active.
        let seasons_items = gio::ListStore::new::<CollectionObject>();
        let seasons_grid = build_collection_grid(&seasons_items, &cache);
        let seasons_scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&seasons_scrolled);
        seasons_scrolled.set_child(Some(&seasons_grid));
        seasons_scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        seasons_scrolled.set_vexpand(true);
        let svadj = seasons_scrolled.vadjustment().clone();

        // Articles GridView is also a direct child of its ScrolledWindow
        // so GTK keeps widget recycling active.
        let articles_items = gio::ListStore::new::<SpaceArticleObject>();
        let articles_grid = build_result_grid(&articles_items, &cache, |card, object, cache| {
            if let Some(object) = object.downcast_ref::<SpaceArticleObject>() {
                card.bind_space_article(object, cache);
            }
        });
        let articles_scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&articles_scrolled);
        articles_scrolled.set_child(Some(&articles_grid));
        articles_scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        articles_scrolled.set_vexpand(true);
        let avadj = articles_scrolled.vadjustment().clone();

        let fav_items = gio::ListStore::new::<FavFolderObject>();
        let fav_grid = build_collection_grid(&fav_items, &cache);
        let fav_scrolled = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .vexpand(true)
            .child(&fav_grid)
            .build();
        crate::widgets::smooth_scroll::install(&fav_scrolled);
        let fvadj = fav_scrolled.vadjustment();

        // PGC Bangumi and Cinema follow GridViews (direct children of
        // ScrolledWindow so GTK keeps widget recycling active).
        let bind_pgc_follow = |card: &crate::widgets::pgc_card::PgcCard,
                               object: &glib::Object,
                               cache: &Rc<CoverCache>| {
            if let Some(obj) = object.downcast_ref::<PgcFollowObject>() {
                card.bind_follow(obj, cache);
            }
        };
        let pgc_bangumi_items = gio::ListStore::new::<PgcFollowObject>();
        let pgc_bangumi_grid = build_pgc_grid(
            &pgc_bangumi_items,
            &cache,
            bind_pgc_follow,
            tab_open.clone(),
        );
        let pgc_bangumi_scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&pgc_bangumi_scrolled);
        pgc_bangumi_scrolled.set_child(Some(&pgc_bangumi_grid));
        pgc_bangumi_scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        pgc_bangumi_scrolled.set_vexpand(true);
        let bvadj = pgc_bangumi_scrolled.vadjustment().clone();

        let pgc_cinema_items = gio::ListStore::new::<PgcFollowObject>();
        let pgc_cinema_grid = build_pgc_grid(&pgc_cinema_items, &cache, bind_pgc_follow, tab_open);
        let pgc_cinema_scrolled = gtk4::ScrolledWindow::new();
        crate::widgets::smooth_scroll::install(&pgc_cinema_scrolled);
        pgc_cinema_scrolled.set_child(Some(&pgc_cinema_grid));
        pgc_cinema_scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        pgc_cinema_scrolled.set_vexpand(true);
        let cvadj = pgc_cinema_scrolled.vadjustment().clone();

        let status_spinner = gtk4::Spinner::new();
        status_spinner.set_size_request(32, 32);
        let retry_btn = gtk4::Button::builder()
            .label("重试")
            .css_classes([theme::STATUS_PILL])
            .build();
        let status = adw::StatusPage::builder()
            .title("加载中")
            .child(&status_spinner)
            .css_classes([theme::STATUS_PAGE])
            .build();

        let stack = gtk4::Stack::new();
        stack.set_vexpand(true);
        stack.add_named(&scrolled, Some("grid"));
        stack.add_named(dyn_end.widget(), Some("dyn_grid"));
        stack.add_named(&seasons_scrolled, Some("seasons_grid"));
        stack.add_named(&articles_scrolled, Some("articles_grid"));
        stack.add_named(&fav_scrolled, Some("fav_grid"));
        stack.add_named(&pgc_bangumi_scrolled, Some("pgc_bangumi_grid"));
        stack.add_named(&pgc_cinema_scrolled, Some("pgc_cinema_grid"));
        stack.add_named(&status, Some("status"));
        stack.set_visible_child_name("status");

        let page_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        page_box.append(header.widget());
        page_box.append(&mode_bar);
        page_box.append(&stack);

        let bin = adw::BreakpointBin::builder()
            .width_request(320)
            .height_request(240)
            .child(&page_box)
            .build();
        let condition = adw::BreakpointCondition::parse(NARROW_BREAKPOINT)
            .expect("static breakpoint condition parses");
        let breakpoint = adw::Breakpoint::new(condition);

        let toolbar = crate::widgets::page_chrome::page_toolbar(&header_bar, &[], bin.upcast_ref());

        // Tags must be unique per push: several space pages (same UP even)
        // can sit in the navigation stack at once (home entry, then the
        // player's owner row above the player), and a duplicate tag makes
        // AdwNavigationView reject the push.
        let tag = format!(
            "space-{mid}-{}",
            SPACE_TAG_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );

        let page_child = host_viewer(toolbar.upcast_ref(), &viewer);

        let this = Rc::new(Self {
            nav_page: adw::NavigationPage::with_tag(&page_child, owner_name, &tag),
            header_bar,
            toasts,
            client,
            cache,
            offline,
            mid,
            own_mid,
            owner_name: RefCell::new(owner_name.to_owned()),
            owner_face: RefCell::new(String::new()),
            top_photo_settled: Cell::new(false),
            top_photo_banner: RefCell::new(None),
            card_banner: RefCell::new(None),
            model: RefCell::new(SpaceModel::new()),
            handlers,
            pgc_follow: Rc::clone(&pgc_follow),
            spinner,
            order: order.clone(),
            article_order: article_order.clone(),
            header,
            banner_scroll_anchor: RefCell::new(None),
            mode_bar,
            _follow: follow,
            stack,
            status,
            status_spinner,
            retry_btn: retry_btn.clone(),
            items,
            grid,
            vadj,
            opening: Cell::new(false),
            open_gen: Cell::new(0),
            mode: Cell::new(SpaceMode::Arc),
            chip_arc,
            chip_dyn,
            chip_seasons,
            chip_articles,
            chip_fav,
            chip_bangumi,
            chip_cinema,
            arc_count,
            seasons_count,
            articles_count,
            fav_count,
            bangumi_count,
            cinema_count,
            dyn_model: RefCell::new(DynamicsModel::new()),
            dyn_store,
            dyn_items,
            dyn_grid,
            dyn_clamp,
            dyn_end,
            dvadj,
            seasons_model: RefCell::new(SpaceSeasonsModel::new()),
            seasons_items,
            seasons_grid,
            svadj,
            articles_model: RefCell::new(SpaceArticlesModel::new()),
            articles_items,
            articles_grid,
            avadj,
            fav_model: RefCell::new(SpaceFavModel::new()),
            fav_items,
            fav_grid,
            fvadj,
            pgc_bangumi_model: RefCell::new(PgcFollowListModel::new()),
            pgc_bangumi_items,
            pgc_bangumi_grid,
            bvadj,
            pgc_bangumi_started: Cell::new(false),
            pgc_bangumi_private: Cell::new(false),
            pgc_bangumi_stale: Cell::new(false),
            pgc_cinema_model: RefCell::new(PgcFollowListModel::new()),
            pgc_cinema_items,
            pgc_cinema_grid,
            cvadj,
            pgc_cinema_started: Cell::new(false),
            pgc_cinema_private: Cell::new(false),
            pgc_cinema_stale: Cell::new(false),
            viewer,
        });
        {
            let weak = Rc::downgrade(&this);
            breakpoint.connect_apply(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.set_narrow(true);
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            breakpoint.connect_unapply(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.set_narrow(false);
                }
            });
        }
        bin.add_breakpoint(breakpoint);

        this.apply_dyn_columns(layout.current().home.dynamics_columns);
        {
            // Weak: the store outlives this page; after the pop the
            // subscription reports dead and the store drops it.
            let weak = Rc::downgrade(&this);
            layout.subscribe_while(Box::new(move |cfg| {
                let Some(this) = weak.upgrade() else {
                    return false;
                };
                this.apply_dyn_columns(cfg.home.dynamics_columns);
                true
            }));
        }

        let _ = page_ref.set(Rc::downgrade(&this));
        this.bind_widgets(retry_btn, order);
        {
            let weak = Rc::downgrade(&this);
            pgc_follow.subscribe_while(Box::new(move |ev| {
                let Some(this) = weak.upgrade() else {
                    return false;
                };
                this.on_pgc_follow_event(ev);
                true
            }));
        }
        if !offline {
            this.load_header();
            this.load_navnum();
            this.load_page();
        }
        this
    }

    #[cfg(test)]
    pub(crate) fn uploads_generation(&self) -> u32 {
        self.model.borrow().generation
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    pub fn connect_prepared(&self, f: Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>) {
        self.handlers.borrow_mut().open_prepared = Some(f);
    }

    pub fn connect_open_space(&self, f: Rc<dyn Fn(i64, String)>) {
        self.handlers.borrow_mut().open_space = Some(f);
    }

    pub fn connect_open_dynamic(&self, f: Rc<dyn Fn(String)>) {
        self.handlers.borrow_mut().open_dynamic = Some(f);
    }

    pub fn connect_open_link(&self, f: LinkFn) {
        self.handlers.borrow_mut().open_link = Some(f);
    }

    pub fn connect_open_article(&self, f: Rc<dyn Fn(bili_api::ArticleRef)>) {
        self.handlers.borrow_mut().open_article = Some(f);
    }

    pub fn connect_live(&self, f: Rc<dyn Fn(crate::live::LiveSession) -> anyhow::Result<()>>) {
        self.handlers.borrow_mut().open_live = Some(f);
    }

    pub fn connect_open_fav(&self, f: Rc<dyn Fn(i64, String)>) {
        self.handlers.borrow_mut().open_fav = Some(f);
    }

    pub fn connect_open_collection(&self, f: OnOpenCollection) {
        self.handlers.borrow_mut().open_collection = Some(f);
    }

    pub fn connect_open_whisper(&self, f: OnOpenWhisper) {
        self.handlers.borrow_mut().open_whisper = Some(f);
    }

    pub fn toast(&self, message: &str) {
        crate::toasts::show(&self.toasts, message);
    }

    /// The page was popped: close the viewer (restoring the nav's
    /// Esc-to-pop and dropping its textures). Idempotent.
    pub fn teardown(&self) {
        self.open_gen.set(self.open_gen.get().wrapping_add(1));
        self.opening.set(false);
        self.status_spinner.stop();
        self.close_viewer();
    }

    /// The shell left this page's destination (the page stays pushed):
    /// close the picture viewer like the home dynamics destination does.
    pub fn close_viewer(&self) {
        self.viewer.close();
    }

    /// Dynamics tab columns + single-column clamp; never clears, reloads
    /// or scrolls.
    fn apply_dyn_columns(&self, columns: u8) {
        self.dyn_grid.apply_columns(&self.dyn_clamp, columns);
    }

    fn bind_widgets(self: &Rc<Self>, retry_btn: gtk4::Button, order: gtk4::DropDown) {
        for adj in [
            &self.vadj,
            &self.dvadj,
            &self.svadj,
            &self.avadj,
            &self.fvadj,
            &self.bvadj,
            &self.cvadj,
        ] {
            let this = Rc::downgrade(self);
            adj.connect_changed(move |adj| {
                if let Some(this) = this.upgrade() {
                    this.preserve_banner_scroll(adj);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.header.whisper_button().connect_clicked(move |_| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                let Ok(talker_id) = u64::try_from(this.mid) else {
                    return;
                };
                if talker_id == 0 {
                    return;
                }
                let name = this.owner_name.borrow().clone();
                let face = this.owner_face.borrow().clone();
                let handler = this.handlers.borrow().open_whisper.clone();
                if let Some(open) = handler {
                    open(talker_id, name, face);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            retry_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.retry_active();
                }
            });
        }
        // An order change restarts the list from page 1 with a fresh
        // generation; late answers of the old order are dropped by the
        // ticket.
        {
            let this = Rc::downgrade(self);
            order.connect_selected_notify(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_order_changed();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.article_order.connect_selected_notify(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_article_order_changed();
                }
            });
        }
        // Only the chip that became active handles the switch: one click
        // toggles both chips of the group.
        for chip in [
            &self.chip_arc,
            &self.chip_dyn,
            &self.chip_seasons,
            &self.chip_articles,
            &self.chip_fav,
            &self.chip_bangumi,
            &self.chip_cinema,
        ] {
            let this = Rc::downgrade(self);
            chip.connect_toggled(move |chip| {
                if !chip.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.on_mode_changed();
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
            self.dyn_grid.connect_activate(move |_, position| {
                if let Some(this) = this.upgrade() {
                    this.on_dyn_activate(position);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.seasons_grid.connect_activate(move |_, position| {
                if let Some(this) = this.upgrade() {
                    this.on_seasons_activate(position);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.articles_grid.connect_activate(move |_, position| {
                if let Some(this) = this.upgrade() {
                    this.on_articles_activate(position);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.fav_grid.connect_activate(move |_, position| {
                if let Some(this) = this.upgrade() {
                    this.on_fav_activate(position);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.pgc_bangumi_grid.connect_activate(move |_, position| {
                if let Some(this) = this.upgrade() {
                    this.on_pgc_follow_activate(PgcChannel::Bangumi, position);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.pgc_cinema_grid.connect_activate(move |_, position| {
                if let Some(this) = this.upgrade() {
                    this.on_pgc_follow_activate(PgcChannel::Cinema, position);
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
                    this.autofill_arc_if_short();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.dvadj.connect_value_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_dyn_scroll();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.dvadj.connect_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.autofill_dyn_if_short();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.svadj.connect_value_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_seasons_scroll();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.svadj.connect_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.autofill_seasons_if_short();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.avadj.connect_value_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_articles_scroll();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.avadj.connect_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.autofill_articles_if_short();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.fvadj.connect_value_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_fav_scroll();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.fvadj.connect_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.autofill_fav_if_short();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.bvadj.connect_value_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_pgc_follow_scroll(PgcChannel::Bangumi);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.bvadj.connect_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.autofill_pgc_follow_if_short(PgcChannel::Bangumi);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.cvadj.connect_value_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_pgc_follow_scroll(PgcChannel::Cinema);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.cvadj.connect_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.autofill_pgc_follow_if_short(PgcChannel::Cinema);
                }
            });
        }
        self.status_spinner.start();
    }

    fn set_narrow(&self, narrow: bool) {
        self.header.set_narrow(narrow);
        if narrow {
            self.mode_bar.add_css_class(theme::SPACE_BAR_NARROW);
        } else {
            self.mode_bar.remove_css_class(theme::SPACE_BAR_NARROW);
        }
    }

    fn set_banner_revealed(&self, revealed: bool) {
        if revealed {
            self.banner_scroll_anchor.replace(None);
        }
        self.header.set_banner_revealed(revealed);
        if revealed {
            self.mode_bar.remove_css_class(theme::SPACE_BAR_STUCK);
        } else {
            self.mode_bar.add_css_class(theme::SPACE_BAR_STUCK);
        }
    }

    fn update_banner_reveal_for(&self, adj: &gtk4::Adjustment) {
        self.remember_banner_scroll(adj);
        if let Some(reveal) = space_banner_reveal(
            self.header.banner_revealed(),
            adj.value(),
            adj.upper(),
            adj.page_size(),
            self.header.banner_height(),
        ) {
            self.set_banner_revealed(reveal);
            self.remember_banner_scroll(adj);
        }
    }

    fn remember_banner_scroll(&self, adj: &gtk4::Adjustment) {
        self.banner_scroll_anchor.replace(Some(BannerScrollAnchor {
            adjustment: adj.clone(),
            page_size: adj.page_size(),
            value: adj.value(),
        }));
    }

    fn preserve_banner_scroll(&self, adj: &gtk4::Adjustment) {
        let value = {
            let mut anchor = self.banner_scroll_anchor.borrow_mut();
            let Some(anchor) = anchor.as_mut() else {
                return;
            };
            if anchor.adjustment != *adj || anchor.page_size == adj.page_size() {
                return;
            }
            anchor.page_size = adj.page_size();
            anchor.value
        };
        // GridView anchors rows within the viewport during allocation.
        // As the banner resizes, that can move a long list across either
        // reveal threshold and reverse the animation indefinitely.
        // Preserve the user's offset on viewport changes; ordinary scroll
        // events still update the anchor and can reveal the banner at zero.
        adj.set_value(value);
    }

    fn sync_header_for_tab(&self, adj: &gtk4::Adjustment) {
        let should_collapse = adj.value() > SPACE_BANNER_COLLAPSE_AT
            && (adj.upper() - adj.page_size())
                > self.header.banner_height() + SPACE_BANNER_COLLAPSE_AT;
        self.set_banner_revealed(!should_collapse);
        self.remember_banner_scroll(adj);
    }

    /// Order change restarts the list from page 1; late answers of the
    /// previous order are dropped by the generation counter.
    fn on_order_changed(self: &Rc<Self>) {
        self.model.borrow_mut().restart();
        self.items.remove_all();
        self.vadj.set_value(0.0);
        self.show_status_loading();
        self.load_page();
    }

    /// Tab switch from the mode bar. The dynamics endpoint is
    /// login-enforced: a logged-out user gets a toast and the chips
    /// revert without any request. Switching keeps each grid's content and
    /// scroll position; lazy tabs load on first entry.
    fn on_mode_changed(self: &Rc<Self>) {
        let target = if self.chip_dyn.is_active() {
            SpaceMode::Dynamics
        } else if self.chip_seasons.is_active() {
            SpaceMode::Seasons
        } else if self.chip_articles.is_active() {
            SpaceMode::Articles
        } else if self.chip_fav.is_active() {
            SpaceMode::Fav
        } else if self.chip_bangumi.is_active() {
            SpaceMode::PgcBangumi
        } else if self.chip_cinema.is_active() {
            SpaceMode::PgcCinema
        } else {
            SpaceMode::Arc
        };
        let prev = self.mode.get();
        if target == prev {
            return; // also covers the logged-out revert re-entering here
        }
        if target == SpaceMode::Dynamics && !self.client.has_cookie("bili_jct") {
            self.toast("查看动态需要登录");
            match prev {
                SpaceMode::Arc | SpaceMode::Dynamics => self.chip_arc.set_active(true),
                SpaceMode::Seasons => self.chip_seasons.set_active(true),
                SpaceMode::Articles => self.chip_articles.set_active(true),
                SpaceMode::Fav => self.chip_fav.set_active(true),
                SpaceMode::PgcBangumi => self.chip_bangumi.set_active(true),
                SpaceMode::PgcCinema => self.chip_cinema.set_active(true),
            }
            return;
        }
        self.mode.set(target);
        // Each tab keeps its own order selection; only the active tab's
        // dropdown is shown at the far end of `mode_bar`.
        self.order.set_visible(target == SpaceMode::Arc);
        self.article_order
            .set_visible(target == SpaceMode::Articles);
        if target != SpaceMode::Dynamics {
            self.viewer.close();
        }
        match target {
            SpaceMode::Dynamics => {
                if self.dyn_items.n_items() > 0 {
                    self.dyn_end
                        .set_end(self.dyn_model.borrow().end(), self.dyn_items.n_items() > 0);
                    self.status_spinner.stop();
                    self.stack.set_visible_child_name("dyn_grid");
                    self.sync_header_for_tab(&self.dvadj);
                } else if self.dyn_model.borrow().end() {
                    self.dyn_end.set_end(true, false);
                    self.show_status_empty_dyn();
                } else {
                    self.dyn_end.set_end(false, false);
                    self.show_status_loading();
                    self.load_dyn_batch();
                }
            }
            SpaceMode::Seasons => {
                if self.seasons_items.n_items() > 0 {
                    self.status_spinner.stop();
                    self.stack.set_visible_child_name("seasons_grid");
                    self.sync_header_for_tab(&self.svadj);
                } else if self.seasons_model.borrow().end() {
                    self.show_status_empty_seasons();
                } else {
                    self.show_status_loading();
                    self.load_seasons_batch();
                }
            }
            SpaceMode::Articles => {
                if self.articles_items.n_items() > 0 {
                    self.status_spinner.stop();
                    self.stack.set_visible_child_name("articles_grid");
                    self.sync_header_for_tab(&self.avadj);
                } else if self.articles_model.borrow().end() {
                    self.show_status_empty_articles();
                } else {
                    self.show_status_loading();
                    self.load_articles_batch();
                }
            }
            SpaceMode::Fav => {
                if self.fav_items.n_items() > 0 {
                    self.status_spinner.stop();
                    self.stack.set_visible_child_name("fav_grid");
                    self.sync_header_for_tab(&self.fvadj);
                } else if self.fav_model.borrow().end() {
                    self.show_status_empty_fav();
                } else {
                    self.show_status_loading();
                    self.load_fav_batch();
                }
            }
            SpaceMode::PgcBangumi => self.enter_pgc_follow_tab(PgcChannel::Bangumi),
            SpaceMode::PgcCinema => self.enter_pgc_follow_tab(PgcChannel::Cinema),
            SpaceMode::Arc => {
                if self.items.n_items() > 0 {
                    self.status_spinner.stop();
                    self.stack.set_visible_child_name("grid");
                    self.sync_header_for_tab(&self.vadj);
                } else if self.model.borrow().end() {
                    self.show_status_empty();
                } else {
                    self.show_status_loading();
                    self.load_page();
                }
            }
        }
    }

    /// Restart just the selected tab. Other grids keep their scroll position.
    pub fn refresh(self: &Rc<Self>) {
        if self.opening.get() || self.viewer.is_open() {
            return;
        }
        let (items, adj) = match self.mode.get() {
            SpaceMode::Arc => return self.on_order_changed(),
            SpaceMode::Articles => return self.on_article_order_changed(),
            SpaceMode::Dynamics => {
                self.dyn_model.borrow_mut().reset();
                self.dyn_end.set_end(false, false);
                (&self.dyn_items, &self.dvadj)
            }
            SpaceMode::Seasons => {
                // Unlike the other tabs, these tickets only carry a page number.
                if self.seasons_model.borrow().phase == SpacePhase::Loading {
                    return;
                }
                self.seasons_model.replace(SpaceSeasonsModel::new());
                (&self.seasons_items, &self.svadj)
            }
            SpaceMode::Fav => {
                self.fav_model.borrow_mut().restart();
                (&self.fav_items, &self.fvadj)
            }
            SpaceMode::PgcBangumi | SpaceMode::PgcCinema => {
                let channel = if self.mode.get() == SpaceMode::PgcBangumi {
                    PgcChannel::Bangumi
                } else {
                    PgcChannel::Cinema
                };
                let tab = self.pgc_tab_parts(channel);
                tab.private.set(false);
                tab.stale.set(false);
                tab.model.borrow_mut().restart();
                (tab.items, tab.adj)
            }
        };
        items.remove_all();
        adj.set_value(0.0);
        self.show_status_loading();
        self.retry_active();
    }

    /// Retry button: reload whichever tab is showing.
    fn retry_active(self: &Rc<Self>) {
        match self.mode.get() {
            SpaceMode::Arc => self.load_page(),
            SpaceMode::Dynamics => self.load_dyn_batch(),
            SpaceMode::Seasons => self.load_seasons_batch(),
            SpaceMode::Articles => self.load_articles_batch(),
            SpaceMode::Fav => self.load_fav_batch(),
            SpaceMode::PgcBangumi => self.load_pgc_follow_batch(PgcChannel::Bangumi),
            SpaceMode::PgcCinema => self.load_pgc_follow_batch(PgcChannel::Cinema),
        }
    }

    fn on_activate(self: &Rc<Self>, position: u32) {
        let Some(object) = self.items.item(position).and_downcast::<FeedObject>() else {
            return;
        };
        self.start_open(object.item().bvid.clone());
    }

    /// Grid activation on the dynamics tab: see [`dyn_action`] (a forward
    /// opens its own detail).
    fn on_dyn_activate(self: &Rc<Self>, position: u32) {
        let Some(object) = self.dyn_items.item(position).and_downcast::<DynObject>() else {
            return;
        };
        self.run_dyn_action(dyn_action(object.entry()));
    }

    /// One dynamics action (card activation or a forward's original block).
    fn run_dyn_action(self: &Rc<Self>, action: DynAction) {
        match action {
            DynAction::Play(bvid) => self.start_open(bvid),
            DynAction::Toast(message) => self.toast(message),
            DynAction::Detail(dyn_id) => {
                // Bind first: the shell callback may re-enter this page.
                let open = self.handlers.borrow().open_dynamic.clone();
                match open {
                    Some(open) => open(dyn_id),
                    None => self.toast("图文动态暂不支持查看"),
                }
            }
            DynAction::Article(opus_id) => {
                let open = self.handlers.borrow().open_article.clone();
                match open {
                    Some(open) => open(bili_api::ArticleRef::Opus(opus_id)),
                    None => self.toast("专栏暂不支持查看"),
                }
            }
            // Live room URL or `av` id: the same open path as videos.
            DynAction::Open(input) => self.start_open(input),
            DynAction::Pgc(id) => self.start_open_pgc(bili_api::PgcRef { id, start: None }),
            DynAction::Fav { media_id, title } => {
                let open = self.handlers.borrow().open_fav.clone();
                match open {
                    Some(open) => open(media_id, title),
                    None => self.toast("暂不支持查看收藏夹"),
                }
            }
        }
    }

    /// `vod::prepare_input_on` on tokio (videos by bvid / `av` id, and live
    /// rooms from live dynamic cards); the grid and the order switch stay
    /// inert and a header spinner runs until it settles. Success hands the
    /// prepared stream to the shell, which pushes the player / live page.
    fn start_open(self: &Rc<Self>, input: String) {
        if self.opening.replace(true) {
            return;
        }
        self.set_busy(true);
        let ticket = self.open_gen.get();
        let req = VodRequest::in_app(input);
        let this = Rc::downgrade(self);
        crate::open_timing::begin();
        let client = self.client.clone();
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { vod::prepare_input_on(client, &req).await }).await;
            if let Some(this) = this.upgrade() {
                this.finish_open(ticket, result);
            }
        });
    }

    fn start_open_pgc(self: &Rc<Self>, intent: bili_api::PgcRef) {
        if self.opening.replace(true) {
            return;
        }
        self.set_busy(true);
        let ticket = self.open_gen.get();
        let pref = vod::saved_preference();
        let this = Rc::downgrade(self);
        crate::open_timing::begin();
        let client = self.client.clone();
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                vod::prepare_pgc_on(client, intent, pref)
                    .await
                    .map(|p| vod::Opened::Vod(Box::new(p)))
            })
            .await;
            if let Some(this) = this.upgrade() {
                this.finish_open(ticket, result);
            }
        });
    }

    fn finish_open(
        self: &Rc<Self>,
        ticket: u64,
        result: std::result::Result<anyhow::Result<vod::Opened>, tokio::task::JoinError>,
    ) {
        self.opening.set(false);
        self.set_busy(false);
        if self.open_gen.get() != ticket {
            return;
        }
        let opened = match result {
            Ok(Ok(opened)) => opened,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "open prepare failed");
                self.toast(&format!("{e:#}"));
                return;
            }
            Err(e) => {
                tracing::warn!(error = %e, "open prepare join failed");
                self.toast("后台任务失败");
                return;
            }
        };
        // Bind the handler first: the shell callback pushes a page.
        let opened = match opened {
            vod::Opened::Vod(prepared) => {
                let handler = self.handlers.borrow().open_prepared.clone();
                match handler {
                    Some(open) => open(*prepared),
                    None => {
                        tracing::error!("shell did not connect open_prepared");
                        return;
                    }
                }
            }
            vod::Opened::Live(session) => {
                let handler = self.handlers.borrow().open_live.clone();
                match handler {
                    Some(open) => open(*session),
                    None => {
                        tracing::error!("shell did not connect open_live");
                        return;
                    }
                }
            }
            vod::Opened::Article(article) => {
                let handler = self.handlers.borrow().open_article.clone();
                if let Some(open) = handler {
                    open(article);
                }
                return;
            }
        };
        if let Err(e) = opened {
            tracing::error!(error = %e, "cannot open player page");
            self.toast(&format!("{e:#}"));
        }
    }

    fn set_busy(&self, busy: bool) {
        self.grid.set_sensitive(!busy);
        self.dyn_grid.set_sensitive(!busy);
        self.seasons_grid.set_sensitive(!busy);
        self.articles_grid.set_sensitive(!busy);
        self.fav_grid.set_sensitive(!busy);
        self.pgc_bangumi_grid.set_sensitive(!busy);
        self.pgc_cinema_grid.set_sensitive(!busy);
        self.order.set_sensitive(!busy);
        self.article_order.set_sensitive(!busy);
        self.spinner.set_visible(busy);
        if busy {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
    }

    /// Fill the profile header once from `card` and `space_top_photo`
    /// concurrently (the follow button calibrates `relation` itself, in
    /// parallel). `card.banner` is used only if `space_top_photo` finishes
    /// without a higher-resolution banner so the banner is never fetched twice.
    fn load_header(self: &Rc<Self>) {
        let client = self.client.clone();
        let mid = self.mid;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.card(mid).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(card)) => this.on_card_loaded(card),
                // The placeholder header stays; the upload grid is unaffected.
                Ok(Err(e)) => tracing::debug!(error = %e, "space card failed"),
                Err(e) => tracing::debug!(error = %e, "space card join failed"),
            }
        });

        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.space_top_photo(mid).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(banner)) => this.on_top_photo_loaded(banner),
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "space top photo failed");
                    this.on_top_photo_loaded(None);
                }
                Err(e) => {
                    tracing::debug!(error = %e, "space top photo join failed");
                    this.on_top_photo_loaded(None);
                }
            }
        });
    }

    fn on_card_loaded(self: &Rc<Self>, card: bili_api::SpaceCard) {
        if !card.name.trim().is_empty() {
            *self.owner_name.borrow_mut() = card.name.clone();
        }
        *self.owner_face.borrow_mut() = card.face.clone();
        if self.offline {
            let mut offline_card = card.clone();
            offline_card.face.clear();
            offline_card.banner.clear();
            self.header.set_card(&offline_card, &self.cache);
        } else {
            self.header.set_card_profile(&card, &self.cache);
            let fallback = (!card.banner.is_empty()).then(|| card.banner.clone());
            *self.card_banner.borrow_mut() = fallback.clone();
            if self.top_photo_settled.get()
                && self.top_photo_banner.borrow().is_none()
                && let Some(url) = fallback
            {
                self.header.set_banner(&url, &self.cache);
            }
        }
        self.arc_count.update(CountSource::Card, card.archive_count);
    }

    fn on_top_photo_loaded(&self, banner: Option<String>) {
        self.top_photo_settled.set(true);
        if self.offline {
            return;
        }
        let banner = banner.filter(|s| !s.is_empty());
        if let Some(url) = banner {
            *self.top_photo_banner.borrow_mut() = Some(url.clone());
            self.header.set_banner(&url, &self.cache);
        } else if let Some(fallback) = self.card_banner.borrow().clone() {
            self.header.set_banner(&fallback, &self.cache);
        }
    }

    /// Counts are independent of the tab loaders. Failure leaves each chip
    /// free to pick up its count from the corresponding list response.
    fn load_navnum(self: &Rc<Self>) {
        let client = self.client.clone();
        let mid = self.mid;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.space_navnum(mid).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(nav)) => this.on_navnum_loaded(nav),
                _ => tracing::debug!("space navnum unavailable"),
            }
        });
    }

    fn on_navnum_loaded(&self, nav: SpaceNavNum) {
        let own = self.is_own_space();
        self.arc_count.update(CountSource::Nav, nav.video);
        self.seasons_count
            .update(CountSource::Nav, nav.seasons_count(own));
        self.articles_count.update(CountSource::Nav, nav.article);
        self.fav_count.update(CountSource::Nav, nav.fav_count(own));
        if !self.pgc_bangumi_private.get() {
            self.bangumi_count.update(CountSource::Nav, nav.bangumi);
        }
        if !self.pgc_cinema_private.get() {
            self.cinema_count.update(CountSource::Nav, nav.cinema);
        }
    }

    /// Request the next page (scroll trigger, retry button, auto-fill).
    fn load_page(self: &Rc<Self>) {
        if self.offline {
            return;
        }
        let Some(ticket) = self.model.borrow_mut().begin_load() else {
            return;
        };
        if self.items.n_items() == 0 {
            self.show_status_loading();
        }
        let client = self.client.clone();
        let mid = self.mid;
        let order = order_from_selected(self.order.selected());
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.space_arc_list(mid, ticket.page, order).await })
                    .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_loaded(ticket, page),
                Ok(Err(ref e)) => this.on_failed(ticket, &space_error_text(e)),
                Err(e) => this.on_failed(ticket, &format!("space join: {e}")),
            }
        });
    }

    fn on_loaded(self: &Rc<Self>, ticket: SpaceTicket, page: bili_api::SpaceArcPage) {
        let count = page.count;
        let Some(fresh) = self.model.borrow_mut().loaded(ticket, page) else {
            return; // order change happened mid-flight
        };
        self.arc_count.update(CountSource::List, count);
        let owner_name = self.owner_name.borrow().clone();
        for item in fresh {
            self.items
                .append(&FeedObject::new(item.into_feed_item(&owner_name, self.mid)));
        }
        if self.mode.get() != SpaceMode::Arc {
            return; // dynamics tab is showing: data only, never its view
        }
        if self.items.n_items() > 0 {
            self.status_spinner.stop();
            self.stack.set_visible_child_name("grid");
        } else if self.model.borrow().end() {
            self.show_status_empty();
            return;
        }
        // A grid shorter than the viewport never fires `value-changed`; the
        // next page is pulled once layout has updated the adjustment.
        if self.model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_arc_if_short();
                }
            });
        }
    }

    fn autofill_arc_if_short(self: &Rc<Self>) {
        if self.mode.get() != SpaceMode::Arc {
            return;
        }
        let fill = self.model.borrow().can_autofill()
            && content_shorter_than_viewport(self.vadj.upper(), self.vadj.page_size());
        if fill {
            self.load_page();
        }
    }

    fn on_failed(self: &Rc<Self>, ticket: SpaceTicket, message: &str) {
        if !self.model.borrow_mut().failed(ticket) {
            return;
        }
        if self.mode.get() != SpaceMode::Arc {
            return; // dynamics tab is showing: drop the failure silently
        }
        if self.items.n_items() == 0 {
            self.show_status_failed(message);
        } else {
            self.toast(message);
        }
    }

    /// Request the next dynamics page (`feed/space`; scroll
    /// trigger, retry button, auto-fill, filtered-batch continuation).
    fn load_dyn_batch(self: &Rc<Self>) {
        if self.offline {
            return;
        }
        let Some(ticket) = self.dyn_model.borrow_mut().begin_load() else {
            return;
        };
        if self.dyn_items.n_items() == 0 {
            self.show_status_loading();
        }
        let client = self.client.clone();
        let mid = u64::try_from(self.mid).unwrap_or(0);
        let offset = ticket.offset.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.feed_space(mid, offset.as_deref()).await })
                    .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_dyn_loaded(ticket, page),
                Ok(Err(e)) => {
                    let message = match &e {
                        bili_api::Error::RiskVerification { .. } => {
                            "触发 B 站风控，请稍后再试".to_owned()
                        }
                        bili_api::Error::NotLoggedIn => "登录状态已失效，请重新登录".to_owned(),
                        e => e.to_string(),
                    };
                    let not_logged_in = matches!(e, bili_api::Error::NotLoggedIn);
                    this.on_dyn_failed(ticket, &message, not_logged_in);
                }
                Err(e) => this.on_dyn_failed(ticket, &format!("dynamics join: {e}"), false),
            }
        });
    }

    fn on_dyn_loaded(self: &Rc<Self>, ticket: DynTicket, page: DynamicsPage) {
        let Some(fresh) = self.dyn_model.borrow_mut().loaded(ticket, page) else {
            return; // mode switch happened mid-flight
        };
        for entry in fresh {
            self.dyn_items
                .append(&DynObject::new(entry, &self.dyn_store));
        }
        self.dyn_end
            .set_end(self.dyn_model.borrow().end(), self.dyn_items.n_items() > 0);
        // The user may have switched back to the arc tab while this request
        // was in flight: keep the data, but don't yank the view or the
        // status page. A continuation of a filtered-out streak resumes on
        // the next mode entry (`on_mode_changed` re-requests when the list
        // is empty).
        if self.mode.get() != SpaceMode::Dynamics {
            return;
        }
        if self.dyn_items.n_items() == 0 {
            if self.dyn_model.borrow().end() {
                self.show_status_empty_dyn();
            } else {
                // The whole batch was filtered (live rcmd / pgc / all
                // duplicates): keep pulling; the model caps the streak
                // (MAX_FILTERED_BATCHES) so this cannot storm the endpoint.
                self.load_dyn_batch();
            }
            return;
        }
        self.stack.set_visible_child_name("dyn_grid");
        self.status_spinner.stop();
        // A grid shorter than the viewport never fires `value-changed`; the
        // next page is pulled once layout has updated the adjustment. Same
        // two-entry-point contract as the home dynamics grid (post-load
        // idle check plus the adjustment `changed` handler, home-feed spec).
        if self.dyn_model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_dyn_if_short();
                }
            });
        }
    }

    /// Pull the next dynamics page when the grid is shorter than the
    /// viewport and no request is in flight. Shared by the post-load idle
    /// check and the adjustment's `changed` handler (the 10-25 first-batch
    /// deadlock contract).
    fn autofill_dyn_if_short(self: &Rc<Self>) {
        if self.mode.get() != SpaceMode::Dynamics {
            return; // arc tab is showing: no background pulls for a hidden grid
        }
        // Bind the decision first: `load_dyn_batch` borrows the model again
        // (see widgets spec and on_scroll).
        let fill = self.dyn_model.borrow().can_autofill()
            && content_shorter_than_viewport(self.dvadj.upper(), self.dvadj.page_size());
        if fill {
            self.load_dyn_batch();
        }
    }

    fn on_dyn_scroll(self: &Rc<Self>) {
        if self.mode.get() != SpaceMode::Dynamics {
            return; // arc tab is showing: the hidden adjustment is stale
        }
        let adj = &self.dvadj;
        self.update_banner_reveal_for(adj);
        // Bind the decision first: `load_dyn_batch` borrows the model again
        // (see widgets spec and on_scroll).
        let should_load = self.dyn_model.borrow_mut().scroll_should_load(
            adj.upper(),
            adj.value(),
            adj.page_size(),
        );
        if should_load {
            self.load_dyn_batch();
        }
    }

    fn on_dyn_failed(self: &Rc<Self>, ticket: DynTicket, message: &str, not_logged_in: bool) {
        if !self.dyn_model.borrow_mut().failed(ticket) {
            return;
        }
        // Same view-ownership rule as `on_dyn_loaded`: never pull the user
        // off the arc grid for a dynamics failure.
        if self.mode.get() != SpaceMode::Dynamics {
            return;
        }
        if not_logged_in {
            // The session died while the dynamics tab was open: silently
            // revert to the arc tab instead of showing a doomed retry (the
            // logout-fallback invariant). Activating the 投稿 chip re-enters
            // `on_mode_changed`, which early-returns for the no-op.
            self.viewer.close();
            self.mode.set(SpaceMode::Arc);
            self.chip_arc.set_active(true);
            self.order.set_visible(true);
            self.article_order.set_visible(false);
            if self.items.n_items() > 0 {
                self.stack.set_visible_child_name("grid");
                self.sync_header_for_tab(&self.vadj);
            } else {
                self.show_status_loading();
                self.load_page();
            }
            return;
        }
        if self.dyn_items.n_items() == 0 {
            self.show_status_failed(message);
        } else {
            self.toast(message);
        }
    }

    fn on_scroll(self: &Rc<Self>) {
        if self.mode.get() != SpaceMode::Arc {
            return; // dynamics tab is showing: the hidden adjustment is stale
        }
        let adj = &self.vadj;
        self.update_banner_reveal_for(adj);
        // Bind the decision first: `load_page` borrows the model again, and
        // a borrow held across the call would panic (see widgets spec).
        let should_load =
            self.model
                .borrow_mut()
                .scroll_should_load(adj.upper(), adj.value(), adj.page_size());
        if should_load {
            self.load_page();
        }
    }

    fn on_seasons_activate(self: &Rc<Self>, position: u32) {
        let Some(object) = self
            .seasons_items
            .item(position)
            .and_downcast::<CollectionObject>()
        else {
            return;
        };
        let open = self.handlers.borrow().open_collection.clone();
        if let Some(open) = open {
            open(
                object.item().clone(),
                self.owner_name.borrow().clone(),
                self.owner_face.borrow().clone(),
            );
        } else {
            tracing::error!("shell did not connect open_collection");
        }
    }

    fn load_seasons_batch(self: &Rc<Self>) {
        if self.offline {
            return;
        }
        let Some(ticket) = self.seasons_model.borrow_mut().begin_load() else {
            return;
        };
        if self.seasons_items.n_items() == 0 {
            self.show_status_loading();
        }
        let client = self.client.clone();
        let mid = self.mid;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.space_seasons_series(mid, ticket.page).await })
                    .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_seasons_loaded(ticket, page),
                Ok(Err(ref e)) => this.on_seasons_failed(&space_error_text(e)),
                Err(e) => this.on_seasons_failed(&format!("seasons join: {e}")),
            }
        });
    }

    fn on_seasons_loaded(self: &Rc<Self>, ticket: SpaceSeasonsTicket, page: SpaceCollectionsPage) {
        let total = page.total;
        let fresh = self.seasons_model.borrow_mut().loaded(ticket, page);
        self.seasons_count.update(CountSource::List, total);
        for item in fresh {
            self.seasons_items.append(&CollectionObject::new(item));
        }
        if self.mode.get() != SpaceMode::Seasons {
            return;
        }
        if self.seasons_items.n_items() > 0 {
            self.stack.set_visible_child_name("seasons_grid");
        } else if self.seasons_model.borrow().end() {
            self.show_status_empty_seasons();
            return;
        }
        if self.seasons_model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_seasons_if_short();
                }
            });
        }
    }

    fn autofill_seasons_if_short(self: &Rc<Self>) {
        if self.mode.get() != SpaceMode::Seasons {
            return;
        }
        let fill = self.seasons_model.borrow().can_autofill()
            && content_shorter_than_viewport(self.svadj.upper(), self.svadj.page_size());
        if fill {
            self.load_seasons_batch();
        }
    }

    fn on_seasons_scroll(self: &Rc<Self>) {
        if self.mode.get() != SpaceMode::Seasons {
            return;
        }
        let adj = &self.svadj;
        self.update_banner_reveal_for(adj);
        let should_load = self.seasons_model.borrow_mut().scroll_should_load(
            adj.upper(),
            adj.value(),
            adj.page_size(),
        );
        if should_load {
            self.load_seasons_batch();
        }
    }

    fn on_seasons_failed(self: &Rc<Self>, message: &str) {
        self.seasons_model.borrow_mut().failed();
        if self.mode.get() != SpaceMode::Seasons {
            return;
        }
        if self.seasons_items.n_items() == 0 {
            self.show_status_failed(message);
        } else {
            self.toast(message);
        }
    }

    fn on_article_order_changed(self: &Rc<Self>) {
        if self.mode.get() != SpaceMode::Articles {
            return;
        }
        self.articles_model.borrow_mut().restart();
        self.articles_items.remove_all();
        self.avadj.set_value(0.0);
        self.show_status_loading();
        self.load_articles_batch();
    }

    fn on_articles_activate(self: &Rc<Self>, position: u32) {
        let Some(object) = self
            .articles_items
            .item(position)
            .and_downcast::<SpaceArticleObject>()
        else {
            return;
        };
        let open = self.handlers.borrow().open_article.clone();
        match open {
            Some(open) => open(bili_api::ArticleRef::Cv(object.item().cv)),
            None => self.toast("专栏暂不支持查看"),
        }
    }

    fn load_articles_batch(self: &Rc<Self>) {
        if self.offline {
            return;
        }
        let Some(ticket) = self.articles_model.borrow_mut().begin_load() else {
            return;
        };
        if self.articles_items.n_items() == 0 {
            self.show_status_loading();
        }
        let client = self.client.clone();
        let mid = self.mid;
        let order = article_order_from_selected(self.article_order.selected());
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.space_articles(mid, ticket.page, order).await })
                    .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_articles_loaded(ticket, page),
                Ok(Err(ref e)) => this.on_articles_failed(ticket, &space_error_text(e)),
                Err(e) => this.on_articles_failed(ticket, &format!("articles join: {e}")),
            }
        });
    }

    fn on_articles_loaded(self: &Rc<Self>, ticket: SpaceArticlesTicket, page: SpaceArticlesPage) {
        let count = page.count;
        let Some(fresh) = self.articles_model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        self.articles_count.update(CountSource::List, count);
        for item in fresh {
            self.articles_items.append(&SpaceArticleObject::new(item));
        }
        if self.mode.get() != SpaceMode::Articles {
            return;
        }
        if self.articles_items.n_items() > 0 {
            self.status_spinner.stop();
            self.stack.set_visible_child_name("articles_grid");
        } else if self.articles_model.borrow().end() {
            self.show_status_empty_articles();
            return;
        }
        if self.articles_model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_articles_if_short();
                }
            });
        }
    }

    fn autofill_articles_if_short(self: &Rc<Self>) {
        if self.mode.get() != SpaceMode::Articles {
            return;
        }
        let fill = self.articles_model.borrow().can_autofill()
            && content_shorter_than_viewport(self.avadj.upper(), self.avadj.page_size());
        if fill {
            self.load_articles_batch();
        }
    }

    fn on_articles_scroll(self: &Rc<Self>) {
        if self.mode.get() != SpaceMode::Articles {
            return;
        }
        let adj = &self.avadj;
        self.update_banner_reveal_for(adj);
        let should_load = self.articles_model.borrow_mut().scroll_should_load(
            adj.upper(),
            adj.value(),
            adj.page_size(),
        );
        if should_load {
            self.load_articles_batch();
        }
    }

    fn on_articles_failed(self: &Rc<Self>, ticket: SpaceArticlesTicket, message: &str) {
        if !self.articles_model.borrow_mut().failed(ticket) {
            return;
        }
        if self.mode.get() != SpaceMode::Articles {
            return;
        }
        if self.articles_items.n_items() == 0 {
            self.show_status_failed(message);
        } else {
            self.toast(message);
        }
    }

    fn on_fav_activate(&self, position: u32) {
        let Some(folder) = self
            .fav_items
            .item(position)
            .and_downcast::<FavFolderObject>()
        else {
            return;
        };
        let open = self.handlers.borrow().open_fav.clone();
        if let Some(open) = open {
            open(folder.item().id, folder.item().title.clone());
        }
    }

    fn load_fav_batch(self: &Rc<Self>) {
        if self.offline {
            return;
        }
        let Some(ticket) = self.fav_model.borrow_mut().begin_load() else {
            return;
        };
        if self.fav_items.n_items() == 0 {
            self.show_status_loading();
        }
        let client = self.client.clone();
        let mid = self.mid;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.fav_folders(mid, ticket.page).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            let message = match result {
                Ok(Ok(page)) => return this.on_fav_loaded(ticket, page),
                Ok(Err(e)) => space_error_text(&e),
                Err(_) => "后台任务失败".to_owned(),
            };
            if !this.fav_model.borrow_mut().failed(ticket) || this.mode.get() != SpaceMode::Fav {
                return;
            }
            if this.fav_items.n_items() == 0 {
                this.show_status_failed(&message);
            } else {
                this.toast(&message);
            }
        });
    }

    fn on_fav_loaded(self: &Rc<Self>, ticket: FavFoldersTicket, mut page: FavFolderPage) {
        let count = u64::try_from(page.count).unwrap_or(0);
        let own = self.is_own_space();
        page.folders
            .retain(|folder| folder.id > 0 && (own || folder.is_public()));
        let Some(fresh) = self.fav_model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        self.fav_count.update(CountSource::List, count);
        for folder in fresh {
            self.fav_items.append(&FavFolderObject::new(folder));
        }
        if self.mode.get() != SpaceMode::Fav {
            return;
        }
        if self.fav_items.n_items() == 0 {
            self.show_status_empty_fav();
            return;
        }
        self.status_spinner.stop();
        self.stack.set_visible_child_name("fav_grid");
        if self.fav_model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_fav_if_short();
                }
            });
        }
    }

    fn autofill_fav_if_short(self: &Rc<Self>) {
        if self.mode.get() != SpaceMode::Fav {
            return;
        }
        let fill = self.fav_model.borrow().can_autofill()
            && content_shorter_than_viewport(self.fvadj.upper(), self.fvadj.page_size());
        if fill {
            self.load_fav_batch();
        }
    }

    fn on_fav_scroll(self: &Rc<Self>) {
        if self.mode.get() != SpaceMode::Fav {
            return;
        }
        let adj = &self.fvadj;
        self.update_banner_reveal_for(adj);
        let should_load = self.fav_model.borrow_mut().scroll_should_load(
            adj.upper(),
            adj.value(),
            adj.page_size(),
        );
        if should_load {
            self.load_fav_batch();
        }
    }

    fn show_status_empty_fav(&self) {
        self.set_banner_revealed(true);
        self.status_spinner.stop();
        self.retry_btn.set_visible(false);
        if self.is_own_space() {
            self.status.set_title("暂无收藏夹");
            self.status.set_description(None);
        } else {
            self.status.set_title("暂无公开收藏夹");
            self.status
                .set_description(Some("该用户未公开或暂无公开收藏夹"));
        }
        self.status.set_child(None::<&gtk4::Widget>);
        self.stack.set_visible_child_name("status");
    }

    fn is_own_space(&self) -> bool {
        self.own_mid > 0 && self.mid == self.own_mid
    }

    fn pgc_tab_parts(&self, channel: PgcChannel) -> PgcTabRefs<'_> {
        match channel {
            PgcChannel::Bangumi => PgcTabRefs {
                mode: SpaceMode::PgcBangumi,
                grid_name: "pgc_bangumi_grid",
                model: &self.pgc_bangumi_model,
                items: &self.pgc_bangumi_items,
                grid: &self.pgc_bangumi_grid,
                adj: &self.bvadj,
                count_lbl: &self.bangumi_count,
                started: &self.pgc_bangumi_started,
                private: &self.pgc_bangumi_private,
                stale: &self.pgc_bangumi_stale,
            },
            PgcChannel::Cinema => PgcTabRefs {
                mode: SpaceMode::PgcCinema,
                grid_name: "pgc_cinema_grid",
                model: &self.pgc_cinema_model,
                items: &self.pgc_cinema_items,
                grid: &self.pgc_cinema_grid,
                adj: &self.cvadj,
                count_lbl: &self.cinema_count,
                started: &self.pgc_cinema_started,
                private: &self.pgc_cinema_private,
                stale: &self.pgc_cinema_stale,
            },
        }
    }

    fn enter_pgc_follow_tab(self: &Rc<Self>, channel: PgcChannel) {
        let PgcTabRefs {
            grid_name,
            model,
            items,
            adj,
            started,
            private,
            stale,
            ..
        } = self.pgc_tab_parts(channel);
        if private.get() {
            self.show_status_private_pgc(channel);
            return;
        }
        if stale.replace(false) && started.get() {
            model.borrow_mut().restart();
            items.remove_all();
            adj.set_value(0.0);
            self.show_status_loading();
            self.load_pgc_follow_batch(channel);
            return;
        }
        if items.n_items() > 0 {
            self.status_spinner.stop();
            self.stack.set_visible_child_name(grid_name);
            self.sync_header_for_tab(adj);
        } else if model.borrow().end() {
            self.show_status_empty_pgc(channel);
        } else {
            self.show_status_loading();
            if !started.replace(true) {
                self.load_pgc_follow_batch(channel);
            }
        }
    }

    fn on_pgc_follow_activate(self: &Rc<Self>, channel: PgcChannel, position: u32) {
        let PgcTabRefs { items, .. } = self.pgc_tab_parts(channel);
        let Some(object) = items.item(position).and_downcast::<PgcFollowObject>() else {
            return;
        };
        let season_id = object.item().season_id;
        if season_id == 0 {
            return;
        }
        self.start_open_pgc(PgcRef {
            id: PgcId::Season(season_id),
            start: None,
        });
    }

    fn load_pgc_follow_batch(self: &Rc<Self>, channel: PgcChannel) {
        if self.offline {
            return;
        }
        let PgcTabRefs {
            mode,
            model,
            items,
            started,
            private,
            ..
        } = self.pgc_tab_parts(channel);
        if private.get() {
            return;
        }
        started.set(true);
        let Some(ticket) = model.borrow_mut().begin_load() else {
            return;
        };
        if items.n_items() == 0 && self.mode.get() == mode {
            self.show_status_loading();
        }
        let client = self.client.clone();
        let mid = self.mid;
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(
                    async move { client.pgc_follow_list(mid, channel, ticket.page).await },
                )
                .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => this.on_pgc_follow_loaded(channel, ticket, page),
                Ok(Err(ref e)) => this.on_pgc_follow_failed(channel, ticket, e),
                Err(e) => {
                    tracing::warn!(error = %e, "space pgc follow join failed");
                    this.on_pgc_follow_failed_msg(channel, ticket, "后台任务失败", false);
                }
            }
        });
    }

    fn on_pgc_follow_loaded(
        self: &Rc<Self>,
        channel: PgcChannel,
        ticket: PgcFollowTicket,
        page: ApiFollowPage,
    ) {
        let PgcTabRefs {
            mode,
            grid_name,
            model,
            items,
            count_lbl,
            ..
        } = self.pgc_tab_parts(channel);
        let Some(fresh) = model.borrow_mut().loaded(ticket, page) else {
            return;
        };
        if let Some(total) = model.borrow().count() {
            count_lbl.update(CountSource::List, total);
        }
        if self.is_own_space() {
            self.pgc_follow.seed_from_own_list(&fresh);
        }
        for item in fresh {
            items.append(&PgcFollowObject::new(item));
        }
        if self.mode.get() != mode {
            return;
        }
        self.status_spinner.stop();
        if items.n_items() > 0 {
            self.stack.set_visible_child_name(grid_name);
        } else if model.borrow().end() {
            self.show_status_empty_pgc(channel);
            return;
        }
        if model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_pgc_follow_if_short(channel);
                }
            });
        }
    }

    fn autofill_pgc_follow_if_short(self: &Rc<Self>, channel: PgcChannel) {
        let PgcTabRefs {
            mode,
            model,
            adj,
            private,
            ..
        } = self.pgc_tab_parts(channel);
        if self.mode.get() != mode || private.get() {
            return;
        }
        let fill = model.borrow().can_autofill()
            && content_shorter_than_viewport(adj.upper(), adj.page_size());
        if fill {
            self.load_pgc_follow_batch(channel);
        }
    }

    fn on_pgc_follow_scroll(self: &Rc<Self>, channel: PgcChannel) {
        let PgcTabRefs {
            mode,
            model,
            adj,
            private,
            ..
        } = self.pgc_tab_parts(channel);
        if self.mode.get() != mode || private.get() {
            return;
        }
        self.update_banner_reveal_for(adj);
        let should_load =
            model
                .borrow_mut()
                .scroll_should_load(adj.upper(), adj.value(), adj.page_size());
        if should_load {
            self.load_pgc_follow_batch(channel);
        }
    }

    fn on_pgc_follow_failed(
        self: &Rc<Self>,
        channel: PgcChannel,
        ticket: PgcFollowTicket,
        err: &bili_api::Error,
    ) {
        let private = is_private_error(err);
        let message = follow_error_message(err);
        self.on_pgc_follow_failed_msg(channel, ticket, &message, private);
    }

    fn on_pgc_follow_failed_msg(
        self: &Rc<Self>,
        channel: PgcChannel,
        ticket: PgcFollowTicket,
        message: &str,
        private: bool,
    ) {
        let PgcTabRefs {
            mode,
            model,
            items,
            count_lbl,
            private: priv_flag,
            ..
        } = self.pgc_tab_parts(channel);
        if !model.borrow_mut().failed(ticket) {
            return;
        }
        if private {
            priv_flag.set(true);
            count_lbl.label.set_visible(false);
        }
        if self.mode.get() != mode {
            return;
        }
        if private {
            self.show_status_private_pgc(channel);
        } else if items.n_items() == 0 {
            self.show_status_failed(message);
        } else {
            self.toast(message);
        }
    }

    fn park_pgc_grid_focus(&self, grid: &gtk4::GridView) {
        let Some(window) = self.nav_page.root().and_downcast::<gtk4::Window>() else {
            return;
        };
        let Some(focus) = GtkWindowExt::focus(&window) else {
            return;
        };
        if focus != *grid.upcast_ref::<gtk4::Widget>() && !focus.is_ancestor(grid) {
            return;
        }
        if !self.header_bar.child_focus(gtk4::DirectionType::TabForward) {
            GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
        }
    }

    fn on_pgc_follow_event(&self, event: &PgcFollowEvent) {
        if let PgcFollowEvent::IdentityReset = event {
            self.open_gen.set(self.open_gen.get().wrapping_add(1));
            self.opening.set(false);
            return;
        }
        if !self.is_own_space() {
            return;
        }
        match event {
            PgcFollowEvent::Changed {
                season_id,
                channel,
                followed: false,
                ..
            } => {
                let PgcTabRefs {
                    mode,
                    model,
                    items,
                    grid,
                    count_lbl,
                    started,
                    ..
                } = self.pgc_tab_parts(*channel);
                let mut found = None;
                for idx in 0..items.n_items() {
                    if let Some(obj) = items.item(idx).and_downcast::<PgcFollowObject>()
                        && obj.item().season_id == *season_id
                    {
                        found = Some(idx);
                        break;
                    }
                }
                if let Some(idx) = found {
                    self.park_pgc_grid_focus(grid);
                    items.remove(idx);
                }
                let removed = model.borrow_mut().note_removed(*season_id);
                if found.is_some() || removed {
                    if let Some(total) = model.borrow().count() {
                        count_lbl.update(CountSource::List, total);
                    }
                    if self.mode.get() == mode && started.get() && items.n_items() == 0 {
                        self.show_status_empty_pgc(*channel);
                    }
                }
            }
            PgcFollowEvent::Changed {
                season_id,
                channel,
                followed: true,
                summary,
            } => {
                let PgcTabRefs {
                    mode,
                    grid_name,
                    model,
                    items,
                    count_lbl,
                    started,
                    private,
                    stale,
                    ..
                } = self.pgc_tab_parts(*channel);
                if private.get() || !started.get() {
                    return;
                }
                let Some(item) = summary.as_deref().cloned() else {
                    stale.set(true);
                    return;
                };
                if !model.borrow_mut().note_added(*season_id) {
                    return;
                }
                items.insert(0, &PgcFollowObject::new(item));
                if let Some(total) = model.borrow().count() {
                    count_lbl.update(CountSource::List, total);
                }
                if self.mode.get() == mode {
                    self.status_spinner.stop();
                    self.stack.set_visible_child_name(grid_name);
                }
            }
            PgcFollowEvent::IdentityReset
            | PgcFollowEvent::Seeded { .. }
            | PgcFollowEvent::BusyChanged { .. } => {}
        }
    }

    fn show_status_loading(&self) {
        self.set_banner_revealed(true);
        self.retry_btn.set_visible(false);
        self.status.set_title("加载中");
        self.status.set_description(None);
        self.status.set_child(Some(&self.status_spinner));
        self.status_spinner.start();
        self.stack.set_visible_child_name("status");
    }

    fn show_status_failed(&self, message: &str) {
        self.set_banner_revealed(true);
        self.status_spinner.stop();
        self.status.set_title("加载失败");
        self.status.set_description(Some(message));
        self.status.set_child(Some(&self.retry_btn));
        self.retry_btn.set_visible(true);
        self.stack.set_visible_child_name("status");
    }

    fn show_status_empty(&self) {
        self.set_banner_revealed(true);
        self.status_spinner.stop();
        self.status.set_title("该 UP 暂无投稿");
        self.status.set_description(None);
        self.status.set_child(None::<&gtk4::Widget>);
        self.stack.set_visible_child_name("status");
    }

    /// Dynamics empty state: no retry button (the filtered-batch cap and
    /// the end detection are the only ways here, and both are final).
    fn show_status_empty_dyn(&self) {
        self.set_banner_revealed(true);
        self.status_spinner.stop();
        self.status.set_title("该 UP 暂无动态");
        self.status.set_description(None);
        self.status.set_child(None::<&gtk4::Widget>);
        self.stack.set_visible_child_name("status");
    }

    fn show_status_empty_seasons(&self) {
        self.set_banner_revealed(true);
        self.status_spinner.stop();
        self.status.set_title("该 UP 暂无合集和系列");
        self.status.set_description(None);
        self.status.set_child(None::<&gtk4::Widget>);
        self.stack.set_visible_child_name("status");
    }

    fn show_status_empty_articles(&self) {
        self.set_banner_revealed(true);
        self.status_spinner.stop();
        self.status.set_title("该 UP 暂无专栏");
        self.status.set_description(None);
        self.status.set_child(None::<&gtk4::Widget>);
        self.stack.set_visible_child_name("status");
    }

    fn show_status_empty_pgc(&self, channel: PgcChannel) {
        self.set_banner_revealed(true);
        self.status_spinner.stop();
        self.retry_btn.set_visible(false);
        self.status.set_title(match channel {
            PgcChannel::Bangumi => "暂无追番",
            PgcChannel::Cinema => "暂无追剧",
        });
        self.status.set_description(None);
        self.status.set_child(None::<&gtk4::Widget>);
        self.stack.set_visible_child_name("status");
    }

    fn show_status_private_pgc(&self, channel: PgcChannel) {
        self.set_banner_revealed(true);
        self.status_spinner.stop();
        self.retry_btn.set_visible(false);
        self.status.set_title(match channel {
            PgcChannel::Bangumi => "未公开追番列表",
            PgcChannel::Cinema => "未公开追剧列表",
        });
        self.status.set_description(Some("该用户未公开此列表"));
        self.status.set_child(None::<&gtk4::Widget>);
        self.stack.set_visible_child_name("status");
    }
}

fn space_error_text(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        e => e.to_string(),
    }
}

fn build_collection_grid(items: &gio::ListStore, cache: &Rc<CoverCache>) -> gtk4::GridView {
    let selection = gtk4::NoSelection::new(Some(items.clone()));
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        list_item.set_child(Some(&CollectionCard::new()));
    });
    {
        let cache = Rc::clone(cache);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let Some(card) = list_item.child().and_downcast::<CollectionCard>() else {
                return;
            };
            let Some(item) = list_item.item() else {
                return;
            };
            if let Some(collection) = item.downcast_ref::<CollectionObject>() {
                card.bind(collection, &cache);
            } else if let Some(folder) = item.downcast_ref::<FavFolderObject>() {
                card.bind_fav(folder.item(), &cache);
            }
        });
    }
    factory.connect_unbind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        if let Some(card) = list_item.child().and_downcast::<CollectionCard>() {
            card.unbind();
        }
    });
    let grid = gtk4::GridView::new(Some(selection), Some(factory));
    grid.add_css_class(crate::pages::home::FEED_GRID);
    grid.set_min_columns(1);
    grid.set_max_columns(6);
    grid.set_single_click_activate(true);
    grid.set_hexpand(true);
    grid.set_vexpand(true);
    grid
}

/// Keep the source on the chip: sorting resets a list model, but should
/// never let a late profile or navigation response replace its total.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CountSource {
    Card,
    Nav,
    List,
}

struct ChipCount {
    label: gtk4::Label,
    source: Cell<CountSource>,
}

impl ChipCount {
    fn update(&self, source: CountSource, count: u64) {
        if source >= self.source.get() {
            self.source.set(source);
            self.label.set_label(&format_views(count));
            self.label.set_visible(true);
        }
    }
}

/// A right-hand count label stays hidden until a count arrives.
fn count_chip(title: &str) -> (gtk4::ToggleButton, ChipCount) {
    let label = gtk4::Label::new(Some(title));
    let count = gtk4::Label::builder()
        .visible(false)
        .css_classes([theme::CHIP_COUNT, "dim-label"])
        .build();
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    row.append(&label);
    row.append(&count);
    let btn = group_chip(title);
    btn.set_child(Some(&row));
    (
        btn,
        ChipCount {
            label: count,
            source: Cell::new(CountSource::Card),
        },
    )
}

fn order_from_selected(selected: u32) -> SpaceArcOrder {
    match selected {
        1 => SpaceArcOrder::Click,
        2 => SpaceArcOrder::Stow,
        _ => SpaceArcOrder::Pubdate,
    }
}

fn article_order_from_selected(selected: u32) -> SpaceArticleOrder {
    match selected {
        1 => SpaceArticleOrder::View,
        2 => SpaceArticleOrder::Fav,
        _ => SpaceArticleOrder::PublishTime,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn space_action_visibility_requires_valid_other_mid_and_whisper_login() {
        for (mid, own_mid, follow, whisper) in [
            (-1, -1, false, false),
            (-1, 0, false, false),
            (-1, 42, false, false),
            (0, -1, false, false),
            (0, 0, false, false),
            (0, 42, false, false),
            (42, -1, true, false),
            (42, 0, true, false),
            (42, 42, false, false),
            (42, 999, true, true),
        ] {
            assert_eq!(shows_space_follow(mid, own_mid), follow, "{mid}, {own_mid}");
            assert_eq!(
                shows_space_whisper(mid, own_mid),
                whisper,
                "{mid}, {own_mid}"
            );
        }
    }

    fn assert_children(container: &gtk4::Box, expected: &[&gtk4::Widget]) {
        let mut child = container.first_child();
        for expected in expected {
            assert_eq!(child.as_ref(), Some(*expected));
            child = expected.next_sibling();
        }
        assert!(child.is_none(), "unexpected extra child");
    }

    fn item(bvid: &str) -> SpaceArcItem {
        SpaceArcItem {
            bvid: bvid.to_owned(),
            title: String::new(),
            cover: String::new(),
            play: 0,
            danmaku: None,
            like: None,
            created: 0,
            duration: 0,
        }
    }

    fn page(echo: u32, count: u64, bvids: &[&str]) -> bili_api::SpaceArcPage {
        bili_api::SpaceArcPage {
            items: bvids.iter().map(|b| item(b)).collect(),
            page: echo,
            count,
        }
    }

    #[test]
    fn begin_load_pages_and_blocks_in_flight() {
        let mut m = SpaceModel::new();
        let t1 = m.begin_load().expect("idle");
        assert_eq!(t1.page, 1);
        assert!(m.begin_load().is_none(), "second begin must merge");
        m.loaded(t1, page(1, 90, &["a"])).expect("fresh generation");
        let t2 = m.begin_load().expect("idle");
        assert_eq!(t2.page, 2);
    }

    #[test]
    fn loaded_dedups_across_pages() {
        let mut m = SpaceModel::new();
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(1, 90, &["a", "b", "a"])).expect("fresh");
        assert_eq!(
            fresh.iter().map(|i| i.bvid.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
        let t = m.begin_load().expect("idle");
        let fresh = m.loaded(t, page(2, 90, &["b", "c"])).expect("fresh");
        assert_eq!(
            fresh.iter().map(|i| i.bvid.as_str()).collect::<Vec<_>>(),
            ["c"]
        );
    }

    #[test]
    fn count_ends_the_list_and_blocks_requests_past_it() {
        // count=61, ps=30: pages 1..=3 exist; after page 3 nothing follows.
        let mut m = SpaceModel::new();
        for p in 1..=2 {
            let t = m.begin_load().expect("page exists");
            assert_eq!(t.page, p);
            m.loaded(t, page(p, 61, &["a"])).expect("fresh");
            assert!(!m.end(), "page {p} is not the last");
            assert!(m.can_autofill());
        }
        let t = m.begin_load().expect("page 3 exists");
        assert_eq!(t.page, 3);
        m.loaded(t, page(3, 61, &["a"])).expect("fresh");
        assert!(m.end(), "3*30 >= 61: last page reached");
        assert!(!m.can_autofill());
        assert!(
            m.begin_load().is_none(),
            "count says nothing exists past the last page"
        );
    }

    #[test]
    fn zero_count_ends_after_first_page() {
        let mut m = SpaceModel::new();
        let t = m.begin_load().expect("first page always loads");
        let fresh = m.loaded(t, page(1, 0, &[])).expect("fresh");
        assert!(fresh.is_empty());
        assert!(m.end(), "count 0: nothing to load");
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn exact_multiple_count_ends_on_last_page() {
        // count=60, ps=30: page 2 is the last (2*30 >= 60).
        let mut m = SpaceModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(1, 60, &["a"])).expect("fresh");
        assert!(!m.end());
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(2, 60, &["b"])).expect("fresh");
        assert!(m.end());
    }

    #[test]
    fn clamped_echo_ends_and_retry_reclamps() {
        let mut m = SpaceModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(1, 61, &["a"])).expect("fresh");
        // Request page 3; the server clamps back to page 2 (2*30 < 61, so
        // the count alone would not end here): the clamp does.
        let t = m.begin_load().expect("idle");
        assert_eq!(t.page, 2);
        let fresh = m.loaded(t, page(1, 61, &["a", "b"])).expect("fresh");
        assert_eq!(fresh.len(), 1);
        assert!(m.end());
        assert!(!m.can_autofill());
        // The clamped page number is retried, not skipped.
        let t = m.begin_load().expect("begin allowed after end");
        assert_eq!(t.page, 2, "clamped page number is retried");
    }

    #[test]
    fn three_duplicate_batches_end() {
        let mut m = SpaceModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(1, u32::MAX as u64, &["a"]))
            .expect("fresh");
        for i in 2..=3 {
            let t = m.begin_load().expect("idle");
            m.loaded(t, page(i, u32::MAX as u64, &["a"]))
                .expect("fresh");
            assert!(m.can_autofill(), "chain continues before three empties");
        }
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(4, u32::MAX as u64, &["a"]))
            .expect("fresh");
        assert!(m.end(), "third duplicate batch ends");
    }

    #[test]
    fn failed_allows_retry_of_same_page() {
        let mut m = SpaceModel::new();
        let t = m.begin_load().expect("idle");
        assert!(m.failed(t));
        let t = m.begin_load().expect("idle after failure");
        assert_eq!(t.page, 1, "failed page is retried");
        m.loaded(t, page(1, 30, &["a"])).expect("fresh");
    }

    #[test]
    fn restart_discards_in_flight_seen_and_count() {
        let mut m = SpaceModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(1, 30, &["a"])).expect("fresh");
        // count=30 ends the list; restart must forget that.
        assert!(m.begin_load().is_none());
        let stale = m.begin_load();
        assert!(stale.is_none());
        m.restart();
        assert!(!m.end());
        let t = m.begin_load().expect("idle after restart");
        assert_eq!(t.page, 1);
        let again = m.loaded(t, page(1, 90, &["a"])).expect("fresh");
        assert_eq!(again.len(), 1, "seen was cleared by restart");
    }

    #[test]
    fn restart_drops_stale_in_flight_answer() {
        // Order change mid-flight: the late answer of the old order must
        // not land in the new result list.
        let mut m = SpaceModel::new();
        let t = m.begin_load().expect("idle");
        m.loaded(t, page(1, 90, &["a"])).expect("fresh");
        let stale = m.begin_load().expect("idle");
        m.restart();
        assert!(
            m.loaded(stale, page(2, 90, &["z"])).is_none(),
            "stale dropped"
        );
        assert!(!m.failed(stale));
    }

    #[test]
    fn autofill_blocked_while_loading() {
        let mut m = SpaceModel::new();
        let t = m.begin_load().expect("idle");
        assert!(!m.can_autofill());
        m.loaded(t, page(1, 90, &["a"])).expect("fresh");
        assert!(m.can_autofill());
    }

    #[test]
    fn into_feed_item_carries_page_owner() {
        let feed = item("BV1x").into_feed_item("UP名", 42);
        assert_eq!(feed.owner_name, "UP名");
        assert_eq!(feed.owner_mid, 42);
        assert_eq!(feed.cid, 0);
    }

    #[test]
    fn space_banner_reveal_threshold_and_hysteresis() {
        for value in [0.0, 10.0, SPACE_BANNER_COLLAPSE_AT] {
            assert_eq!(space_banner_reveal(true, value, 1000.0, 400.0, 140.0), None);
        }
        assert_eq!(
            space_banner_reveal(true, 65.0, 1000.0, 400.0, 140.0),
            Some(false)
        );
        for value in [0.1, 20.0, SPACE_BANNER_COLLAPSE_AT, 65.0] {
            assert_eq!(
                space_banner_reveal(false, value, 1000.0, 400.0, 140.0),
                None
            );
        }
        for value in [0.0, -1.0] {
            assert_eq!(
                space_banner_reveal(false, value, 1000.0, 400.0, 140.0),
                Some(true)
            );
        }
    }

    #[test]
    fn space_banner_reveal_short_list_guard_uses_only_banner_height() {
        for banner_height in [96.0, 140.0, 360.0] {
            let boundary = 400.0 + banner_height + SPACE_BANNER_COLLAPSE_AT;
            for upper in [400.0, boundary - 1.0, boundary] {
                assert_eq!(
                    space_banner_reveal(true, 65.0, upper, 400.0, banner_height),
                    None,
                    "short list must not collapse and bounce"
                );
            }
            // A medium list collapses even if the full profile is taller
            // than its remaining travel. Focus is deliberately not an input.
            assert_eq!(
                space_banner_reveal(true, 65.0, boundary + 1.0, 400.0, banner_height),
                Some(false)
            );
            assert_eq!(
                space_banner_reveal(
                    false,
                    65.0,
                    boundary + 1.0,
                    400.0 + banner_height,
                    banner_height
                ),
                None,
                "the expanded viewport retains enough travel after collapse"
            );
        }
    }

    fn folder(id: i64, attr: i64) -> bili_api::FavFolder {
        bili_api::FavFolder {
            id,
            title: format!("收藏夹 {id}"),
            intro: String::new(),
            cover: String::new(),
            media_count: 12,
            attr,
            mtime: 0,
        }
    }

    fn folders(count: i64, ids: &[i64]) -> FavFolderPage {
        FavFolderPage {
            count,
            folders: ids.iter().map(|&id| folder(id, 2)).collect(),
        }
    }

    #[test]
    fn space_fav_model_deduplicates_retries_and_stops_at_exact_boundary() {
        let mut model = SpaceFavModel::new();
        let count = i64::from(bili_api::PREVIEW_PS) * 2;
        let first = model.begin_load().expect("first page");
        assert!(model.begin_load().is_none());
        assert!(model.failed(first));
        let retry = model.begin_load().expect("retry");
        assert_eq!(retry, first);
        let fresh = model
            .loaded(retry, folders(count, &[1, 1, 2]))
            .expect("current");
        assert_eq!(fresh.len(), 2);
        assert!(model.can_autofill());
        let next = model.begin_load().expect("second page");
        assert_eq!(next.page, 2);
        let fresh = model
            .loaded(next, folders(count, &[2, 3]))
            .expect("current");
        assert_eq!(fresh, [folder(3, 2)]);
        assert!(model.end());
        assert!(!model.can_autofill());
        assert!(model.begin_load().is_none());
    }

    #[test]
    fn space_fav_model_stops_on_empty_page_or_three_duplicate_batches() {
        let mut model = SpaceFavModel::new();
        let first = model.begin_load().expect("first page");
        model.loaded(first, folders(200, &[])).expect("current");
        assert!(model.end());

        model.restart();
        for pn in 1..=4 {
            let ticket = model.begin_load().expect("next page");
            let fresh = model.loaded(ticket, folders(200, &[1])).expect("current");
            assert_eq!(fresh.is_empty(), pn != 1);
            assert_eq!(model.end(), pn == 4);
        }
        assert!(model.begin_load().is_none());
    }

    // One test: GTK may only be initialised from one thread per process.
    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux space_widget_checks -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn space_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();
        install_css();

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());

        // 1. SpaceHeader: full vs minimal card, narrow switch, sign expand/collapse.
        let hdr = SpaceHeader::new(42, "测试UP");
        let full = bili_api::SpaceCard {
            mid: 42,
            name: "测试UP".to_owned(),
            face: String::new(),
            banner: String::new(),
            sign: "第一行简介\n第二行简介\n第三行简介超出限制需要展开按钮".to_owned(),
            level: 5,
            is_senior_member: false,
            official: Some(bili_api::OfficialInfo {
                kind: bili_api::OfficialKind::Personal,
                text: "2025百大UP主".to_owned(),
            }),
            vip_label: Some("年度大会员".to_owned()),
            follower: 1000,
            archive_count: 312,
            like_num: 5000,
        };
        hdr.set_card(&full, &cache);
        let (root, lv, vip, official_row, sign_label, expand_btn, banner) = hdr.test_parts();
        assert!(lv.is_visible());
        assert_eq!(lv.tooltip_text().as_deref(), Some("Lv5"));
        let (avatar_badge, inline_badge) = hdr.test_official_badges();
        assert!(avatar_badge.is_visible());
        assert!(inline_badge.is_visible());
        assert!(vip.is_visible());
        assert!(official_row.is_visible());
        assert!(expand_btn.is_visible());
        assert_eq!(sign_label.lines(), 2);
        hdr.toggle_sign_expand();
        assert_eq!(sign_label.lines(), 0);
        assert_eq!(expand_btn.label().as_deref(), Some("收起"));
        hdr.toggle_sign_expand();
        assert_eq!(sign_label.lines(), 2);
        assert_eq!(expand_btn.label().as_deref(), Some("展开"));

        let (wide_box, narrow_box) = hdr.action_containers();
        let (body_row, info_box, right_col, stats_box) = hdr.test_layout();
        assert_children(body_row, &[info_box.upcast_ref(), right_col.upcast_ref()]);
        assert_children(right_col, &[wide_box.upcast_ref(), stats_box.upcast_ref()]);
        assert_eq!(body_row.orientation(), gtk4::Orientation::Horizontal);
        assert_eq!(body_row.spacing(), 24);
        assert_eq!(body_row.margin_top(), 12);
        assert_eq!(right_col.orientation(), gtk4::Orientation::Vertical);
        assert_eq!(right_col.spacing(), 12);
        assert_eq!(right_col.halign(), gtk4::Align::End);
        assert_eq!(right_col.valign(), gtk4::Align::Start);
        assert_eq!(wide_box.halign(), gtk4::Align::End);
        assert_eq!(wide_box.valign(), gtk4::Align::Center);
        assert_eq!(stats_box.spacing(), 16);
        assert_eq!(stats_box.halign(), gtk4::Align::End);
        assert_eq!(stats_box.valign(), gtk4::Align::Start);
        let mut stats_children = Vec::new();
        let mut child = stats_box.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            stats_children.push(widget);
        }
        assert_eq!(stats_children.len(), 5);
        for &idx in &[0usize, 2, 4] {
            assert!(stats_children[idx].is::<gtk4::Box>());
        }
        for &idx in &[1usize, 3] {
            let sep = stats_children[idx]
                .downcast_ref::<gtk4::Separator>()
                .expect("vertical stat divider");
            assert_eq!(sep.orientation(), gtk4::Orientation::Vertical);
            assert_eq!(sep.valign(), gtk4::Align::Center);
            assert!(sep.has_css_class(theme::SPACE_STAT_SEP));
            assert_eq!(sep.measure(gtk4::Orientation::Horizontal, -1).0, 1);
            assert_eq!(sep.measure(gtk4::Orientation::Vertical, -1).0, 20);
        }
        assert_eq!(wide_box.spacing(), 8);
        assert_eq!(narrow_box.spacing(), 8);
        let follow_btn = hdr.follow_button();
        let whisper_btn = hdr.whisper_button();
        assert!(!follow_btn.has_css_class("pill"));
        assert!(!whisper_btn.has_css_class("pill"));
        assert_eq!(
            whisper_btn.icon_name().as_deref(),
            Some(crate::icons::MESSAGES)
        );
        assert_eq!(whisper_btn.tooltip_text().as_deref(), Some("发私信"));
        assert!(whisper_btn.label().is_none());
        assert!(whisper_btn.child().expect("icon child").is::<gtk4::Image>());
        assert!(gtk4::test_accessible_has_property(
            whisper_btn,
            gtk4::AccessibleProperty::Label,
        ));
        assert_children(
            wide_box,
            &[whisper_btn.upcast_ref(), follow_btn.upcast_ref()],
        );
        assert!(!hdr.whisper_button().is_visible());

        // Measure GTK's outer CSS boxes with the installed application theme.
        hdr.set_action_visibility(true, true);
        let whisper_width = whisper_btn.measure(gtk4::Orientation::Horizontal, -1).0;
        let whisper_height = whisper_btn.measure(gtk4::Orientation::Vertical, -1).0;
        assert_eq!((whisper_width, whisper_height), (36, 36));
        let mut measured_widths = Vec::new();
        for (attribute, label) in [(0, "关注"), (2, "已关注"), (6, "互相关注")] {
            let binding = FollowButton::attach_with_icons(
                follow_btn.clone(),
                hdr.follow_content().clone(),
                client.clone(),
                42,
                Rc::new(|_| {}),
                Some(attribute),
            );
            assert_eq!(hdr.follow_content().label(), label);
            let (min_width, width, _, _) = follow_btn.measure(gtk4::Orientation::Horizontal, -1);
            let (min_height, height, _, _) = follow_btn.measure(gtk4::Orientation::Vertical, -1);
            assert_eq!((min_height, height), (36, 36), "{label}");
            assert_eq!(height, whisper_height);
            // 52px content minimum plus two 18px paddings (88px outer floor).
            // Longer labels grow naturally with the same compact paddings.
            let content_width = hdr
                .follow_content()
                .measure(gtk4::Orientation::Horizontal, -1)
                .1;
            assert_eq!(width, content_width.max(52) + 36, "{label}");
            assert_eq!(min_width, width);
            measured_widths.push((label, width));
            eprintln!(
                "space button geometry: {label}={width}x{height}, whisper={whisper_width}x{whisper_height}"
            );
            drop(binding);
        }
        let follow_w = measured_widths[0].1;
        let mutual_w = measured_widths[2].1;
        assert!(
            follow_w <= 100 && follow_w < mutual_w,
            "expected compact follow pill width (got {measured_widths:?})"
        );
        hdr.set_action_visibility(true, false);
        assert_eq!(
            hdr.whisper_button().parent().as_ref(),
            Some(wide_box.upcast_ref())
        );
        assert_eq!(
            hdr.follow_button().parent().as_ref(),
            Some(wide_box.upcast_ref())
        );
        hdr.set_narrow(true);
        assert_children(
            narrow_box,
            &[whisper_btn.upcast_ref(), follow_btn.upcast_ref()],
        );
        assert!(!wide_box.is_visible());
        assert!(narrow_box.is_visible());
        assert_eq!(narrow_box.height_request(), 36);
        assert_eq!(narrow_box.margin_top(), 8);
        assert_eq!(right_col.halign(), gtk4::Align::Start);
        assert_eq!(stats_box.halign(), gtk4::Align::Start);
        assert_eq!(body_row.orientation(), gtk4::Orientation::Vertical);
        assert!(root.has_css_class(theme::SPACE_HEADER_NARROW));
        let (base_min_h, base_nat_h, _, _) = banner.measure(gtk4::Orientation::Vertical, -1);
        assert_eq!((base_min_h, base_nat_h), (96, 360));
        assert_eq!(
            hdr.whisper_button().parent().as_ref(),
            Some(narrow_box.upcast_ref())
        );
        assert_eq!(
            hdr.follow_button().parent().as_ref(),
            Some(narrow_box.upcast_ref())
        );
        hdr.set_narrow(false);
        assert_children(
            wide_box,
            &[whisper_btn.upcast_ref(), follow_btn.upcast_ref()],
        );
        assert_eq!(right_col.halign(), gtk4::Align::End);
        assert_eq!(stats_box.halign(), gtk4::Align::End);
        assert!(wide_box.is_visible());
        assert!(!narrow_box.is_visible());
        assert!(!root.has_css_class(theme::SPACE_HEADER_NARROW));
        let (base_min_h, base_nat_h, _, _) = banner.measure(gtk4::Orientation::Vertical, -1);
        assert_eq!((base_min_h, base_nat_h), (96, 360));
        assert_eq!(
            hdr.whisper_button().parent().as_ref(),
            Some(wide_box.upcast_ref())
        );
        assert_eq!(
            hdr.follow_button().parent().as_ref(),
            Some(wide_box.upcast_ref())
        );

        for narrow in [false, true] {
            hdr.set_narrow(narrow);
            for (show_follow, show_whisper) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                hdr.set_action_visibility(show_follow, show_whisper);
                assert_eq!(follow_btn.get_visible(), show_follow);
                assert_eq!(whisper_btn.get_visible(), show_whisper);
                assert_eq!(
                    wide_box.get_visible(),
                    !narrow && (show_follow || show_whisper)
                );
                assert_eq!(narrow_box.get_visible(), narrow);
            }
        }
        hdr.set_narrow(false);
        assert!(wide_box.is_visible());

        let minimal = bili_api::SpaceCard {
            mid: 42,
            name: "普通用户".to_owned(),
            face: String::new(),
            banner: String::new(),
            sign: String::new(),
            level: 0,
            is_senior_member: false,
            official: None,
            vip_label: None,
            follower: 0,
            archive_count: 0,
            like_num: 0,
        };
        hdr.set_card(&minimal, &cache);
        assert!(!lv.is_visible());
        assert!(!avatar_badge.is_visible());
        assert!(!inline_badge.is_visible());
        assert!(!vip.is_visible());
        assert!(!official_row.is_visible());
        assert!(!expand_btn.is_visible());

        for (width, height) in [(400, 96), (896, 140), (1792, 280), (3000, 360)] {
            let (min_h, nat_h, _, _) = banner.measure(gtk4::Orientation::Vertical, width);
            assert_eq!((min_h, nat_h), (96, height));
        }
        assert_eq!(banner.request_mode(), gtk4::SizeRequestMode::HeightForWidth);
        root.set_valign(gtk4::Align::Start);
        let header_win = gtk4::Window::builder()
            .default_width(1400)
            .default_height(500)
            .child(root)
            .build();
        header_win.present();
        crate::pages::settings::tests::settle(400);
        assert!(
            banner.height() >= 190,
            "expected proportional banner height at 1400px width, got {}",
            banner.height()
        );
        let check_avatar = || {
            let avatar = hdr.test_avatar_ring().compute_bounds(root).unwrap();
            let cover = banner.compute_bounds(root).unwrap();
            assert!((avatar.y() - (cover.y() + cover.height() - 36.0)).abs() <= 1.0);
            assert!((avatar.x() - cover.x() - 20.0).abs() <= 1.0);
        };
        check_avatar();
        let fitting_sign = bili_api::SpaceCard {
            sign: "这是用于检查简介真实换行的文本，不应根据字符数量显示展开按钮。".repeat(3),
            ..full.clone()
        };
        hdr.set_card(&fitting_sign, &cache);
        crate::pages::settings::tests::settle(300);
        assert!(
            !expand_btn.is_visible(),
            "wide bio longer than 62 characters fits in two lines"
        );
        header_win.set_default_size(520, 500);
        crate::pages::settings::tests::settle(400);
        assert!(
            banner.height() <= 105,
            "expected compact banner height at 520px width, got {}",
            banner.height()
        );
        assert!(expand_btn.is_visible(), "narrow bio overflows two lines");
        assert!(sign_label.label().ends_with('…'));
        assert!(!sign_label.label().ends_with("……"));
        assert!(sign_label.layout().line_count() <= 2);
        hdr.toggle_sign_expand();
        assert_eq!(sign_label.label(), fitting_sign.sign);
        header_win.set_default_size(1400, 500);
        crate::pages::settings::tests::settle(400);
        assert!(!expand_btn.is_visible());
        assert_eq!(sign_label.label(), fitting_sign.sign);
        assert_eq!(sign_label.lines(), 2, "widening auto-collapses the bio");

        // Multi-line newline-separated UP bio: 2 lines fit completely with no
        // expand button; 3+ lines genuinely collapse to 2 total lines with "…"
        // instead of rendering all lines alongside a useless expand button.
        let two_line_sign = bili_api::SpaceCard {
            sign: "商务合作：test@example.com\n每晚8点直播".to_owned(),
            ..full.clone()
        };
        hdr.set_card(&two_line_sign, &cache);
        crate::pages::settings::tests::settle(200);
        assert!(!expand_btn.is_visible());
        assert_eq!(sign_label.label(), two_line_sign.sign);

        let three_line_sign = bili_api::SpaceCard {
            sign: "商务合作：test@example.com\n粉丝群：123456\n每晚8点直播".to_owned(),
            ..full.clone()
        };
        hdr.set_card(&three_line_sign, &cache);
        crate::pages::settings::tests::settle(200);
        assert!(expand_btn.is_visible());
        assert_eq!(sign_label.layout().line_count(), 2);
        assert!(sign_label.label().ends_with('…'));
        assert!(!sign_label.label().contains("每晚8点直播"));
        hdr.toggle_sign_expand();
        crate::pages::settings::tests::settle(100);
        assert_eq!(sign_label.label(), three_line_sign.sign);
        assert_eq!(sign_label.layout().line_count(), 3);
        hdr.toggle_sign_expand();
        crate::pages::settings::tests::settle(100);
        assert_eq!(sign_label.layout().line_count(), 2);
        assert!(!sign_label.label().contains("每晚8点直播"));

        let blank_second_line_sign = bili_api::SpaceCard {
            sign: "第一行简介\n\n第三行简介".to_owned(),
            ..full.clone()
        };
        hdr.set_card(&blank_second_line_sign, &cache);
        crate::pages::settings::tests::settle(200);
        assert!(expand_btn.is_visible());
        assert_eq!(sign_label.label(), "第一行简介…");

        hdr.set_card(&fitting_sign, &cache);
        crate::pages::settings::tests::settle(200);
        check_avatar();
        let header_paints = Rc::new(Cell::new(0));
        let counter = Rc::clone(&header_paints);
        let clock = header_win.frame_clock().unwrap();
        let paint_id = clock.connect_after_paint(move |_| counter.set(counter.get() + 1));
        crate::pages::settings::tests::settle(500);
        clock.disconnect(paint_id);
        assert_eq!(header_paints.get(), 0, "settled bio must emit zero paints");

        let banner_slot = hdr.test_banner_slot();
        let expanded_height = hdr.banner_height();
        let overlay = hdr.test_avatar_ring().parent().unwrap();

        // Mid-collapse rounded-corner check: all four corners must stay clipped
        // to the same 14px radius while sliding up, and spacing must interpolate
        // smoothly instead of snapping on frame 0.
        let solid = gtk4::gdk::MemoryTexture::new(
            64,
            16,
            gtk4::gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(vec![0xff; 64 * 16 * 4]),
            64 * 4,
        );
        banner.set_texture(Some(solid.upcast_ref()));
        hdr.test_set_banner_progress(0.5);
        crate::pages::settings::tests::settle(120);
        assert_eq!(body_row.margin_top(), 6);
        let slot_w = banner_slot.width();
        let slot_h = banner_slot.height();
        assert!(slot_w > 100 && slot_h > 40);
        if let Some(renderer) = header_win.renderer() {
            let snapshot = gtk4::Snapshot::new();
            banner_slot.snapshot_for_test(&snapshot);
            let node = snapshot.to_node().expect("mid-collapse banner node");
            let rendered = renderer.render_texture(
                &node,
                Some(&gtk4::graphene::Rect::new(
                    0.0,
                    0.0,
                    slot_w as f32,
                    slot_h as f32,
                )),
            );
            let mut pixels = vec![0u8; (slot_w * slot_h * 4) as usize];
            rendered.download(&mut pixels, (slot_w * 4) as usize);
            let alpha_at = |x: i32, y: i32| pixels[((y * slot_w + x) * 4 + 3) as usize];
            assert_eq!(alpha_at(0, 0), 0, "top-left corner must stay rounded");
            assert_eq!(
                alpha_at(slot_w - 1, 0),
                0,
                "top-right corner must stay rounded"
            );
            assert_eq!(
                alpha_at(0, slot_h - 1),
                0,
                "bottom-left corner must stay rounded"
            );
            assert_eq!(
                alpha_at(slot_w - 1, slot_h - 1),
                0,
                "bottom-right corner must stay rounded"
            );
            assert_eq!(alpha_at(24, 24), 255, "banner interior must stay opaque");
        }
        hdr.test_set_banner_progress(1.0);
        banner.set_texture(None);
        crate::pages::settings::tests::settle(120);

        for narrow in [false, true] {
            hdr.set_narrow(narrow);
            header_win.set_default_size(if narrow { 520 } else { 1400 }, 500);
            crate::pages::settings::tests::settle(120);
            hdr.set_banner_revealed(false);
            crate::pages::settings::tests::settle(600);
            assert!(!hdr.banner_revealed());
            assert_eq!(hdr.test_banner_progress(), 0.0);
            assert_eq!(banner_slot.height(), 0);
            assert!(hdr.banner_height() >= 96.0);
            let avatar = hdr.test_avatar_ring().compute_bounds(&overlay).unwrap();
            assert_eq!(avatar.y(), 0.0);
            assert_eq!((avatar.width(), avatar.height()), (80.0, 80.0));
            assert_eq!(avatar.x(), if narrow { 12.0 } else { 20.0 });
            assert!(avatar.y() + avatar.height() <= overlay.height() as f32);
            for widget in [
                info_box.upcast_ref::<gtk4::Widget>(),
                stats_box.upcast_ref(),
                official_row.upcast_ref(),
                sign_label.upcast_ref(),
                lv.upcast_ref(),
                vip.upcast_ref(),
                follow_btn.upcast_ref(),
                whisper_btn.upcast_ref(),
            ] {
                assert!(widget.is_mapped(), "profile widget stays mapped");
            }
            let body = body_row.compute_bounds(&overlay).unwrap();
            if narrow {
                assert!(body.y() >= avatar.y() + avatar.height());
                assert_eq!(
                    (narrow_box.height_request(), narrow_box.margin_top()),
                    (80, 0)
                );
            } else {
                assert_eq!(body.y(), 0.0);
                assert!(body.height() >= 80.0);
                assert_eq!(body_row.margin_top(), 0);
            }
            header_paints.set(0);
            let counter = Rc::clone(&header_paints);
            let paint_id = clock.connect_after_paint(move |_| counter.set(counter.get() + 1));
            // Repeated scroll decisions must also remain idle when settled.
            hdr.set_banner_revealed(false);
            crate::pages::settings::tests::settle(500);
            clock.disconnect(paint_id);
            assert_eq!(
                header_paints.get(),
                0,
                "settled collapsed banner must emit zero paints"
            );
        }
        // Switching layout while already collapsed preserves avatar clearance.
        hdr.set_narrow(false);
        hdr.set_card(&minimal, &cache);
        hdr.set_action_visibility(false, false);
        crate::pages::settings::tests::settle(300);
        let avatar = hdr.test_avatar_ring().compute_bounds(&overlay).unwrap();
        assert!(avatar.y() + avatar.height() <= overlay.height() as f32);
        assert!(
            body_row.height() >= 80,
            "own space must contain the overlay avatar"
        );
        hdr.set_narrow(true);
        crate::pages::settings::tests::settle(300);
        let body = body_row.compute_bounds(&overlay).unwrap();
        assert!(body.y() >= 80.0, "narrow own space must clear the avatar");
        hdr.set_banner_revealed(true);
        crate::pages::settings::tests::settle(600);
        assert_eq!(hdr.test_banner_progress(), 1.0);
        assert_eq!(
            (narrow_box.height_request(), narrow_box.margin_top()),
            (36, 8)
        );
        assert_eq!(body_row.height_request(), -1);
        assert_eq!(body_row.margin_top(), 12);
        hdr.set_narrow(false);
        header_win.set_default_size(1400, 500);
        crate::pages::settings::tests::settle(400);
        assert_eq!(hdr.banner_height(), expanded_height);
        check_avatar();

        // Mid-flight reversal settles cleanly at expanded with zero idle paints.
        hdr.set_banner_revealed(false);
        crate::pages::settings::tests::settle(80);
        hdr.set_banner_revealed(true);
        crate::pages::settings::tests::settle(650);
        assert!(hdr.banner_revealed());
        assert_eq!(hdr.test_banner_progress(), 1.0);
        check_avatar();
        header_paints.set(0);
        let counter = Rc::clone(&header_paints);
        let paint_id = clock.connect_after_paint(move |_| counter.set(counter.get() + 1));
        crate::pages::settings::tests::settle(400);
        clock.disconnect(paint_id);
        assert_eq!(
            header_paints.get(),
            0,
            "mid-flight reversal must settle idle"
        );
        header_win.set_child(None::<&gtk4::Widget>);
        header_win.destroy();
        drop(header_win);
        crate::pages::settings::tests::settle(50);

        // 2. SpacePage: upload GridView is a direct child of ScrolledWindow,
        //    banner revealer & stuck bar toggle cleanly.
        let layout = Rc::new(LayoutStore::new(
            std::env::temp_dir().join("bilinux-space-widget-test.json"),
            crate::layout_config::LayoutConfig::default(),
        ));
        let dyn_store = DynStateStore::new();
        let pgc_follow = PgcFollowStore::new();
        pgc_follow.reset_identity(true, 42);
        let page = SpacePage::new_offline(
            client.clone(),
            cache.clone(),
            adw::ToastOverlay::new(),
            &layout,
            dyn_store.clone(),
            Rc::clone(&pgc_follow),
            42,
            42,
            "测试UP",
        );
        let uploads = page.model.borrow_mut().begin_load().unwrap();
        let articles = page.articles_model.borrow_mut().begin_load().unwrap();
        page.refresh();
        assert!(!page.model.borrow_mut().failed(uploads));
        assert!(page.articles_model.borrow_mut().failed(articles));
        // Only six chips have a count slot. The dynamics chip is just a label.
        let strip = page.chip_arc.parent().expect("chip strip");
        let mut next = strip.first_child();
        for chip in [
            &page.chip_arc,
            &page.chip_dyn,
            &page.chip_seasons,
            &page.chip_articles,
            &page.chip_fav,
            &page.chip_bangumi,
            &page.chip_cinema,
        ] {
            assert_eq!(next.as_ref(), Some(chip.upcast_ref()));
            next = chip.next_sibling();
        }
        assert!(next.is_none());
        assert_eq!(page.chip_dyn.label().as_deref(), Some("动态"));
        assert!(page.chip_dyn.child().expect("label").is::<gtk4::Label>());

        let nav = SpaceNavNum {
            video: 300,
            season_num: 20,
            channel_master: 6,
            channel_guest: 4,
            article: 5,
            favourite_master: 3,
            favourite_guest: 2,
            bangumi: 7,
            cinema: 8,
        };
        page.on_card_loaded(full.clone());
        assert_eq!(page.arc_count.label.text(), "312");
        page.on_navnum_loaded(nav.clone());
        for (chip, expected) in [
            (&page.arc_count, "300"),
            (&page.seasons_count, "26"),
            (&page.articles_count, "5"),
            (&page.fav_count, "3"),
            (&page.bangumi_count, "7"),
            (&page.cinema_count, "8"),
        ] {
            assert!(chip.label.is_visible());
            assert_eq!(chip.label.text(), expected);
        }
        page.on_card_loaded(full.clone());
        assert_eq!(page.arc_count.label.text(), "300");
        let arc = page.model.borrow_mut().begin_load().expect("uploads");
        page.on_loaded(arc, self::page(1, 301, &["BV1x"]));
        page.on_navnum_loaded(nav.clone());
        page.on_card_loaded(full);
        assert_eq!(page.arc_count.label.text(), "301");

        let parent = page.grid.parent().expect("grid parent");
        assert!(
            parent.is::<gtk4::ScrolledWindow>(),
            "upload GridView must be a direct child of ScrolledWindow for virtualization"
        );
        let dyn_parent = page.dyn_grid.view.parent().expect("dyn masonry parent");
        assert!(
            dyn_parent.is::<adw::ClampScrollable>(),
            "space dynamics masonry must mount directly inside ClampScrollable"
        );
        layout.set_dynamics_columns(3).expect("set dyn columns");
        assert_eq!(page.dyn_grid.max_columns(), 3);
        layout.set_dynamics_columns(1).expect("reset dyn columns");
        assert_eq!(page.dyn_grid.max_columns(), 1);
        assert!(page.header.banner_revealed());
        page.set_banner_revealed(false);
        assert!(!page.header.banner_revealed());
        assert!(page.mode_bar.has_css_class(theme::SPACE_BAR_STUCK));
        page.set_banner_revealed(true);
        assert!(!page.mode_bar.has_css_class(theme::SPACE_BAR_STUCK));
        let page_box = page
            .header
            .widget()
            .parent()
            .unwrap()
            .downcast::<gtk4::Box>()
            .unwrap();
        assert_children(
            &page_box,
            &[
                page.header.widget().upcast_ref(),
                page.mode_bar.upcast_ref(),
                page.stack.upcast_ref(),
            ],
        );
        for (mode, adj) in [
            (SpaceMode::Arc, &page.vadj),
            (SpaceMode::Dynamics, &page.dvadj),
            (SpaceMode::Seasons, &page.svadj),
            (SpaceMode::Articles, &page.avadj),
            (SpaceMode::Fav, &page.fvadj),
            (SpaceMode::PgcBangumi, &page.bvadj),
            (SpaceMode::PgcCinema, &page.cvadj),
        ] {
            page.mode.set(mode);
            page.set_banner_revealed(true);
            adj.configure(0.0, 0.0, 2000.0, 10.0, 100.0, 400.0);
            adj.set_value(SPACE_BANNER_COLLAPSE_AT);
            assert!(
                page.header.banner_revealed(),
                "{mode:?}: threshold is exclusive"
            );
            adj.set_value(SPACE_BANNER_COLLAPSE_AT + 1.0);
            assert!(
                !page.header.banner_revealed(),
                "{mode:?}: scroll collapses banner"
            );
            adj.set_value(20.0);
            assert!(!page.header.banner_revealed(), "{mode:?}: hysteresis");
            adj.set_value(0.0);
            assert!(
                page.header.banner_revealed(),
                "{mode:?}: scroll top restores banner"
            );
            adj.set_value(65.0);
            page.set_banner_revealed(true);
            page.sync_header_for_tab(adj);
            assert!(
                !page.header.banner_revealed(),
                "{mode:?}: tab sync collapses banner"
            );
            adj.set_value(0.0);
            page.set_banner_revealed(false);
            page.sync_header_for_tab(adj);
            assert!(
                page.header.banner_revealed(),
                "{mode:?}: tab sync restores banner"
            );
        }
        page.mode.set(SpaceMode::Arc);
        for show in [
            SpacePage::show_status_loading,
            SpacePage::show_status_empty,
            SpacePage::show_status_empty_dyn,
            SpacePage::show_status_empty_seasons,
            SpacePage::show_status_empty_articles,
            SpacePage::show_status_empty_fav,
        ] {
            page.set_banner_revealed(false);
            show(&page);
            assert!(page.header.banner_revealed());
        }
        page.set_banner_revealed(false);
        page.show_status_failed("测试错误");
        assert!(page.header.banner_revealed());
        for channel in [PgcChannel::Bangumi, PgcChannel::Cinema] {
            page.set_banner_revealed(false);
            page.show_status_empty_pgc(channel);
            assert!(page.header.banner_revealed());
            page.set_banner_revealed(false);
            page.show_status_private_pgc(channel);
            assert!(page.header.banner_revealed());
        }
        page.set_banner_revealed(false);
        page.on_order_changed();
        assert!(page.header.banner_revealed());
        page.set_banner_revealed(false);
        page.mode.set(SpaceMode::Articles);
        page.on_article_order_changed();
        assert!(page.header.banner_revealed());
        page.mode.set(SpaceMode::Arc);

        let seasons_parent = page.seasons_grid.parent().expect("seasons grid parent");
        assert!(
            seasons_parent.is::<gtk4::ScrolledWindow>(),
            "seasons GridView must be a direct child of ScrolledWindow for virtualization"
        );
        assert!(page.order.is_visible());
        assert!(!page.article_order.is_visible());
        page.chip_seasons.set_active(true);
        assert_eq!(page.mode.get(), SpaceMode::Seasons);
        assert!(!page.order.is_visible());
        assert!(!page.article_order.is_visible());

        let articles_parent = page.articles_grid.parent().expect("articles grid parent");
        assert!(
            articles_parent.is::<gtk4::ScrolledWindow>(),
            "articles GridView must be a direct child of ScrolledWindow for virtualization"
        );
        page.order.set_selected(2);
        page.chip_articles.set_active(true);
        assert_eq!(page.mode.get(), SpaceMode::Articles);
        assert!(!page.order.is_visible());
        assert!(page.article_order.is_visible());
        page.article_order.set_selected(1);

        let result_card = crate::widgets::search_result_card::SearchResultCard::new();
        let article_obj = SpaceArticleObject::new(SpaceArticleItem {
            cv: 42,
            title: "专栏标题".to_owned(),
            category: "日常".to_owned(),
            cover: String::new(),
            view: 1200,
            reply: 34,
            like: 56,
            favorite: 78,
            pubdate: 1_795_000_000,
        });
        result_card.bind_space_article(&article_obj, &page.cache);
        result_card.unbind();

        page.chip_arc.set_active(true);
        assert_eq!(page.mode.get(), SpaceMode::Arc);
        assert!(page.order.is_visible());
        assert!(!page.article_order.is_visible());
        assert_eq!(page.order.selected(), 2);
        assert_eq!(page.article_order.selected(), 1);

        assert!(
            page.fav_grid
                .parent()
                .expect("fav grid parent")
                .is::<gtk4::ScrolledWindow>()
        );
        page.chip_fav.set_active(true);
        assert_eq!(page.mode.get(), SpaceMode::Fav);
        assert!(!page.order.is_visible());
        assert!(!page.article_order.is_visible());
        let first = page.fav_model.borrow_mut().begin_load().expect("folders");
        page.on_fav_loaded(first, folders(0, &[]));
        assert_eq!(page.status.title(), "暂无收藏夹");
        assert_eq!(page.fav_count.label.text(), "0");

        page.fav_model.borrow_mut().restart();
        let first = page.fav_model.borrow_mut().begin_load().expect("folders");
        page.on_fav_loaded(
            first,
            FavFolderPage {
                count: 2,
                folders: vec![folder(101, 1), folder(102, 2)],
            },
        );
        assert_eq!(page.fav_items.n_items(), 2);
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("fav_grid"));
        assert!(!page.status_spinner.is_spinning());
        assert!(page.fav_grid.is_single_click_activate());
        let fav_click = Rc::new(RefCell::new(None));
        let sink = Rc::clone(&fav_click);
        page.connect_open_fav(Rc::new(move |id, title| {
            *sink.borrow_mut() = Some((id, title));
        }));
        page.fav_grid.emit_by_name::<()>("activate", &[&0u32]);
        assert_eq!(*fav_click.borrow(), Some((101, "收藏夹 101".to_owned())));
        page.set_busy(true);
        assert!(!page.fav_grid.is_sensitive());
        page.set_busy(false);
        assert!(page.fav_grid.is_sensitive());

        // PGC Bangumi / Cinema tabs: virtualized direct children, narrow bar,
        // 53013 privacy, and own-space sync vs other-space isolation.
        assert!(
            page.pgc_bangumi_grid
                .parent()
                .expect("bangumi grid parent")
                .is::<gtk4::ScrolledWindow>()
        );
        assert!(
            page.pgc_cinema_grid
                .parent()
                .expect("cinema grid parent")
                .is::<gtk4::ScrolledWindow>()
        );
        page.pgc_bangumi_started.set(true);
        page.chip_bangumi.set_active(true);
        assert_eq!(page.mode.get(), SpaceMode::PgcBangumi);
        assert!(!page.order.is_visible());
        assert!(!page.article_order.is_visible());

        let follow_item = |sid: u64| bili_api::PgcFollowItem {
            season_id: sid,
            media_id: sid * 10,
            season_type: 1,
            season_type_name: "番剧".into(),
            title: format!("番剧 {sid}"),
            cover: String::new(),
            badge: String::new(),
            index_show: "全12话".into(),
            progress: String::new(),
            areas: "日本".into(),
            summary: String::new(),
            is_finish: true,
            total_count: 12,
        };
        let bt = page
            .pgc_bangumi_model
            .borrow_mut()
            .begin_load()
            .expect("bt");
        page.on_pgc_follow_loaded(
            PgcChannel::Bangumi,
            bt,
            ApiFollowPage {
                items: vec![follow_item(701)],
                page: 1,
                page_size: bili_api::PGC_FOLLOW_PS,
                total: 1,
            },
        );
        assert_eq!(page.pgc_bangumi_items.n_items(), 1);
        assert_eq!(page.bangumi_count.label.text().as_str(), "1");
        pgc_follow.seed_from_own_list(&[follow_item(701)]);
        page.on_pgc_follow_event(&PgcFollowEvent::Changed {
            season_id: 701,
            channel: PgcChannel::Bangumi,
            followed: false,
            summary: None,
        });
        assert_eq!(page.pgc_bangumi_items.n_items(), 0);
        assert_eq!(page.bangumi_count.label.text().as_str(), "0");
        page.on_pgc_follow_event(&PgcFollowEvent::Changed {
            season_id: 701,
            channel: PgcChannel::Bangumi,
            followed: true,
            summary: Some(Box::new(follow_item(701))),
        });
        assert_eq!(page.pgc_bangumi_items.n_items(), 1);
        assert_eq!(page.bangumi_count.label.text().as_str(), "1");

        // Privacy 53013 on cinema tab hides count and displays private status without retry.
        page.pgc_cinema_started.set(true);
        page.chip_cinema.set_active(true);
        assert_eq!(page.mode.get(), SpaceMode::PgcCinema);
        let ct = page.pgc_cinema_model.borrow_mut().begin_load().expect("ct");
        page.on_pgc_follow_failed(
            PgcChannel::Cinema,
            ct,
            &bili_api::Error::Api {
                op: "pgc_follow_list",
                code: bili_api::PGC_FOLLOW_PRIVATE_CODE,
                message: "private".into(),
            },
        );
        assert!(page.pgc_cinema_private.get());
        assert!(!page.cinema_count.label.is_visible());
        assert!(!page.retry_btn.is_visible());
        assert_eq!(page.status.title().as_str(), "未公开追剧列表");

        page.on_navnum_loaded(nav.clone());
        assert!(!page.cinema_count.label.is_visible());
        assert_eq!(page.bangumi_count.label.text(), "1");
        assert_eq!(page.fav_count.label.text(), "2");

        // Narrow 480px check for 7-chip mode_bar.
        let (min_w, _, _, _) = page.mode_bar.measure(gtk4::Orientation::Horizontal, -1);
        assert!(min_w <= 480, "7-chip mode_bar min_w {min_w} exceeds 480");

        // Own space omits both actions and the otherwise empty action row.
        assert!(page._follow.is_none());
        assert!(!page.header.follow_button().get_visible());
        assert!(!page.header.whisper_button().get_visible());
        assert!(!page.header.action_containers().0.is_visible());
        page.header.set_narrow(true);
        assert!(page.header.action_containers().1.is_visible());
        assert_eq!(page.header.action_containers().1.height_request(), 36);
        assert_eq!(page.header.action_containers().1.margin_top(), 8);
        page.header.set_narrow(false);
        assert!(!page.header.action_containers().0.is_visible());

        // Someone else's space (mid != own_mid) never removes rows on own follow event
        // and displays "发私信" with updated card metadata.
        let other_page = SpacePage::new_offline(
            client.clone(),
            cache.clone(),
            adw::ToastOverlay::new(),
            &layout,
            dyn_store.clone(),
            Rc::clone(&pgc_follow),
            42,
            999,
            "别人",
        );
        assert!(other_page.header.whisper_button().is_visible());
        assert!(other_page.header.follow_button().is_visible());
        assert!(other_page.header.action_containers().0.is_visible());
        assert!(other_page._follow.is_some());
        other_page.on_navnum_loaded(nav.clone());
        assert_eq!(other_page.seasons_count.label.text(), "24");
        assert_eq!(other_page.fav_count.label.text(), "2");
        other_page.chip_fav.set_active(true);
        let first = other_page
            .fav_model
            .borrow_mut()
            .begin_load()
            .expect("folders");
        other_page.on_fav_loaded(first, folders(0, &[]));
        other_page.on_navnum_loaded(nav.clone());
        assert_eq!(other_page.status.title(), "暂无公开收藏夹");
        assert_eq!(
            other_page.status.description().as_deref(),
            Some("该用户未公开或暂无公开收藏夹")
        );
        assert_eq!(other_page.fav_count.label.text(), "0");

        // A response after a tab switch may fill the model but must not switch the view.
        other_page.fav_model.borrow_mut().restart();
        let first = other_page
            .fav_model
            .borrow_mut()
            .begin_load()
            .expect("folders");
        other_page.chip_cinema.set_active(true);
        let ct = other_page
            .pgc_cinema_model
            .borrow_mut()
            .begin_load()
            .expect("cinema");
        other_page.on_pgc_follow_failed(
            PgcChannel::Cinema,
            ct,
            &bili_api::Error::Api {
                op: "pgc_follow_list",
                code: bili_api::PGC_FOLLOW_PRIVATE_CODE,
                message: "private".into(),
            },
        );
        other_page.on_fav_loaded(
            first,
            FavFolderPage {
                count: 1,
                folders: vec![folder(10, 1), folder(11, 2)],
            },
        );
        other_page.on_navnum_loaded(nav);
        assert!(!other_page.cinema_count.label.is_visible());
        assert_eq!(other_page.status.title(), "未公开追剧列表");
        assert_eq!(
            other_page.stack.visible_child_name().as_deref(),
            Some("status")
        );
        assert_eq!(other_page.fav_items.n_items(), 1);
        let public = other_page
            .fav_items
            .item(0)
            .and_downcast::<FavFolderObject>()
            .expect("public folder");
        assert_eq!(public.item().id, 11);
        other_page.chip_fav.set_active(true);
        assert_eq!(
            other_page.stack.visible_child_name().as_deref(),
            Some("fav_grid")
        );
        other_page.on_card_loaded(bili_api::SpaceCard {
            mid: 999,
            name: "更新后的UP名".to_owned(),
            face: "https://i0.hdslb.com/up999.jpg".to_owned(),
            banner: String::new(),
            sign: String::new(),
            level: 4,
            is_senior_member: false,
            official: None,
            vip_label: None,
            follower: 0,
            archive_count: 0,
            like_num: 0,
        });
        let whisper_clicks = Rc::new(RefCell::new(Vec::new()));
        {
            let sink = Rc::clone(&whisper_clicks);
            other_page.connect_open_whisper(Rc::new(move |id, name, face| {
                sink.borrow_mut().push((id, name, face));
            }));
        }
        other_page.header.whisper_button().emit_clicked();
        assert_eq!(
            whisper_clicks.borrow().as_slice(),
            &[(
                999,
                "更新后的UP名".to_owned(),
                "https://i0.hdslb.com/up999.jpg".to_owned()
            )]
        );

        // NavigationView focuses a profile action on push. That focus must
        // survive banner collapse and cannot lock the banner open.
        other_page.chip_arc.set_active(true);
        other_page.model.borrow_mut().restart();
        let ticket = other_page.model.borrow_mut().begin_load().unwrap();
        other_page.on_loaded(
            ticket,
            bili_api::SpaceArcPage {
                count: 100,
                page: 1,
                items: (0..100).map(|i| item(&format!("BVtest{i}"))).collect(),
            },
        );
        let navigation = adw::NavigationView::new();
        navigation.add(&adw::NavigationPage::new(
            &gtk4::Box::new(gtk4::Orientation::Vertical, 0),
            "起始页",
        ));
        let nav_win = gtk4::Window::builder()
            .default_width(1400)
            .default_height(900)
            .child(&navigation)
            .build();
        nav_win.present();
        navigation.push(other_page.nav_page());
        crate::pages::settings::tests::settle(600);
        for button in [
            other_page.header.whisper_button(),
            other_page.header.follow_button(),
        ] {
            // The offline client has no session; enable the action solely
            // to exercise focus without a relation request.
            button.set_sensitive(true);
            other_page.vadj.set_value(0.0);
            crate::pages::settings::tests::settle(600);
            assert!(other_page.header.banner_revealed());
            assert_eq!(
                other_page.vadj.value(),
                0.0,
                "expansion cannot cross the collapse threshold"
            );
            assert!(button.grab_focus());
            assert!(
                other_page
                    .header
                    .widget()
                    .state_flags()
                    .contains(gtk4::StateFlags::FOCUS_WITHIN)
            );
            assert!(
                other_page.vadj.upper() - other_page.vadj.page_size()
                    > other_page.header.banner_height() + SPACE_BANNER_COLLAPSE_AT
            );
            other_page.vadj.set_value(SPACE_BANNER_COLLAPSE_AT + 1.0);
            crate::pages::settings::tests::settle(600);
            assert!(!other_page.header.banner_revealed());
            assert_eq!(other_page.header.test_banner_slot().height(), 0);
            assert!(button.has_focus(), "visible profile action retains focus");
            assert!(other_page.header.widget().is_mapped());
            assert!(other_page.mode_bar.has_css_class(theme::SPACE_BAR_STUCK));
            assert!(
                other_page.vadj.value() > 0.0,
                "collapse cannot bounce to scroll top"
            );
            let header = other_page.header.widget();
            let avatar = other_page
                .header
                .test_avatar_ring()
                .compute_bounds(header)
                .unwrap();
            let bar = other_page.mode_bar.compute_bounds(header).unwrap();
            assert!(avatar.y() + avatar.height() <= bar.y());
            // GTK can start fading the overlay scrollbar after the first
            // 1.2 s. Wait for its opacity to settle, with a hard limit so
            // a continuously painting page still fails the idle check.
            crate::pages::settings::tests::settle(1200);
            let scroll = other_page
                .grid
                .parent()
                .and_downcast::<gtk4::ScrolledWindow>()
                .unwrap();
            if scroll.is_overlay_scrolling() {
                let bar = scroll.vscrollbar();
                for _ in 0..40 {
                    if bar.opacity() == 0.0 {
                        break;
                    }
                    crate::pages::settings::tests::settle(50);
                }
                // Opacity rounds to zero just before the final animation frame.
                crate::pages::settings::tests::settle(250);
            }
            let paints = Rc::new(Cell::new(0));
            let counter = Rc::clone(&paints);
            let clock = nav_win.frame_clock().unwrap();
            let id = clock.connect_after_paint(move |_| counter.set(counter.get() + 1));
            crate::pages::settings::tests::settle(500);
            clock.disconnect(id);
            assert_eq!(
                paints.get(),
                0,
                "settled navigation page must emit zero paints"
            );
        }
        other_page.vadj.set_value(0.0);
        crate::pages::settings::tests::settle(600);
        assert!(other_page.header.banner_revealed());
        assert_eq!(other_page.header.test_banner_progress(), 1.0);
        assert_eq!(other_page.vadj.value(), 0.0);
        nav_win.destroy();
        crate::pages::settings::tests::settle(50);

        // Logged-out space (own_mid == 0) hides "发私信".
        let logged_out_page = SpacePage::new_offline(
            client,
            cache,
            adw::ToastOverlay::new(),
            &layout,
            dyn_store,
            Rc::clone(&pgc_follow),
            0,
            999,
            "别人",
        );
        assert!(!logged_out_page.header.whisper_button().is_visible());
        assert!(logged_out_page.header.follow_button().is_visible());
        assert!(!logged_out_page.header.follow_button().is_sensitive());
        assert_eq!(logged_out_page.header.follow_content().label(), "关注");
        assert_eq!(
            logged_out_page
                .header
                .follow_button()
                .tooltip_text()
                .as_deref(),
            Some("登录后可关注")
        );
        assert!(logged_out_page.header.action_containers().0.is_visible());
        assert!(logged_out_page._follow.is_some());
        other_page.pgc_bangumi_started.set(true);
        other_page.chip_bangumi.set_active(true);
        let obt = other_page
            .pgc_bangumi_model
            .borrow_mut()
            .begin_load()
            .expect("obt");
        other_page.on_pgc_follow_loaded(
            PgcChannel::Bangumi,
            obt,
            ApiFollowPage {
                items: vec![follow_item(701)],
                page: 1,
                page_size: bili_api::PGC_FOLLOW_PS,
                total: 1,
            },
        );
        other_page.on_pgc_follow_event(&PgcFollowEvent::Changed {
            season_id: 701,
            channel: PgcChannel::Bangumi,
            followed: false,
            summary: None,
        });
        assert_eq!(other_page.pgc_bangumi_items.n_items(), 1);
    }

    #[test]
    fn seasons_model_dedups_by_kind_and_id_and_stops_by_total() {
        let col = |kind: CollectionKind, id: i64| SpaceCollection {
            id,
            mid: 42,
            kind,
            title: format!("{id}"),
            description: String::new(),
            cover: String::new(),
            total: 5,
            updated_at: 0,
        };
        let mut m = SpaceSeasonsModel::new();
        let t1 = m.begin_load().expect("page 1");
        assert_eq!(t1.page, 1);
        assert!(m.begin_load().is_none());
        let fresh = m.loaded(
            t1,
            SpaceCollectionsPage {
                items: vec![
                    col(CollectionKind::Season, 10),
                    col(CollectionKind::Series, 10),
                    col(CollectionKind::Season, 10),
                ],
                page: 1,
                total: 21,
            },
        );
        assert_eq!(
            fresh.len(),
            2,
            "same id across Season and Series stays distinct"
        );
        assert!(!m.end());
        assert!(m.can_autofill());

        let t2 = m.begin_load().expect("page 2");
        assert_eq!(t2.page, 2);
        m.loaded(
            t2,
            SpaceCollectionsPage {
                items: vec![col(CollectionKind::Series, 11)],
                page: 2,
                total: 21,
            },
        );
        assert!(m.end());
        assert!(!m.can_autofill());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn seasons_model_failed_allows_retry_and_clamped_ends() {
        let mut m = SpaceSeasonsModel::new();
        let _t1 = m.begin_load().expect("page 1");
        m.failed();
        let t1 = m.begin_load().expect("retry page 1");
        assert_eq!(t1.page, 1);
        m.loaded(
            t1,
            SpaceCollectionsPage {
                items: vec![SpaceCollection {
                    id: 1,
                    mid: 42,
                    kind: CollectionKind::Season,
                    title: "a".to_owned(),
                    description: String::new(),
                    cover: String::new(),
                    total: 1,
                    updated_at: 0,
                }],
                page: 2,
                total: 50,
            },
        );
        assert!(m.end(), "clamped echo ends pagination");
    }

    fn article_item(cv: u64) -> SpaceArticleItem {
        SpaceArticleItem {
            cv,
            title: format!("cv{cv}"),
            category: String::new(),
            cover: String::new(),
            view: 0,
            reply: 0,
            like: 0,
            favorite: 0,
            pubdate: 0,
        }
    }

    fn article_page(echo: u32, count: u64, cvs: &[u64]) -> SpaceArticlesPage {
        SpaceArticlesPage {
            items: cvs.iter().map(|&cv| article_item(cv)).collect(),
            page: echo,
            count,
        }
    }

    #[test]
    fn articles_model_dedups_by_cv_and_stops_by_count() {
        let mut m = SpaceArticlesModel::new();
        let t1 = m.begin_load().expect("page 1");
        assert_eq!(t1.page, 1);
        assert!(m.begin_load().is_none());
        let fresh = m
            .loaded(t1, article_page(1, 45, &[10, 20, 10]))
            .expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.cv).collect::<Vec<_>>(), vec![10, 20]);
        assert!(!m.end());
        assert!(m.can_autofill());

        let t2 = m.begin_load().expect("page 2");
        assert_eq!(t2.page, 2);
        let fresh = m.loaded(t2, article_page(2, 45, &[20, 30])).expect("fresh");
        assert_eq!(fresh.iter().map(|i| i.cv).collect::<Vec<_>>(), vec![30]);
        assert!(m.end(), "2 * 30 >= 45");
        assert!(!m.can_autofill());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn articles_model_empty_page_ends_immediately_and_failed_allows_retry() {
        let mut m = SpaceArticlesModel::new();
        let t1 = m.begin_load().expect("page 1");
        assert!(m.failed(t1));
        let retry = m.begin_load().expect("retry page 1");
        assert_eq!(retry.page, 1);
        let fresh = m.loaded(retry, article_page(1, 0, &[])).expect("fresh");
        assert!(fresh.is_empty());
        assert!(m.end());
        assert!(m.begin_load().is_none());
    }

    #[test]
    fn articles_model_clamped_and_three_duplicate_batches_end() {
        let mut m = SpaceArticlesModel::new();
        let t1 = m.begin_load().expect("page 1");
        m.loaded(t1, article_page(1, 200, &[1])).expect("fresh");
        for i in 2..=3 {
            let t = m.begin_load().expect("next page");
            m.loaded(t, article_page(i, 200, &[1])).expect("fresh");
            assert!(!m.end());
        }
        let t4 = m.begin_load().expect("page 4");
        m.loaded(t4, article_page(4, 200, &[1])).expect("fresh");
        assert!(m.end(), "three duplicate batches end");

        let mut clamped_model = SpaceArticlesModel::new();
        let t = clamped_model.begin_load().expect("page 1");
        clamped_model
            .loaded(t, article_page(1, 90, &[1]))
            .expect("fresh");
        let t2 = clamped_model.begin_load().expect("page 2");
        clamped_model
            .loaded(t2, article_page(1, 90, &[2]))
            .expect("fresh");
        assert!(clamped_model.end(), "clamped echo ends pagination");
    }

    #[test]
    fn articles_model_restart_discards_stale_in_flight_response() {
        let mut m = SpaceArticlesModel::new();
        let t1 = m.begin_load().expect("page 1");
        m.loaded(t1, article_page(1, 90, &[1])).expect("fresh");
        let stale = m.begin_load().expect("page 2");
        m.restart();
        assert!(!m.end());
        assert!(m.loaded(stale, article_page(2, 90, &[2])).is_none());
        assert!(!m.failed(stale));
        let t_new = m.begin_load().expect("new page 1");
        assert_eq!(t_new.page, 1);
        let fresh = m
            .loaded(t_new, article_page(1, 90, &[1]))
            .expect("seen cleared");
        assert_eq!(fresh.len(), 1);
    }

    #[test]
    fn article_order_mapping_matches_dropdown() {
        assert_eq!(
            article_order_from_selected(0),
            SpaceArticleOrder::PublishTime
        );
        assert_eq!(article_order_from_selected(1), SpaceArticleOrder::View);
        assert_eq!(article_order_from_selected(2), SpaceArticleOrder::Fav);
        assert_eq!(
            article_order_from_selected(99),
            SpaceArticleOrder::PublishTime
        );
    }

    #[test]
    #[ignore = "requires Xvfb and a localhost listener"]
    fn space_startup_requests_are_independent() {
        use crate::vod::playback::tests::{LocalMock, query};
        use serde_json::json;
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};

        const CARD: &str = "/x/web-interface/card";
        const NAVNUM: &str = "/x/space/navnum";
        const ARC: &str = "/x/space/wbi/arc/search";
        const FAV: &str = "/x/v3/fav/folder/created/list";
        const RELATION: &str = "/x/relation";

        let wait = |ready: &dyn Fn() -> bool| {
            let ctx = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !ready() {
                assert!(Instant::now() < deadline, "space page did not settle");
                if !ctx.iteration(false) {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        };
        adw::init().expect("display");
        theme::install();
        let layout = Rc::new(LayoutStore::new(
            std::env::temp_dir().join("bilinux-space-startup-test.json"),
            crate::layout_config::LayoutConfig::default(),
        ));
        for (mid, fail) in [(42, false), (999, false), (999, true)] {
            let nav = if fail {
                json!({"code": -403, "message": "unavailable"})
            } else {
                json!({"code": 0, "data": {"video": 2, "favourite": {"master": 4, "guest": 3}}})
            };
            let (server, release) = LocalMock::with_held_response(
                vec![
                    (RELATION, vec![json!({"code": 0, "data": {"attribute": 0}})]),
                    (
                        CARD,
                        vec![
                            json!({"code": 0, "data": {"card": {"mid": mid, "name": "测试UP"}, "archive_count": 5}}),
                        ],
                    ),
                    (NAVNUM, vec![nav]),
                    (
                        ARC,
                        vec![
                            json!({"code": 0, "data": {"list": {"vlist": [{"bvid": "BV1x"}]}, "page": {"pn": 1, "count": 1}}}),
                        ],
                    ),
                    (
                        FAV,
                        vec![
                            json!({"code": 0, "data": {"count": 1, "list": [{"id": 7, "title": "测试夹", "attr": 2}]}}),
                        ],
                    ),
                ],
                if fail { NAVNUM } else { ARC },
            );
            let client = server.logged_in_client();
            assert!(client.has_cookie("bili_jct"));
            let page = SpacePage::new(
                client.clone(),
                CoverCache::new(client),
                adw::ToastOverlay::new(),
                &layout,
                DynStateStore::new(),
                PgcFollowStore::new(),
                42,
                mid,
                "UP",
                None,
            );
            // No tab click and one reply still blocked. The other two must land.
            wait(&|| {
                server.count(ARC) == 1
                    && server.count(NAVNUM) == 1
                    && page.owner_name.borrow().as_str() == "测试UP"
                    && if fail {
                        page.items.n_items() == 1
                    } else {
                        page.fav_count.label.is_visible()
                    }
            });
            assert_eq!(server.count(FAV), 0);
            if mid == 42 {
                assert!(page._follow.is_none());
                assert_eq!(server.count(RELATION), 0);
            } else {
                wait(&|| server.count(RELATION) == 1 && page.header.follow_button().is_sensitive());
                assert!(page._follow.is_some());
            }
            let expected_mid = mid.to_string();
            assert!(server.requests().iter().any(|line| {
                line.contains(NAVNUM) && query(line, "mid") == Some(expected_mid.as_str())
            }));
            if !fail {
                assert_eq!(page.arc_count.label.text(), "2");
                assert_eq!(
                    page.fav_count.label.text(),
                    if mid == 42 { "4" } else { "3" }
                );
            }
            release.store(true, Ordering::Release);
            wait(&|| page.items.n_items() == 1);
            assert_eq!(page.arc_count.label.text(), "1");
            assert_eq!(page.stack.visible_child_name().as_deref(), Some("grid"));
            assert_eq!(server.count(RELATION), usize::from(mid != 42));
            if fail {
                assert!(!page.fav_count.label.is_visible());
                page.chip_fav.set_active(true);
                wait(&|| page.fav_items.n_items() == 1);
                assert_eq!(page.fav_count.label.text(), "1");
                assert_eq!(page.stack.visible_child_name().as_deref(), Some("fav_grid"));
            }
        }
    }
}
