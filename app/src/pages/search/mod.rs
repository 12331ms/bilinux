//! Search destination root: HeaderBar entry accepts a BV/link (play) or a
//! keyword (results). An empty entry shows search history + trending words
//! ([`home`]); Enter on it searches the server's default word (also the
//! placeholder). Typing a keyword pops suggestions under the entry
//! ([`SuggestPopup`], throttled by [`suggest::SuggestThrottle`]); the
//! entry keeps the keyboard. Words, suggestions and trending need no login;
//! every real search does.
//!
//! Results live in five tabs (综合 | 视频 | 用户 | 直播 | 专栏, default 综合),
//! each a [`tab::ResultTab`] with its own store, scroller, pagination model,
//! inner loading / failed / empty state and filter dropdowns. A tab loads
//! on its first show for the current keyword; switching away and back
//! keeps its list and scroll position. A new keyword resets every tab and
//! loads only the visible one; a filter change resets only its own tab.
//!
//! Loading mirrors the home feed (see `feed_model.rs` and the home-feed
//! spec): scroll-driven batches behind the shared [`ScrollTrigger`]
//! hysteresis, autofill for short content (an idle check after each batch
//! plus the adjustment's `changed`), cross-page dedup, and a generation
//! counter that discards in-flight responses after a reset. No timers
//! drive anything.
//!
//! Pagination rules (end detection per endpoint, dedup, hysteresis) live
//! in [`model`]; after the end, automatic loading stops but scrolling away
//! from the bottom zone and returning still pulls one more page by hand.
//!
//! [`ScrollTrigger`]: crate::feed_model::ScrollTrigger

mod filters;
mod home;
pub(crate) mod model;
mod suggest;
pub(crate) mod tab;

use std::cell::{Cell, RefCell};
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;

use bili_api::{
    AllSearchPage, ArticleItem, Client, DefaultWord, LiveRoomItem, LiveUserItem, PgcId, PgcRef,
    PgcSearchItem, SearchItem, UserSearchItem, VideoFilter,
};
use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::BreakpointBinExt;

use crate::cover_cache::CoverCache;
use crate::feed_model::content_shorter_than_viewport;
use crate::live::LiveSession;
use crate::pages::home::{FEED_GRID, FeedObject, GridOptions, build_grid, install_css};
use crate::runtime;
use crate::search_history::{self, Edit, SearchHistory};
use crate::tab_open::TabOpenHooks;
#[cfg(test)]
use crate::theme;
use crate::vod::{self, VodRequest};
use crate::widgets::chips::group_chip;
use crate::widgets::pgc_card::{PgcSearchObject, build_pgc_grid};
use crate::widgets::search_result_card::{ArticleObject, LiveRoomObject, SearchResultCard};
use crate::widgets::search_up_card::SearchUpCard;
use crate::widgets::stats_row::local_now;
use crate::widgets::suggest_popup::SuggestPopup;
use crate::widgets::user_card::{LiveUserObject, UserCard, UserObject};

use filters::{
    ARTICLE_ORDERS, LIVE_TYPES, LiveType, USER_ORDERS, USER_TYPES, VIDEO_DATES, VIDEO_DURATIONS,
    VIDEO_ORDERS, VIDEO_ZONES, labels, pick, pubtime_window,
};
use home::{HOT_LIMIT, SearchHome};
use model::{EndRule, PageTicket};
use suggest::{Landed, SuggestThrottle};
use tab::{ResultTab, TabOps, TabUi};

/// Which result tab the page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchKind {
    All,
    Video,
    User,
    Live,
    LiveUser,
    Article,
    Bangumi,
    Cinema,
}

impl SearchKind {
    /// Top-level chip order; the first is the default.
    const CHIPS: [SearchKind; 7] = [
        SearchKind::All,
        SearchKind::Video,
        SearchKind::User,
        SearchKind::Live,
        SearchKind::Article,
        SearchKind::Bangumi,
        SearchKind::Cinema,
    ];

    /// Every result tab in the content stack.
    const ALL: [SearchKind; 8] = [
        SearchKind::All,
        SearchKind::Video,
        SearchKind::User,
        SearchKind::Live,
        SearchKind::LiveUser,
        SearchKind::Article,
        SearchKind::Bangumi,
        SearchKind::Cinema,
    ];

    fn label(self) -> &'static str {
        match self {
            SearchKind::All => "综合",
            SearchKind::Video => "视频",
            SearchKind::User => "用户",
            SearchKind::Live => "直播",
            SearchKind::LiveUser => "主播",
            SearchKind::Article => "专栏",
            SearchKind::Bangumi => "番剧",
            SearchKind::Cinema => "影视",
        }
    }

    /// Content stack child name.
    fn name(self) -> &'static str {
        match self {
            SearchKind::All => "all",
            SearchKind::Video => "video",
            SearchKind::User => "user",
            SearchKind::Live => "live",
            SearchKind::LiveUser => "live_user",
            SearchKind::Article => "article",
            SearchKind::Bangumi => "bangumi",
            SearchKind::Cinema => "cinema",
        }
    }

    fn chip_kind(self) -> Self {
        match self {
            SearchKind::LiveUser => SearchKind::Live,
            other => other,
        }
    }

    /// Which tab owns the visible filter row (`LiveUser` borrows `Live`'s
    /// row containing the shared `live_type` dropdown).
    fn filters_owner(self) -> Self {
        match self {
            SearchKind::LiveUser => SearchKind::Live,
            other => other,
        }
    }
}

/// Shell callbacks, connected right after construction. The prepared
/// player hand-off and the UP-list entry are needed; back navigation stays
/// in the NavigationView.
#[derive(Default)]
struct Handlers {
    open_prepared: Option<Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>>,
    open_live: Option<Rc<dyn Fn(LiveSession) -> anyhow::Result<()>>>,
    open_space: Option<Rc<dyn Fn(i64, String)>>,
    open_article: Option<Rc<dyn Fn(bili_api::ArticleRef)>>,
}

/// Filter dropdowns, grouped by the tab that owns them.
struct Filters {
    video_order: gtk4::DropDown,
    video_duration: gtk4::DropDown,
    video_date: gtk4::DropDown,
    video_zone: gtk4::DropDown,
    user_order: gtk4::DropDown,
    user_type: gtk4::DropDown,
    live_type: gtk4::DropDown,
    article_order: gtk4::DropDown,
}

pub struct SearchPage {
    nav_page: adw::NavigationPage,
    toasts: adw::ToastOverlay,
    client: Client,
    cache: Rc<CoverCache>,
    keyword: RefCell<String>,
    logged_in: Cell<bool>,
    kind: Cell<SearchKind>,
    /// Shared with the grid factories' closures, which are built before
    /// `Self` exists.
    handlers: Rc<RefCell<Handlers>>,
    // Header
    entry: gtk4::SearchEntry,
    spinner: gtk4::Spinner,
    filter_bar: crate::widgets::filter_bar::FilterBar,
    /// One chip per [`SearchKind::CHIPS`] entry, same order, one group.
    chips: Vec<gtk4::ToggleButton>,
    filters: Filters,
    // Content: `prompt` + one child per tab.
    stack: gtk4::Stack,
    all: ResultTab<SearchItem>,
    video: ResultTab<SearchItem>,
    user: ResultTab<UserSearchItem>,
    live: ResultTab<LiveRoomItem>,
    live_user: ResultTab<LiveUserItem>,
    article: ResultTab<ArticleItem>,
    bangumi: ResultTab<PgcSearchItem>,
    cinema: ResultTab<PgcSearchItem>,
    /// A `vod::prepare` for this page is running; cards must not trigger a
    /// second one.
    opening: Cell<bool>,
    suppress_filters: Cell<bool>,
    /// Bumped by [`Self::reset_for_identity`]: an open prepared under the
    /// old identity is dropped instead of pushing a page.
    open_gen: Cell<u64>,
    // Empty-entry view, history and search words.
    home: SearchHome,
    history: Rc<RefCell<SearchHistory>>,
    pending_history_clears: Rc<RefCell<std::collections::HashSet<u64>>>,
    /// `None`: in memory only (tests).
    history_path: Option<PathBuf>,
    /// `Some` while the file is still loading on the blocking pool: edits
    /// made meanwhile, replayed on the loaded list (nothing is saved
    /// before that, so a partial list never overwrites the file).
    history_pending: RefCell<Option<Vec<Edit>>>,
    /// Trending + default word requested (once per session, on first map).
    words_requested: Cell<bool>,
    shown: Cell<bool>,
    up_narrow: Cell<bool>,
    default_word: RefCell<Option<DefaultWord>>,
    suggest: Rc<SuggestPopup>,
    throttle: RefCell<SuggestThrottle>,
    /// Programmatic `set_text` in progress: no suggestions for it.
    suppress_suggest: Cell<bool>,
    /// No network for search words / suggestions (tests).
    offline: bool,
    tab_open: Option<TabOpenHooks>,
    #[cfg(test)]
    test_toasts: RefCell<Vec<String>>,
}

/// Construction knobs that tests override.
struct PageEnv {
    history_path: Option<PathBuf>,
    offline: bool,
}

impl SearchPage {
    /// Build the destination root. An empty `keyword` shows the prompt and
    /// does not request. Every widget callback holds a weak reference so
    /// the shell's strong owner can drop the page without a cycle.
    pub fn new(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        keyword: &str,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        let env = PageEnv {
            history_path: Some(search_history::history_path()),
            offline: false,
        };
        Self::with_env(client, cache, toasts, keyword, env, tab_open)
    }

    fn with_env(
        client: Client,
        cache: Rc<CoverCache>,
        toasts: adw::ToastOverlay,
        keyword: &str,
        env: PageEnv,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        install_css();

        let entry = crate::widgets::search_entry::new("BV 号、链接或关键词，回车");
        entry.set_text(keyword);
        let spinner = gtk4::Spinner::builder().visible(false).build();
        let header = crate::widgets::page_chrome::header_bar();
        let entry_clamp = crate::widgets::search_entry::clamp(&entry);
        header.set_title_widget(Some(&entry_clamp));
        header.pack_end(&spinner);

        let kind_chips = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .valign(gtk4::Align::Center)
            .build();
        let mut chips: Vec<gtk4::ToggleButton> = Vec::new();
        for kind in SearchKind::CHIPS {
            let chip = group_chip(kind.label());
            if let Some(first) = chips.first() {
                chip.set_group(Some(first));
            } else {
                chip.set_active(true);
            }
            kind_chips.append(&chip);
            chips.push(chip);
        }

        let filters = Filters {
            video_order: dropdown(&labels(&VIDEO_ORDERS)),
            video_duration: dropdown(&labels(&VIDEO_DURATIONS)),
            video_date: dropdown(&labels(&VIDEO_DATES)),
            video_zone: dropdown(&labels(&VIDEO_ZONES)),
            user_order: dropdown(&labels(&USER_ORDERS)),
            user_type: dropdown(&labels(&USER_TYPES)),
            live_type: dropdown(&labels(&LIVE_TYPES)),
            article_order: dropdown(&labels(&ARTICLE_ORDERS)),
        };
        let video_filters = filter_row(&[
            ("排序", &filters.video_order),
            ("时长", &filters.video_duration),
            ("日期", &filters.video_date),
            ("分区", &filters.video_zone),
        ]);
        let user_filters =
            filter_row(&[("排序", &filters.user_order), ("类型", &filters.user_type)]);
        let live_filters = filter_row(&[("类型", &filters.live_type)]);
        let article_filters = filter_row(&[("排序", &filters.article_order)]);

        let handlers = Rc::new(RefCell::new(Handlers::default()));
        let feed_options = || GridOptions {
            on_owner: Some({
                let handlers = Rc::clone(&handlers);
                Rc::new(move |mid, name| {
                    let open = handlers.borrow().open_space.clone();
                    if let Some(open) = open {
                        open(mid, name);
                    }
                })
            }),
            hide_owner: false,
            card_menu: Some(crate::pages::home::watch_later_menu(
                &client,
                &toasts,
                tab_open.clone(),
            )),
        };

        let all_items = gio::ListStore::new::<FeedObject>();
        let all_grid = build_grid(&all_items, &cache, feed_options());
        // The best-match UP card sits above the 综合 grid; hidden until a
        // page-1 answer carries a `bili_user` group.
        let top_row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .visible(false)
            .build();
        let all = ResultTab::new(
            EndRule::Reported,
            TabUi::new(
                all_items,
                all_grid,
                Some(top_row),
                filter_row(&[]),
                "没有找到相关结果",
            ),
        );

        let video_items = gio::ListStore::new::<FeedObject>();
        let video_grid = build_grid(&video_items, &cache, feed_options());
        let video = ResultTab::new(
            EndRule::Clamp,
            TabUi::new(
                video_items,
                video_grid,
                None,
                video_filters,
                "没有找到相关视频",
            ),
        );

        let user_items = gio::ListStore::new::<UserObject>();
        let user_grid = build_user_card_grid(&user_items, &cache, |card, object, cache| {
            if let Some(object) = object.downcast_ref::<UserObject>() {
                card.bind(object, cache);
            }
        });
        let user = ResultTab::new(
            EndRule::EmptyOrNumPages,
            TabUi::new(
                user_items,
                user_grid,
                None,
                user_filters,
                "没有找到相关用户",
            ),
        );

        let live_items = gio::ListStore::new::<LiveRoomObject>();
        let live_grid = build_result_grid_with_tab_open(
            &live_items,
            &cache,
            |card, object, cache| {
                if let Some(object) = object.downcast_ref::<LiveRoomObject>() {
                    card.bind_live(object, cache);
                }
            },
            tab_open.clone(),
        );
        let live = ResultTab::new(
            EndRule::EmptyOrNumPages,
            TabUi::new(
                live_items,
                live_grid,
                None,
                live_filters,
                "没有找到相关直播间",
            ),
        );

        let live_user_items = gio::ListStore::new::<LiveUserObject>();
        let live_user_grid =
            build_user_card_grid(&live_user_items, &cache, |card, object, cache| {
                if let Some(object) = object.downcast_ref::<LiveUserObject>() {
                    card.bind_live_user(object, cache);
                }
            });
        let live_user = ResultTab::new(
            EndRule::EmptyOrNumPages,
            TabUi::new(
                live_user_items,
                live_user_grid,
                None,
                filter_row(&[]),
                "没有找到相关主播",
            ),
        );

        let article_items = gio::ListStore::new::<ArticleObject>();
        let article_grid = build_result_grid(&article_items, &cache, |card, object, cache| {
            if let Some(object) = object.downcast_ref::<ArticleObject>() {
                card.bind_article(object, cache);
            }
        });
        let article = ResultTab::new(
            EndRule::EmptyOrNumPages,
            TabUi::new(
                article_items,
                article_grid,
                None,
                article_filters,
                "没有找到相关专栏",
            ),
        );

        let pgc_tab = |empty_title: &'static str| {
            let store = gio::ListStore::new::<PgcSearchObject>();
            let grid = build_pgc_grid(
                &store,
                &cache,
                |card, object, cache| {
                    if let Some(object) = object.downcast_ref::<PgcSearchObject>() {
                        card.bind_search(object, cache);
                    }
                },
                tab_open.clone(),
            );
            ResultTab::new(
                EndRule::EmptyOrNumPages,
                TabUi::new(store, grid, None, filter_row(&[]), empty_title),
            )
        };
        let bangumi = pgc_tab("没有找到相关番剧");
        let cinema = pgc_tab("没有找到相关影视");

        let chip_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Automatic)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_width(true)
            .propagate_natural_height(true)
            .overlay_scrolling(true)
            .child(&kind_chips)
            .build();

        let filter_groups = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(4)
            .build();

        let home = SearchHome::new();
        // Read on the blocking pool (`load_history`); empty until then.
        home.set_history(&[]);
        let stack = gtk4::Stack::new();
        stack.add_named(&home.root, Some("home"));
        for (kind, ui) in [
            (SearchKind::All, &all.ui),
            (SearchKind::Video, &video.ui),
            (SearchKind::User, &user.ui),
            (SearchKind::Live, &live.ui),
            (SearchKind::LiveUser, &live_user.ui),
            (SearchKind::Article, &article.ui),
            (SearchKind::Bangumi, &bangumi.ui),
            (SearchKind::Cinema, &cinema.ui),
        ] {
            stack.add_named(&ui.stack, Some(kind.name()));
            ui.filters.set_visible(kind == SearchKind::All);
            filter_groups.append(&ui.filters);
        }
        stack.set_visible_child_name("home");
        let filter_bar =
            crate::widgets::filter_bar::FilterBar::new(&chip_scroll, Some(&filter_groups));
        filter_bar.set_end_visible(false);
        filter_bar.widget().set_visible(!keyword.trim().is_empty());

        let suggest = SuggestPopup::new();
        suggest.popover().set_parent(&entry);

        let search_body = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        search_body.append(filter_bar.widget());
        search_body.append(&stack);
        let breakpoint_bin = adw::BreakpointBin::builder()
            .width_request(320)
            .height_request(240)
            .child(&search_body)
            .build();
        let breakpoint_for = |condition: &str| {
            adw::Breakpoint::new(
                adw::BreakpointCondition::parse(condition)
                    .expect("static breakpoint condition parses"),
            )
        };
        let bp_900 = breakpoint_for("max-width: 900px");
        let bp_760 = breakpoint_for("max-width: 760px");
        let bp_720 = breakpoint_for("max-width: 720px");
        breakpoint_bin.add_breakpoint(bp_900.clone());
        breakpoint_bin.add_breakpoint(bp_760.clone());
        breakpoint_bin.add_breakpoint(bp_720.clone());
        let toolbar =
            crate::widgets::page_chrome::page_toolbar(&header, &[], breakpoint_bin.upcast_ref());

        let this = Rc::new(Self {
            nav_page: adw::NavigationPage::with_tag(&toolbar, "搜索", "search"),
            toasts,
            client,
            cache,
            keyword: RefCell::new(keyword.trim().to_owned()),
            logged_in: Cell::new(false),
            kind: Cell::new(SearchKind::All),
            handlers,
            entry,
            spinner,
            filter_bar,
            chips,
            filters,
            stack,
            all,
            video,
            user,
            live,
            live_user,
            article,
            bangumi,
            cinema,
            opening: Cell::new(false),
            suppress_filters: Cell::new(false),
            open_gen: Cell::new(0),
            home,
            history: Rc::default(),
            pending_history_clears: Rc::default(),
            history_pending: RefCell::new(env.history_path.as_ref().map(|_| Vec::new())),
            history_path: env.history_path,
            words_requested: Cell::new(false),
            shown: Cell::new(false),
            up_narrow: Cell::new(false),
            default_word: RefCell::new(None),
            suggest,
            throttle: RefCell::new(SuggestThrottle::default()),
            suppress_suggest: Cell::new(false),
            offline: env.offline,
            tab_open,
            #[cfg(test)]
            test_toasts: RefCell::new(Vec::new()),
        });

        {
            let weak = Rc::downgrade(&this);
            breakpoint_bin.connect_current_breakpoint_notify(move |bin| {
                let Some(page) = weak.upgrade() else {
                    return;
                };
                let current = bin.current_breakpoint();
                let level = if current.as_ref() == Some(&bp_720) {
                    3
                } else if current.as_ref() == Some(&bp_760) {
                    2
                } else if current.as_ref() == Some(&bp_900) {
                    1
                } else {
                    0
                };
                page.filter_bar.set_narrow(level >= 2);
                page.up_narrow.set(level >= 1);
                page.user
                    .ui
                    .grid
                    .set_max_columns(if level >= 3 { 1 } else { 2 });
                page.live_user
                    .ui
                    .grid
                    .set_max_columns(if level >= 3 { 1 } else { 2 });
                if let Some(row) = page.all.ui.top_row.as_ref()
                    && let Some(card) =
                        row.first_child()
                            .and_downcast::<crate::widgets::search_up_card::SearchUpCard>()
                {
                    card.set_narrow(level >= 1);
                }
            });
        }

        this.bind_widgets();
        this.bind_words();
        this.load_history();
        if keyword.trim().is_empty() {
            this.show_home();
        } else {
            this.show_tab(SearchKind::All);
            this.load_page(SearchKind::All);
        }
        this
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

    pub fn connect_open_space(&self, f: Rc<dyn Fn(i64, String)>) {
        self.handlers.borrow_mut().open_space = Some(f);
    }

    pub fn set_logged_in(&self, logged_in: bool) {
        self.logged_in.set(logged_in);
    }

    pub fn toast(&self, message: &str) {
        #[cfg(test)]
        self.test_toasts.borrow_mut().push(message.to_owned());
        crate::toasts::show(&self.toasts, message);
    }

    /// Guest mode switch: back to the state of a freshly built page (empty
    /// entry, 综合 tab, default filters, no results). Local search history
    /// and the trending words stay; late result pages and an open still
    /// being prepared are dropped.
    pub fn reset_for_identity(&self) {
        self.close_suggest();
        self.park_focus();
        // Keyword first: the dropdown / chip handlers below then do nothing.
        self.keyword.borrow_mut().clear();
        self.reset_tabs();
        self.kind.set(SearchKind::All);
        self.chip(SearchKind::All).set_active(true);
        let f = &self.filters;
        for dropdown in [
            &f.video_order,
            &f.video_duration,
            &f.video_date,
            &f.video_zone,
            &f.user_order,
            &f.user_type,
            &f.live_type,
            &f.article_order,
        ] {
            dropdown.set_selected(0);
        }
        self.set_entry_text("");
        self.open_gen.set(self.open_gen.get().wrapping_add(1));
        self.opening.set(false);
        self.set_busy(false);
        self.show_home();
    }

    fn tab(&self, kind: SearchKind) -> &dyn TabOps {
        match kind {
            SearchKind::All => &self.all,
            SearchKind::Video => &self.video,
            SearchKind::User => &self.user,
            SearchKind::Live => &self.live,
            SearchKind::LiveUser => &self.live_user,
            SearchKind::Article => &self.article,
            SearchKind::Bangumi => &self.bangumi,
            SearchKind::Cinema => &self.cinema,
        }
    }

    fn chip(&self, kind: SearchKind) -> &gtk4::ToggleButton {
        let chip_kind = kind.chip_kind();
        let index = SearchKind::CHIPS
            .iter()
            .position(|&k| k == chip_kind)
            .expect("every kind has a chip");
        &self.chips[index]
    }

    fn live_kind(&self) -> SearchKind {
        match pick(&LIVE_TYPES, self.filters.live_type.selected()) {
            LiveType::Room => SearchKind::Live,
            LiveType::User => SearchKind::LiveUser,
        }
    }

    fn bind_widgets(self: &Rc<Self>) {
        {
            let this = Rc::downgrade(self);
            self.entry.connect_activate(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_entry();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.entry.connect_changed(move |entry| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                let text = entry.text();
                let text = text.trim();
                if text.is_empty() {
                    this.clear_query();
                }
                if this.suppress_suggest.get() {
                    return;
                }
                // BV numbers / links open directly: no suggestions.
                let term = (!text.is_empty() && bili_api::parse_input(text).is_none())
                    .then(|| text.to_owned());
                this.want_suggest(term);
            });
        }
        // Only the chip that became active handles the switch: one click
        // toggles two chips of the group.
        for (chip, kind) in self.chips.iter().zip(SearchKind::CHIPS) {
            let this = Rc::downgrade(self);
            chip.connect_toggled(move |chip| {
                if !chip.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    let target = if kind == SearchKind::Live {
                        this.live_kind()
                    } else {
                        kind
                    };
                    this.on_kind_changed(target);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.filters.live_type.connect_selected_notify(move |_| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                if matches!(this.kind.get(), SearchKind::Live | SearchKind::LiveUser) {
                    this.on_kind_changed(this.live_kind());
                }
            });
        }
        let f = &self.filters;
        for (kind, dropdown) in [
            (SearchKind::Video, &f.video_order),
            (SearchKind::Video, &f.video_duration),
            (SearchKind::Video, &f.video_date),
            (SearchKind::Video, &f.video_zone),
            (SearchKind::User, &f.user_order),
            (SearchKind::User, &f.user_type),
            (SearchKind::Article, &f.article_order),
        ] {
            let this = Rc::downgrade(self);
            dropdown.connect_selected_notify(move |_| {
                if let Some(this) = this.upgrade()
                    && !this.suppress_filters.get()
                {
                    this.on_filters_changed(kind);
                }
            });
        }
        for kind in SearchKind::ALL {
            let ui = self.tab(kind).ui();
            {
                let this = Rc::downgrade(self);
                ui.clear_filters_btn.connect_clicked(move |_| {
                    if let Some(this) = this.upgrade() {
                        this.clear_filters(kind);
                    }
                });
            }
            {
                let this = Rc::downgrade(self);
                ui.retry_btn.connect_clicked(move |_| {
                    if let Some(this) = this.upgrade()
                        && this.require_login()
                    {
                        this.load_page(kind);
                    }
                });
            }
            {
                let this = Rc::downgrade(self);
                ui.vadj.connect_value_changed(move |_| {
                    if let Some(this) = this.upgrade() {
                        this.on_scroll(kind);
                    }
                });
            }
            {
                // Range change (first layout, or the tab shown again after
                // its page landed while hidden): the idle check after a
                // batch may have run before the tab had a viewport.
                let this = Rc::downgrade(self);
                ui.vadj.connect_changed(move |_| {
                    if let Some(this) = this.upgrade() {
                        this.autofill_if_short(kind);
                    }
                });
            }
        }
        for kind in [SearchKind::All, SearchKind::Video] {
            let this = Rc::downgrade(self);
            self.tab(kind)
                .ui()
                .grid
                .connect_activate(move |_, position| {
                    if let Some(this) = this.upgrade() {
                        this.on_activate_video(kind, position);
                    }
                });
        }
        {
            let this = Rc::downgrade(self);
            self.user.ui.grid.connect_activate(move |_, position| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                if let Some(object) = this
                    .user
                    .ui
                    .store
                    .item(position)
                    .and_downcast::<UserObject>()
                {
                    let open = this.handlers.borrow().open_space.clone();
                    if let Some(open) = open {
                        let item = object.item();
                        open(item.mid, item.uname.clone());
                    }
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.live.ui.grid.connect_activate(move |_, position| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                let object = this.live.ui.store.item(position);
                if let Some(object) = object.and_downcast::<LiveRoomObject>() {
                    let room = object.item().room_id;
                    this.start_open(format!("https://live.bilibili.com/{room}"));
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.live_user.ui.grid.connect_activate(move |_, position| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                if let Some(object) = this
                    .live_user
                    .ui
                    .store
                    .item(position)
                    .and_downcast::<LiveUserObject>()
                {
                    let item = object.item();
                    if item.is_live && item.room_id > 0 {
                        this.start_open(format!("https://live.bilibili.com/{}", item.room_id));
                    } else {
                        let open = this.handlers.borrow().open_space.clone();
                        if let Some(open) = open {
                            open(item.uid, item.uname.clone());
                        }
                    }
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.article.ui.grid.connect_activate(move |_, position| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                let object = this.article.ui.store.item(position);
                if let Some(object) = object.and_downcast::<ArticleObject>() {
                    this.open_article(bili_api::ArticleRef::Cv(object.item().cv));
                }
            });
        }
        for (kind, tab) in [
            (SearchKind::Bangumi, &self.bangumi),
            (SearchKind::Cinema, &self.cinema),
        ] {
            let this = Rc::downgrade(self);
            tab.ui.grid.connect_activate(move |_, position| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                if let Some(object) = this
                    .tab(kind)
                    .ui()
                    .store
                    .item(position)
                    .and_downcast::<PgcSearchObject>()
                {
                    this.start_open_pgc(PgcRef {
                        id: PgcId::Season(object.item().season_id),
                        start: None,
                    });
                }
            });
        }
    }

    /// Tab switch: show the tab and its filters; the tab loads only if it
    /// has not been requested for the current keyword.
    fn on_kind_changed(self: &Rc<Self>, kind: SearchKind) {
        if self.kind.get() == kind {
            return;
        }
        let has_keyword = !self.keyword.borrow().is_empty();
        if has_keyword && !self.tab(kind).ui().started.get() && !self.require_login() {
            let prev = self.kind.get();
            // Snap the chip (and live_type dropdown when on Live/LiveUser)
            // back; re-entry sees `self.kind.get() == prev` and returns.
            self.chip(prev).set_active(true);
            if matches!(prev, SearchKind::Live | SearchKind::LiveUser) {
                let idx = match prev {
                    SearchKind::Live => 0,
                    SearchKind::LiveUser => 1,
                    _ => unreachable!(),
                };
                self.filters.live_type.set_selected(idx);
            }
            return;
        }
        // The focused result is about to be hidden with its tab.
        self.park_focus();
        self.kind.set(kind);
        if !has_keyword {
            self.show_home();
            return;
        }
        self.show_tab(kind);
        if !self.tab(kind).ui().started.get() {
            self.load_page(kind);
        }
    }

    /// Refresh the submitted query, leaving any unsubmitted entry edits intact.
    pub fn refresh(self: &Rc<Self>) {
        if self.opening.get() {
            return;
        }
        if self.keyword.borrow().is_empty() {
            // Trending words are public, just as on first map.
            if !self.home.is_hot_loading() {
                self.park_focus();
                self.fetch_hot();
            }
        } else if self.logged_in.get() {
            self.on_filters_changed(self.kind.get());
        }
    }

    /// A filter change resets only its own tab and reloads it from page 1;
    /// late answers of the old query are dropped by the ticket.
    fn on_filters_changed(self: &Rc<Self>, kind: SearchKind) {
        if self.keyword.borrow().is_empty() {
            return;
        }
        if !self.require_login() {
            return;
        }
        if self.kind.get() == kind {
            self.park_focus();
        }
        self.tab(kind).reset();
        if self.kind.get() == kind {
            self.load_page(kind);
        }
        self.sync_spinners();
    }

    fn has_active_filters(&self, kind: SearchKind) -> bool {
        match kind {
            SearchKind::Video => [
                self.filters.video_order.selected(),
                self.filters.video_duration.selected(),
                self.filters.video_date.selected(),
                self.filters.video_zone.selected(),
            ]
            .into_iter()
            .any(|value| value != 0),
            SearchKind::User => [
                self.filters.user_order.selected(),
                self.filters.user_type.selected(),
            ]
            .into_iter()
            .any(|value| value != 0),
            SearchKind::Article => self.filters.article_order.selected() != 0,
            _ => false,
        }
    }

    fn clear_filters(self: &Rc<Self>, kind: SearchKind) {
        if !self.has_active_filters(kind) || !self.require_login() {
            return;
        }
        self.suppress_filters.set(true);
        let dropdowns: &[&gtk4::DropDown] = match kind {
            SearchKind::Video => &[
                &self.filters.video_order,
                &self.filters.video_duration,
                &self.filters.video_date,
                &self.filters.video_zone,
            ],
            SearchKind::User => &[&self.filters.user_order, &self.filters.user_type],
            SearchKind::Article => &[&self.filters.article_order],
            _ => &[],
        };
        for dropdown in dropdowns {
            dropdown.set_selected(0);
        }
        self.suppress_filters.set(false);
        self.on_filters_changed(kind);
    }

    fn on_entry(self: &Rc<Self>) {
        self.close_suggest();
        let input = self.entry.text().trim().to_string();
        if input.is_empty() {
            // Empty entry: the default word (the placeholder), if any.
            let word = self
                .default_word
                .borrow()
                .as_ref()
                .map(|w| w.keyword.clone());
            if let Some(word) = word {
                self.search_word(&word);
            }
            return;
        }
        match bili_api::parse_input(&input) {
            // Articles read anonymously, and a direct cv / link needs no
            // request here: open the reader without the login gate.
            Some(bili_api::ParsedInput::Article(article)) => {
                self.open_article(article);
                return;
            }
            // A short link entered while logged out is resolved anonymously
            // first: articles open directly, everything else still hits the
            // login gate.
            Some(bili_api::ParsedInput::ShortLink(url)) if !self.logged_in.get() => {
                self.start_resolve_short_link_logged_out(url);
                return;
            }
            // Video, live room, PGC, or a logged-in short link. Bare digits
            // are not a room (`parse_input`): they stay search terms.
            Some(_) => {
                if !self.require_login() {
                    return;
                }
                self.start_open(input);
                return;
            }
            None => {}
        }
        if !self.require_login() {
            return;
        }
        self.record_history(&input);
        self.run_keyword(input);
    }

    /// Search `word` as plain text in the current tab (history, trending,
    /// suggestion, default word): fill the entry, then the login gate,
    /// history and the search.
    fn search_word(self: &Rc<Self>, word: &str) {
        let word = word.trim();
        if word.is_empty() {
            return;
        }
        self.set_entry_text(word);
        self.close_suggest();
        if !self.require_login() {
            return;
        }
        self.record_history(word);
        self.run_keyword(word.to_owned());
    }

    /// Search `keyword` as plain text in the 综合 tab (tag click on the
    /// detail page). Never parsed as a BV / link; still behind the login
    /// gate. Fills the entry so the query is visible, and records history.
    pub fn search_keyword(self: &Rc<Self>, keyword: &str) {
        let keyword = keyword.trim();
        if keyword.is_empty() || !self.require_login() {
            return;
        }
        self.set_entry_text(keyword);
        self.close_suggest();
        if self.kind.get() != SearchKind::All {
            // Set the kind first: the chip's `toggled` then sees no change
            // and does not start a query of its own.
            self.kind.set(SearchKind::All);
            self.chip(SearchKind::All).set_active(true);
        }
        self.record_history(keyword);
        self.run_keyword(keyword.to_owned());
    }

    /// Programmatic entry text: no suggestion request for it; cursor at
    /// the end.
    fn set_entry_text(&self, text: &str) {
        if self.entry.text().as_str() == text {
            return;
        }
        self.suppress_suggest.set(true);
        self.entry.set_text(text);
        self.suppress_suggest.set(false);
        self.entry.set_position(-1);
    }

    /// New keyword: reset every tab, load only the visible one.
    fn run_keyword(self: &Rc<Self>, input: String) {
        self.close_suggest();
        self.keyword.replace(input);
        self.park_focus();
        self.reset_tabs();
        let kind = self.kind.get();
        self.show_tab(kind);
        self.load_page(kind);
    }

    /// Empty entry: drop results and return to the prompt on this same page.
    fn clear_query(&self) {
        if self.keyword.borrow().is_empty() {
            self.show_home();
            return;
        }
        self.keyword.borrow_mut().clear();
        self.park_focus();
        self.reset_tabs();
        self.show_home();
    }

    fn reset_tabs(&self) {
        for kind in SearchKind::ALL {
            self.tab(kind).reset();
        }
        self.sync_spinners();
    }

    fn on_activate_video(self: &Rc<Self>, kind: SearchKind, position: u32) {
        let object = self.tab(kind).ui().store.item(position);
        let Some(object) = object.and_downcast::<FeedObject>() else {
            return;
        };
        self.start_open(object.item().bvid.clone());
    }

    /// `vod::prepare_input_on` on tokio (video, live room, article, or a
    /// short link to any of them; an article goes straight to the shell);
    /// the results and filters stay inert and a header spinner
    /// runs until it settles. Success hands the prepared stream or room to
    /// the shell, which pushes the player / live page.
    fn start_open(self: &Rc<Self>, input: String) {
        self.close_suggest();
        if self.opening.replace(true) {
            return;
        }
        self.set_busy(true);
        let req = VodRequest::in_app(input);
        let ticket = self.open_gen.get();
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

    fn start_open_pgc(self: &Rc<Self>, intent: PgcRef) {
        self.close_suggest();
        if self.opening.replace(true) {
            return;
        }
        self.set_busy(true);
        let pref = vod::saved_preference();
        let ticket = self.open_gen.get();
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
        if self.open_gen.get() != ticket {
            return;
        }
        self.opening.set(false);
        self.set_busy(false);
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
                self.open_article(article);
                return;
            }
        };
        if let Err(e) = opened {
            tracing::error!(error = %e, "cannot open player page");
            self.toast(&format!("{e:#}"));
        }
    }

    fn start_resolve_short_link_logged_out(self: &Rc<Self>, url: String) {
        self.close_suggest();
        if self.opening.replace(true) {
            return;
        }
        self.set_busy(true);
        let ticket = self.open_gen.get();
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        let resolve_url = url.clone();
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.resolve(&resolve_url).await }).await;
            if let Some(this) = this.upgrade() {
                this.finish_resolve_short_link_logged_out(ticket, url, result);
            }
        });
    }

    fn finish_resolve_short_link_logged_out(
        self: &Rc<Self>,
        ticket: u64,
        url: String,
        result: std::result::Result<bili_api::Result<bili_api::Resolved>, tokio::task::JoinError>,
    ) {
        if self.open_gen.get() != ticket {
            return;
        }
        self.opening.set(false);
        self.set_busy(false);
        let resolved = match result {
            Ok(Ok(resolved)) => resolved,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, "short link resolve failed");
                self.toast(&format!("{e:#}"));
                return;
            }
            Err(e) => {
                tracing::warn!(error = %e, "short link resolve join failed");
                self.toast("后台任务失败");
                return;
            }
        };
        match resolved {
            bili_api::Resolved::Article(article) => self.open_article(article),
            bili_api::Resolved::Video(_)
            | bili_api::Resolved::Live(_)
            | bili_api::Resolved::Pgc(_) => {
                if self.require_login() {
                    self.start_open(url);
                }
            }
        }
    }

    fn open_article(&self, article: bili_api::ArticleRef) {
        // Bind first: the shell callback pushes a page.
        let handler = self.handlers.borrow().open_article.clone();
        match handler {
            Some(open) => open(article),
            None => tracing::error!("shell did not connect open_article"),
        }
    }

    fn set_busy(&self, busy: bool) {
        self.stack.set_sensitive(!busy);
        self.filter_bar.widget().set_sensitive(!busy);
        self.entry.set_sensitive(!busy);
        self.sync_spinners();
    }

    fn sync_spinners(&self) {
        let visible = self.stack.visible_child_name();
        let home_visible = self.shown.get() && visible.as_deref() == Some("home");
        self.home
            .set_hot_spinning(home_visible && self.home.is_hot_loading());
        for kind in SearchKind::ALL {
            let tab = self.tab(kind);
            let active = self.shown.get()
                && visible.as_deref() == Some(kind.name())
                && tab.ui().stack.visible_child_name().as_deref() == Some("status")
                && tab.ui().loading()
                && tab.ui().store.n_items() == 0;
            if active {
                tab.ui().status_spinner.start();
            } else {
                tab.ui().status_spinner.stop();
            }
        }
        if self.shown.get() && self.opening.get() {
            self.spinner.set_visible(true);
            self.spinner.start();
        } else {
            self.spinner.stop();
            self.spinner.set_visible(false);
        }
    }

    fn require_login(&self) -> bool {
        if self.logged_in.get() {
            return true;
        }
        self.toast("搜索需要登录");
        false
    }

    /// Request the next page of `kind` (first show, scroll trigger, retry
    /// button, autofill).
    fn load_page(self: &Rc<Self>, kind: SearchKind) {
        if !self.logged_in.get() || self.offline {
            return;
        }
        let keyword = self.keyword.borrow().clone();
        if keyword.is_empty() {
            return;
        }
        let tab = self.tab(kind);
        let Some(ticket) = tab.begin_load() else {
            return;
        };
        tab.ui().started.set(true);
        if !tab.ui().has_content() {
            tab.ui().show_loading();
        }
        self.sync_spinners();
        tracing::debug!(tab = kind.name(), page = ticket.page, "search request");
        let client = self.client.clone();
        let page = ticket.page;
        match kind {
            SearchKind::All => self.fetch(
                kind,
                ticket,
                async move { client.search_all(&keyword, page).await },
                Self::land_all,
            ),
            SearchKind::Video => {
                let filter = self.video_filter();
                self.fetch(
                    kind,
                    ticket,
                    async move { client.search_videos(&keyword, page, &filter).await },
                    |this, ticket, page| {
                        this.land(
                            SearchKind::Video,
                            this.video.merge(ticket, page, feed_object),
                        )
                    },
                )
            }
            SearchKind::User => {
                let order = pick(&USER_ORDERS, self.filters.user_order.selected());
                let user_type = pick(&USER_TYPES, self.filters.user_type.selected());
                self.fetch(
                    kind,
                    ticket,
                    async move { client.search_users(&keyword, page, order, user_type).await },
                    |this, ticket, page| {
                        this.land(
                            SearchKind::User,
                            this.user.merge(ticket, page, UserObject::new),
                        )
                    },
                )
            }
            SearchKind::Live => self.fetch(
                kind,
                ticket,
                async move { client.search_live_rooms(&keyword, page).await },
                |this, ticket, page| {
                    this.land(
                        SearchKind::Live,
                        this.live.merge(ticket, page, LiveRoomObject::new),
                    )
                },
            ),
            SearchKind::LiveUser => self.fetch(
                kind,
                ticket,
                async move { client.search_live_users(&keyword, page).await },
                |this, ticket, page| {
                    this.land(
                        SearchKind::LiveUser,
                        this.live_user.merge(ticket, page, LiveUserObject::new),
                    )
                },
            ),
            SearchKind::Article => {
                let order = pick(&ARTICLE_ORDERS, self.filters.article_order.selected());
                self.fetch(
                    kind,
                    ticket,
                    async move { client.search_articles(&keyword, page, order).await },
                    |this, ticket, page| {
                        this.land(
                            SearchKind::Article,
                            this.article.merge(ticket, page, ArticleObject::new),
                        )
                    },
                )
            }
            SearchKind::Bangumi => self.fetch(
                kind,
                ticket,
                async move { client.search_pgc_bangumi(&keyword, page).await },
                |this, ticket, page| {
                    this.land(
                        SearchKind::Bangumi,
                        this.bangumi.merge(ticket, page, PgcSearchObject::new),
                    )
                },
            ),
            SearchKind::Cinema => self.fetch(
                kind,
                ticket,
                async move { client.search_pgc_ft(&keyword, page).await },
                |this, ticket, page| {
                    this.land(
                        SearchKind::Cinema,
                        this.cinema.merge(ticket, page, PgcSearchObject::new),
                    )
                },
            ),
        }
    }

    /// Video tab filters; the date window is computed now (request time).
    fn video_filter(&self) -> VideoFilter {
        let f = &self.filters;
        let (now, offset) = local_now();
        VideoFilter {
            order: pick(&VIDEO_ORDERS, f.video_order.selected()),
            duration: pick(&VIDEO_DURATIONS, f.video_duration.selected()),
            pubtime: pubtime_window(pick(&VIDEO_DATES, f.video_date.selected()), now, offset),
            tids: pick(&VIDEO_ZONES, f.video_zone.selected()),
        }
    }

    /// Run `request` on tokio and hand the answer to `land` (success) or
    /// [`Self::on_failed`] on the main thread.
    fn fetch<R, Fut>(
        self: &Rc<Self>,
        kind: SearchKind,
        ticket: PageTicket,
        request: Fut,
        land: fn(&Rc<Self>, PageTicket, R),
    ) where
        Fut: Future<Output = bili_api::Result<R>> + Send + 'static,
        R: Send + 'static,
    {
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(request).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(page)) => land(&this, ticket, page),
                Ok(Err(e)) => {
                    let message = match e {
                        bili_api::Error::RiskVerification { .. } => {
                            "触发 B 站风控，请稍后再试".to_owned()
                        }
                        e => e.to_string(),
                    };
                    this.on_failed(kind, ticket, &message);
                }
                Err(e) => this.on_failed(kind, ticket, &format!("search join: {e}")),
            }
        });
    }

    /// 综合 page: the best-match UP card comes from page 1 only (every page
    /// repeats it).
    fn land_all(self: &Rc<Self>, ticket: PageTicket, mut page: AllSearchPage) {
        let top_user = page.top_user.take();
        let merged = self.all.merge(ticket, page, feed_object);
        if merged.is_some()
            && ticket.page == 1
            && let Some(user) = top_user
        {
            self.show_top_user(user);
        }
        self.land(SearchKind::All, merged);
    }

    fn show_top_user(self: &Rc<Self>, user: UserSearchItem) {
        let Some(row) = &self.all.ui.top_row else {
            return;
        };
        if self.kind.get() == SearchKind::All {
            self.park_focus();
        }
        self.all.ui.clear_top_row();
        let card = SearchUpCard::new(user, &self.cache);
        if let Some(hooks) = &self.tab_open {
            card.set_tab_open(hooks.clone());
        }
        card.set_narrow(self.up_narrow.get());
        {
            let handlers = Rc::clone(&self.handlers);
            card.connect_space_activated(move |_, mid, name| {
                let open = handlers.borrow().open_space.clone();
                if let Some(open) = open {
                    open(mid, name.to_owned());
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            card.connect_video_activated(move |_, bvid| {
                if let Some(this) = this.upgrade() {
                    this.start_open(bvid.to_owned());
                }
            });
        }
        row.append(&card);
        self.all.ui.show_top_row();
    }

    /// Shared tail of every landed page (`merged` is `None` for a stale
    /// answer): show the list or the empty state, then check autofill.
    fn land(self: &Rc<Self>, kind: SearchKind, merged: Option<()>) {
        if merged.is_none() {
            return; // reset happened mid-flight
        }
        let tab = self.tab(kind);
        tab.ui().set_end(tab.end(), tab.ui().has_content());
        if tab.ui().has_content() {
            tab.ui().show_list();
        } else if tab.end() {
            tab.ui().show_empty(self.has_active_filters(kind));
            self.sync_spinners();
            return;
        } else {
            // Still nothing to show (an all-duplicate or empty batch that
            // did not end the list): the status page has no viewport to
            // measure, so pull the next page directly; the duplicate
            // streak bounds the chain.
            self.load_page(kind);
            return;
        }
        self.sync_spinners();
        // A grid shorter than the viewport never fires `value-changed`; the
        // next page is pulled once layout has updated the adjustment. An
        // all-duplicate batch (not ended yet) keeps the chain going the
        // same way until the streak decides.
        if tab.can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short(kind);
                }
            });
        }
    }

    /// Pull the next page of the visible tab while its content does not
    /// fill the viewport.
    fn autofill_if_short(self: &Rc<Self>, kind: SearchKind) {
        if self.kind.get() != kind || self.keyword.borrow().is_empty() {
            return;
        }
        let tab = self.tab(kind);
        let adj = &tab.ui().vadj;
        if tab.ui().started.get()
            && tab.ui().has_content()
            && tab.can_autofill()
            && content_shorter_than_viewport(adj.upper(), adj.page_size())
        {
            self.load_page(kind);
        }
    }

    fn on_failed(self: &Rc<Self>, kind: SearchKind, ticket: PageTicket, message: &str) {
        let tab = self.tab(kind);
        if !tab.failed(ticket) {
            return;
        }
        if tab.ui().has_content() {
            self.toast(message);
        } else {
            tab.ui().show_failed(message);
        }
        self.sync_spinners();
    }

    fn on_scroll(self: &Rc<Self>, kind: SearchKind) {
        // Bind the decision first: `load_page` borrows the model again, and
        // a borrow held across the call would panic (see widgets spec).
        let should_load = self.tab(kind).scroll_should_load();
        if should_load {
            self.load_page(kind);
        }
    }

    /// Focus the search entry when entering or re-selecting Search.
    /// Existing text is selected so typing immediately replaces it; an empty
    /// entry parks the cursor at the end. Unmapped entries defer once to idle.
    pub fn focus_entry(self: &Rc<Self>) {
        if self.entry.is_mapped() {
            self.apply_entry_focus();
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(this) = weak.upgrade()
                && this.shown.get()
                && this.entry.is_mapped()
            {
                this.apply_entry_focus();
            }
        });
    }

    fn apply_entry_focus(&self) {
        if !self.entry.is_sensitive() {
            return;
        }
        self.entry.grab_focus();
        if !self.entry.text().is_empty() {
            self.entry.select_region(0, -1);
        } else {
            self.entry.set_position(-1);
        }
    }

    /// Results are about to be hidden or cleared: a focused result would
    /// vanish with them and leave the window with no focus, and the next
    /// Tab would restart at the rail. Park focus on the entry instead, so
    /// one Tab enters the new results.
    fn park_focus(&self) {
        let focus = self.nav_page.root().and_then(|root| RootExt::focus(&root));
        if focus.is_some_and(|widget| widget.is_ancestor(&self.stack)) {
            self.entry.grab_focus();
            self.entry.set_position(-1);
        }
    }

    /// Show `kind`'s results and filters (keyword present).
    fn show_tab(&self, kind: SearchKind) {
        let owner = kind.filters_owner();
        for k in SearchKind::ALL {
            self.tab(k).ui().filters.set_visible(k == owner);
        }
        self.filter_bar.widget().set_visible(true);
        self.filter_bar.set_end_visible(matches!(
            owner,
            SearchKind::Video | SearchKind::User | SearchKind::Live | SearchKind::Article
        ));
        self.stack.set_visible_child_name(kind.name());
        self.sync_spinners();
    }

    /// Empty entry: history + trending.
    fn show_home(&self) {
        self.stack.set_visible_child_name("home");
        self.filter_bar.widget().set_visible(false);
        self.sync_spinners();
    }
}

impl Drop for SearchPage {
    fn drop(&mut self) {
        // Fields drop in order and the entry goes before the popup: take
        // the popover off the entry while both are alive.
        if self.suggest.popover().parent().is_some() {
            self.suggest.popover().unparent();
        }
    }
}

/// History, trending, default word and suggestions.
impl SearchPage {
    fn bind_words(self: &Rc<Self>) {
        {
            let this = Rc::downgrade(self);
            self.home.set_on_search(move |word| {
                if let Some(this) = this.upgrade() {
                    this.search_word(word);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.home.set_on_remove(move |word| {
                if let Some(this) = this.upgrade() {
                    this.edit_history(Edit::Remove(word.to_owned()));
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.home.clear_btn.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    // Focus sits on 清空, which hides with the block.
                    this.entry.grab_focus();
                    this.entry.set_position(-1);
                    this.clear_history_with_undo();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.home.hot_retry.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.fetch_hot();
                }
            });
        }
        {
            // Trending and the default word: once per session, when the
            // page is first shown (no login needed).
            let this = Rc::downgrade(self);
            self.nav_page.connect_map(move |_| {
                if let Some(this) = this.upgrade() {
                    this.shown.set(true);
                    this.sync_spinners();
                    if !this.words_requested.replace(true) {
                        this.fetch_hot();
                        this.fetch_default_word();
                    }
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.nav_page.connect_unmap(move |_| {
                if let Some(this) = this.upgrade() {
                    this.shown.set(false);
                    this.close_suggest();
                    this.sync_spinners();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.suggest.set_on_pick(move |word| {
                if let Some(this) = this.upgrade() {
                    this.search_word(word);
                }
            });
        }
        {
            let focus = gtk4::EventControllerFocus::new();
            let this = Rc::downgrade(self);
            focus.connect_leave(move |_| {
                if let Some(this) = this.upgrade() {
                    this.close_suggest();
                }
            });
            self.entry.add_controller(focus);
        }
        {
            // Capture: before the entry's text widget sees the key.
            let keys = gtk4::EventControllerKey::new();
            keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let this = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, state| match this.upgrade() {
                Some(this) => this.on_entry_key(key, state),
                None => glib::Propagation::Proceed,
            });
            self.entry.add_controller(keys);
        }
    }

    /// Up / Down move the suggestion selection, Enter searches the
    /// selected suggestion, Esc closes the list; everything else (and
    /// these keys while the list is closed) goes to the entry.
    fn on_entry_key(self: &Rc<Self>, key: gdk::Key, state: gdk::ModifierType) -> glib::Propagation {
        if !self.suggest.is_open() || !(state & gtk4::accelerator_get_default_mod_mask()).is_empty()
        {
            return glib::Propagation::Proceed;
        }
        match key {
            gdk::Key::Up | gdk::Key::KP_Up => self.suggest.move_selection(-1),
            gdk::Key::Down | gdk::Key::KP_Down => self.suggest.move_selection(1),
            gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::ISO_Enter => {
                let Some(word) = self.suggest.selected() else {
                    // Nothing selected: the entry's own `activate`.
                    return glib::Propagation::Proceed;
                };
                self.search_word(&word);
            }
            gdk::Key::Escape => self.close_suggest(),
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    /// Record a searched keyword (passed the login gate; never a BV / link
    /// opened directly).
    fn record_history(&self, word: &str) {
        self.edit_history(Edit::Push(word.to_owned()));
    }

    /// Apply one edit; while the file is still loading it is also kept for
    /// replay and not saved.
    fn edit_history(&self, edit: Edit) {
        let changed = self.history.borrow_mut().apply(&edit);
        if !changed {
            return;
        }
        let loading = {
            let mut pending = self.history_pending.borrow_mut();
            match pending.as_mut() {
                Some(edits) => {
                    edits.push(edit);
                    true
                }
                None => false,
            }
        };
        if loading {
            let words = self.history.borrow().words().to_vec();
            self.home.set_history(&words);
        } else {
            self.history_changed();
        }
    }

    fn clear_history_with_undo(self: &Rc<Self>) {
        let words = self.history.borrow().words().to_vec();
        if words.is_empty() {
            return;
        }
        self.history.borrow_mut().clear();
        if let Some(edits) = self.history_pending.borrow_mut().as_mut() {
            edits.push(Edit::Clear);
        }
        self.home.set_history(&[]);
        let key = search_history::next_seq();
        self.pending_history_clears.borrow_mut().insert(key);
        let pending = crate::toasts::PendingRemoval::new(&self.pending_history_clears, key);
        let page = Rc::downgrade(self);
        let history = Rc::clone(&self.history);
        let path = self.history_path.clone();
        let on_undo = {
            let page = page.clone();
            let pending = Rc::clone(&pending);
            move || {
                pending.finish();
                if let Some(page) = page.upgrade() {
                    page.history.borrow_mut().restore_older(&words);
                    if let Some(edits) = page.history_pending.borrow_mut().as_mut() {
                        let current = page.history.borrow().words().to_vec();
                        edits.push(Edit::Clear);
                        edits.extend(current.into_iter().rev().map(Edit::Push));
                    }
                    page.history_changed();
                }
            }
        };
        let on_commit = move || {
            pending.finish();
            if let Some(page) = page.upgrade() {
                page.history_changed();
            } else if let Some(path) = path {
                let snapshot = history.borrow().clone();
                let seq = search_history::next_seq();
                runtime::spawn_blocking(move || {
                    if let Err(e) = search_history::save(&path, &snapshot, seq) {
                        tracing::warn!(error = %e, "search history save failed");
                    }
                });
            }
        };
        crate::toasts::show_with_undo(&self.toasts, "已清空搜索历史", "撤销", on_undo, on_commit);
    }

    /// Read the file on the blocking pool, then replay the edits made in
    /// the meantime on top of it (saving if they changed it).
    fn load_history(self: &Rc<Self>) {
        let Some(path) = self.history_path.clone() else {
            return;
        };
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let loaded = runtime::spawn_blocking(move || search_history::load(&path))
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!(error = %e, "search history load join failed");
                    SearchHistory::default()
                });
            if let Some(this) = this.upgrade() {
                this.history_loaded(loaded);
            }
        });
    }

    fn history_loaded(&self, mut loaded: SearchHistory) {
        let Some(edits) = self.history_pending.borrow_mut().take() else {
            return;
        };
        let changed = edits.iter().fold(false, |acc, e| loaded.apply(e) | acc);
        self.history.replace(loaded);
        if changed {
            self.history_changed();
        } else {
            let words = self.history.borrow().words().to_vec();
            self.home.set_history(&words);
        }
    }

    /// Refresh the history block and save a snapshot on the blocking pool.
    fn history_changed(&self) {
        let snapshot = self.history.borrow().clone();
        self.home.set_history(snapshot.words());
        if !self.pending_history_clears.borrow().is_empty() {
            return;
        }
        let Some(path) = self.history_path.clone() else {
            return;
        };
        let seq = search_history::next_seq();
        runtime::spawn_blocking(move || {
            if let Err(e) = search_history::save(&path, &snapshot, seq) {
                tracing::warn!(error = %e, "search history save failed");
            }
        });
    }

    fn fetch_hot(self: &Rc<Self>) {
        if self.offline {
            return;
        }
        self.home.hot_loading();
        self.sync_spinners();
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.search_hot(HOT_LIMIT).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(words)) if !words.is_empty() => {
                    let n = usize::try_from(HOT_LIMIT).unwrap_or(10);
                    this.home.set_hot(&words[..words.len().min(n)]);
                    this.sync_spinners();
                }
                Ok(Ok(_)) => {
                    tracing::debug!("hot words empty");
                    this.home.hot_failed();
                    this.sync_spinners();
                }
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "hot words failed");
                    this.home.hot_failed();
                    this.sync_spinners();
                }
                Err(e) => {
                    tracing::debug!(error = %e, "hot words join failed");
                    this.home.hot_failed();
                    this.sync_spinners();
                }
            }
        });
    }

    /// Placeholder + empty-Enter word; failure keeps the stock placeholder.
    fn fetch_default_word(self: &Rc<Self>) {
        if self.offline {
            return;
        }
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.search_default_word().await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(Some(word))) => {
                    this.entry.set_placeholder_text(Some(&word.show_name));
                    this.default_word.replace(Some(word));
                }
                Ok(Ok(None)) => tracing::debug!("no default search word"),
                Ok(Err(e)) => tracing::debug!(error = %e, "default search word failed"),
                Err(e) => tracing::debug!(error = %e, "default search word join failed"),
            }
        });
    }

    /// The entry wants suggestions for `term` (`None`: close the list).
    fn want_suggest(self: &Rc<Self>, term: Option<String>) {
        if term.is_none() {
            self.suggest.hide();
        }
        let send = self.throttle.borrow_mut().want(term);
        if let Some(term) = send {
            self.request_suggest(term);
        }
    }

    fn close_suggest(&self) {
        let _ = self.throttle.borrow_mut().want(None);
        self.suggest.hide();
    }

    /// One suggestion request (the throttle has counted it in flight).
    /// Logs only the term's length.
    fn request_suggest(self: &Rc<Self>, term: String) {
        if self.offline {
            // Settle the throttle as a failure so it never sticks.
            let _ = self.throttle.borrow_mut().landed(&term);
            return;
        }
        tracing::debug!(chars = term.chars().count(), "search suggest request");
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let sent = term.clone();
            let result = runtime::spawn(async move { client.search_suggest(&sent).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            // Bind first: `show_suggestions` / `request_suggest` borrow the
            // throttle again.
            let landed = this.throttle.borrow_mut().landed(&term);
            match landed {
                Landed::Drop => tracing::debug!("suggestions closed, dropped"),
                Landed::Resend(next) => {
                    tracing::debug!("input changed, suggestions dropped");
                    this.request_suggest(next);
                }
                Landed::Show => match result {
                    Ok(Ok(list)) => this.show_suggestions(&list),
                    Ok(Err(e)) => {
                        tracing::debug!(error = %e, "search suggest failed");
                        this.suggest.hide();
                    }
                    Err(e) => {
                        tracing::debug!(error = %e, "search suggest join failed");
                        this.suggest.hide();
                    }
                },
            }
        });
    }

    /// Show `list` under the entry while it still has focus and is usable;
    /// an empty list closes it.
    fn show_suggestions(&self, list: &[bili_api::Suggestion]) {
        tracing::debug!(n = list.len(), "search suggestions");
        if !self.entry_contains_focus() || !self.entry.is_sensitive() {
            self.suggest.hide();
            return;
        }
        self.suggest.show(list, self.entry.width() - 8);
    }

    /// Focus is inside the entry (its text child holds it).
    fn entry_contains_focus(&self) -> bool {
        self.entry
            .root()
            .and_then(|root| RootExt::focus(&root))
            .is_some_and(|f| {
                f == *self.entry.upcast_ref::<gtk4::Widget>() || f.is_ancestor(&self.entry)
            })
    }
}

fn feed_object(item: SearchItem) -> FeedObject {
    FeedObject::new(item.into_feed_item())
}

/// Wide horizontal [`UserCard`] grid (user / live-user search): one or two
/// columns, never the 6-way video grid. Activation is connected by the page.
fn build_user_card_grid(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    bind: fn(&UserCard, &glib::Object, &Rc<CoverCache>),
) -> gtk4::GridView {
    let selection = gtk4::NoSelection::new(Some(items.clone()));
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        list_item.set_child(Some(&UserCard::new()));
    });
    {
        let cache = Rc::clone(cache);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let Some(card) = list_item.child().and_downcast::<UserCard>() else {
                return;
            };
            if let Some(item) = list_item.item() {
                bind(&card, &item, &cache);
            }
        });
    }
    factory.connect_unbind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        if let Some(card) = list_item.child().and_downcast::<UserCard>() {
            card.unbind();
        }
    });
    // Wide horizontal cards: one or two columns, never the 6-way video grid.
    // The feed-grid class clears libadwaita's child padding / hover fill;
    // the card draws hover and focus itself.
    let grid = gtk4::GridView::new(Some(selection), Some(factory));
    grid.add_css_class(FEED_GRID);
    grid.set_margin_start(24);
    grid.set_margin_end(24);
    grid.set_margin_top(8);
    grid.set_min_columns(1);
    grid.set_max_columns(2);
    grid.set_hexpand(true);
    grid.set_vexpand(true);
    grid.set_single_click_activate(true);
    grid
}

/// `GridView` of [`SearchResultCard`]s (live rooms, articles) with the feed
/// grid's cell styling and column rule; `bind` fills a card from the item.
/// Activation is connected by the page.
pub(crate) fn build_result_grid(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    bind: fn(&SearchResultCard, &glib::Object, &Rc<CoverCache>),
) -> gtk4::GridView {
    build_result_grid_with_tab_open(items, cache, bind, None)
}

/// [`build_result_grid`] with optional cross-window tab-open menu & middle-click
/// (used for live-room grids; article grids pass `None`).
pub(crate) fn build_result_grid_with_tab_open(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    bind: fn(&SearchResultCard, &glib::Object, &Rc<CoverCache>),
    tab_open: Option<TabOpenHooks>,
) -> gtk4::GridView {
    let selection = gtk4::NoSelection::new(Some(items.clone()));
    let has_tab_open = tab_open.is_some();
    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(move |_, object| {
        if let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() {
            let card = SearchResultCard::new();
            if let Some(hooks) = tab_open.as_ref() {
                card.set_tab_open(hooks.clone());
            }
            list_item.set_child(Some(&card));
        }
    });
    {
        let cache = Rc::clone(cache);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let Some(card) = list_item.child().and_downcast::<SearchResultCard>() else {
                return;
            };
            if let Some(item) = list_item.item() {
                bind(&card, &item, &cache);
            }
        });
    }
    factory.connect_unbind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        if let Some(card) = list_item.child().and_downcast::<SearchResultCard>() {
            card.unbind();
        }
    });
    let grid = gtk4::GridView::new(Some(selection), Some(factory));
    grid.add_css_class(FEED_GRID);
    grid.set_margin_start(24);
    grid.set_margin_end(24);
    grid.set_margin_top(8);
    grid.set_min_columns(1);
    grid.set_max_columns(6);
    grid.set_single_click_activate(true);
    grid.set_hexpand(true);
    grid.set_vexpand(true);
    if has_tab_open {
        crate::tab_open::install_grid_menu_keys::<SearchResultCard>(&grid, |card| {
            card.popup_menu(None)
        });
    }
    grid
}

fn dropdown(items: &[&str]) -> gtk4::DropDown {
    let w = gtk4::DropDown::from_strings(items);
    w.set_valign(gtk4::Align::Center);
    w
}

/// One tab's filter groups ("label + dropdown" each) in a row.
fn filter_row(groups: &[(&str, &gtk4::DropDown)]) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    for (_, dd) in groups {
        crate::widgets::filter_bar::style_dropdown(dd);
        row.append(*dd);
    }
    row
}

#[cfg(test)]
mod tests {
    use super::model::tests::{item, user};
    use super::*;

    // Needs a display: GTK may only be initialised on one thread per process.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn search_focus_widget_checks() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        refresh_preserves_entry_and_hidden_results();
        tab_reaches_user_results_after_focused_video_cell_is_hidden();
        switching_tabs_parks_focus_on_the_entry();
        new_keyword_parks_focus_from_the_up_card();
        up_card_collapses_outside_the_virtualized_grid();
        switching_back_keeps_the_list();
        history_records_searches_and_shows_on_empty_entry();
        suggestions_keep_focus_and_pick();
        live_type_switches_between_rooms_and_users_keeping_both_lists();
        pgc_tabs_keep_lists_park_focus_and_reset_for_identity();
        identity_reset_returns_to_a_fresh_page();
        entry_width_520_at_1280_and_shrinks_at_480();
        breakpoints_cascade_up_card_filter_bar_and_user_columns();
        hot_list_is_ranked_and_top_three_accented();
        empty_state_clear_filters_button_resets_and_reloads();
        hidden_tab_and_hot_spinners_stay_stopped_when_not_visible();
        logged_out_short_link_resolves_article_gates_video_and_handles_reset();
        focus_entry_selects_text_and_respects_sensitivity();
    }

    fn spin(n: usize) {
        let ctx = glib::MainContext::default();
        for _ in 0..n {
            ctx.iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn focus_in(win: &gtk4::Window, ancestor: &impl IsA<gtk4::Widget>) -> bool {
        GtkWindowExt::focus(win)
            .is_some_and(|f| f == *ancestor.upcast_ref() || f.is_ancestor(ancestor))
    }

    /// A search page in a window wired like the shell, keyword `k`, no
    /// network (logged out: `load_page` never sends).
    fn page_in_window() -> (Rc<SearchPage>, gtk4::Window) {
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let env = PageEnv {
            history_path: None,
            offline: true,
        };
        let page = SearchPage::with_env(client, cache, adw::ToastOverlay::new(), "", env, None);
        let nav = adw::NavigationView::new();
        nav.set_hexpand(true);
        nav.add(&page.nav_page);
        // Stands in for the rail: the first focusable widget in the window.
        let shell = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        shell.append(&gtk4::Button::with_label("rail"));
        shell.append(&nav);
        let win = gtk4::Window::builder()
            .default_width(1200)
            .default_height(700)
            .child(&shell)
            .build();
        crate::app_window::reset_stale_focus_chain(&win);
        win.present();
        spin(200);
        page.keyword.replace("k".to_owned());
        (page, win)
    }

    /// Land six video results in `kind`'s tab (All / Video) and show it.
    fn land_videos(page: &Rc<SearchPage>, kind: SearchKind) {
        page.kind.set(kind);
        page.show_tab(kind);
        page.tab(kind).ui().started.set(true);
        let videos = (0..6).map(|i| item(&format!("BV{i}"))).collect();
        match kind {
            SearchKind::All => {
                let ticket = page.all.begin_load().expect("ticket");
                page.land_all(
                    ticket,
                    AllSearchPage {
                        top_user: Some(user(1)),
                        videos,
                        end: false,
                    },
                );
            }
            _ => {
                let ticket = page.video.begin_load().expect("ticket");
                let merged = page.video.merge(
                    ticket,
                    bili_api::SearchPage {
                        items: videos,
                        page: 1,
                    },
                    feed_object,
                );
                page.land(SearchKind::Video, merged);
            }
        }
        spin(100);
    }

    fn refresh_preserves_entry_and_hidden_results() {
        let (page, win) = page_in_window();
        land_videos(&page, SearchKind::All);
        land_videos(&page, SearchKind::Video);
        page.set_entry_text("unfinished");
        page.entry.grab_focus();
        page.refresh();
        assert_eq!(page.video.ui.store.n_items(), 6, "guest");
        page.set_logged_in(true);
        page.opening.set(true);
        page.refresh();
        assert_eq!(page.video.ui.store.n_items(), 6, "busy");
        page.opening.set(false);
        page.refresh();
        assert_eq!(page.video.ui.store.n_items(), 0);
        assert_eq!(page.all.ui.store.n_items(), 6);
        assert_eq!(page.kind.get(), SearchKind::Video);
        assert_eq!(&*page.keyword.borrow(), "k");
        assert_eq!(page.entry.text().as_str(), "unfinished");
        assert!(page.entry_contains_focus());
        win.destroy();
    }

    fn page_with_focused_video_cell() -> (Rc<SearchPage>, gtk4::Window) {
        let (page, win) = page_in_window();
        land_videos(&page, SearchKind::Video);
        page.video.ui.grid.first_child().expect("cell").grab_focus();
        spin(20);
        assert!(focus_in(&win, &page.video.ui.grid));
        (page, win)
    }

    /// Switch to users the way `on_kind_changed` does, minus the network:
    /// `park` says whether the page parks focus first.
    fn switch_to_users(page: &Rc<SearchPage>, park: bool) {
        if park {
            page.park_focus();
        }
        page.kind.set(SearchKind::User);
        page.show_tab(SearchKind::User);
        page.user.ui.show_loading();
        spin(40);
    }

    fn land_users(page: &Rc<SearchPage>) {
        let ticket = page.user.begin_load().expect("ticket");
        let items = (0..6).map(user).collect();
        let merged = page.user.merge(
            ticket,
            bili_api::UserSearchPage {
                items,
                num_pages: 1,
            },
            UserObject::new,
        );
        page.land(SearchKind::User, merged);
        spin(100);
    }

    /// Tab forward once, then on through the filter bar (its dropdowns
    /// sit between the entry and the results).
    fn tab_past_filters(page: &Rc<SearchPage>, win: &gtk4::Window) {
        for _ in 0..8 {
            win.child_focus(gtk4::DirectionType::TabForward);
            spin(30);
            if !focus_in(win, page.filter_bar.widget()) {
                return;
            }
        }
    }

    fn tab_reaches_user_results_after_focused_video_cell_is_hidden() {
        let (page, win) = page_with_focused_video_cell();
        // No parking: the hidden cell leaves a stale focus-child chain.
        switch_to_users(&page, false);
        land_users(&page);

        page.entry.grab_focus();
        spin(20);
        tab_past_filters(&page, &win);
        assert!(
            focus_in(&win, &page.user.ui.grid),
            "Tab from the entry enters the user results"
        );
        win.close();
    }

    fn switching_tabs_parks_focus_on_the_entry() {
        let (page, win) = page_with_focused_video_cell();
        switch_to_users(&page, true);
        assert!(
            focus_in(&win, &page.entry),
            "focus waits on the entry, not the rail"
        );
        land_users(&page);
        tab_past_filters(&page, &win);
        assert!(
            focus_in(&win, &page.user.ui.grid),
            "one Tab enters the new results"
        );
        win.close();
    }

    fn new_keyword_parks_focus_from_the_up_card() {
        let (page, win) = page_in_window();
        land_videos(&page, SearchKind::All);
        let card = page
            .all
            .ui
            .top_row
            .as_ref()
            .and_then(|row| row.first_child())
            .and_downcast::<SearchUpCard>()
            .expect("page 1 shows the UP card");
        card.header().grab_focus();
        spin(20);
        assert!(focus_in(&win, &card));
        // New keyword (logged out: nothing is sent, the tabs still reset).
        page.run_keyword("k2".to_owned());
        spin(20);
        assert!(
            page.all
                .ui
                .top_row
                .as_ref()
                .unwrap()
                .first_child()
                .is_none(),
            "reset drops the card"
        );
        assert!(focus_in(&win, &page.entry), "cleared card parks focus");
        // A second page never re-adds the card.
        let ticket = page.all.begin_load().expect("ticket");
        page.land_all(
            ticket,
            AllSearchPage {
                top_user: Some(user(1)),
                videos: vec![item("BVx")],
                end: false,
            },
        );
        let ticket = page.all.begin_load().expect("ticket");
        assert_eq!(ticket.page, 2);
        page.land_all(
            ticket,
            AllSearchPage {
                top_user: Some(user(2)),
                videos: vec![item("BVy")],
                end: false,
            },
        );
        let row = page.all.ui.top_row.as_ref().unwrap();
        assert!(row.first_child().is_some());
        assert_eq!(row.first_child(), row.last_child(), "one card only");
        win.close();
    }

    fn up_card_collapses_outside_the_virtualized_grid() {
        let (page, win) = page_in_window();
        page.kind.set(SearchKind::All);
        page.show_tab(SearchKind::All);
        page.all.ui.started.set(true);
        let ticket = page.all.begin_load().expect("ticket");
        page.land_all(
            ticket,
            AllSearchPage {
                top_user: Some(user(1)),
                videos: (0..300).map(|i| item(&format!("BV{i}"))).collect(),
                end: false,
            },
        );
        spin(100);
        let ui = &page.all.ui;
        assert!(
            ui.grid
                .parent()
                .and_downcast::<gtk4::ScrolledWindow>()
                .is_some(),
            "the 综合 grid is the scroller's direct child"
        );
        let built = std::iter::successors(ui.grid.first_child(), |w| w.next_sibling())
            .filter(|w| w.is_mapped())
            .count();
        assert!(
            built < 150,
            "virtualized: {built} cells built for 300 items"
        );
        let revealer = ui.top_revealer.as_ref().expect("revealer");
        assert!(revealer.is_visible() && revealer.reveals_child());
        assert!(ui.vadj.upper() - ui.vadj.page_size() > 100.0, "scrollable");
        let card = ui
            .top_row
            .as_ref()
            .and_then(|row| row.first_child())
            .and_downcast::<SearchUpCard>()
            .expect("card");

        ui.vadj.set_value(30.0);
        assert!(revealer.reveals_child(), "≤ 48 px keeps it");
        ui.vadj.set_value(100.0);
        assert!(!revealer.reveals_child(), "past 48 px hides the whole card");
        ui.vadj.set_value(20.0);
        assert!(!revealer.reveals_child(), "hysteresis until the top");
        ui.vadj.set_value(0.0);
        assert!(revealer.reveals_child(), "back at 0 reveals");
        spin(60);

        // Focus inside the card keeps it open.
        card.header().grab_focus();
        spin(20);
        assert!(focus_in(&win, &card));
        ui.vadj.set_value(100.0);
        assert!(revealer.reveals_child(), "focus within never collapses");

        // Moving focus out lets scroll hide it completely again.
        page.entry.grab_focus();
        spin(10);
        ui.vadj.set_value(0.0);
        ui.vadj.set_value(100.0);
        assert!(!revealer.reveals_child());

        // A new keyword resets it to revealed; no UP hides it entirely.
        page.run_keyword("k2".to_owned());
        spin(20);
        assert!(revealer.reveals_child() && !revealer.is_visible());
        win.close();
    }

    fn switching_back_keeps_the_list() {
        let (page, win) = page_in_window();
        page.set_logged_in(false);
        land_videos(&page, SearchKind::All);
        assert!(page.all.ui.started.get());
        let n = page.all.ui.store.n_items();
        // Video tab never requested: logged out, the switch snaps back.
        page.chip(SearchKind::Video).set_active(true);
        spin(10);
        assert_eq!(page.kind.get(), SearchKind::All, "login gate snaps back");
        assert!(page.chip(SearchKind::All).is_active());
        // Tabs already requested switch without the gate and keep items.
        page.video.ui.started.set(true);
        page.chip(SearchKind::Video).set_active(true);
        spin(10);
        assert_eq!(page.kind.get(), SearchKind::Video);
        page.chip(SearchKind::All).set_active(true);
        spin(10);
        assert_eq!(page.kind.get(), SearchKind::All);
        assert_eq!(page.all.ui.store.n_items(), n, "list kept");
        assert_eq!(
            page.stack.visible_child_name().as_deref(),
            Some("all"),
            "tab shown"
        );
        win.close();
    }

    fn live_type_switches_between_rooms_and_users_keeping_both_lists() {
        let (page, win) = page_in_window();
        page.live.ui.started.set(true);
        let room_ticket = page.live.begin_load().expect("room ticket");
        let room_merged = page.live.merge(
            room_ticket,
            bili_api::LiveRoomPage {
                items: vec![LiveRoomItem {
                    room_id: 23_232_888,
                    uid: 1001,
                    uname: "房间主播".into(),
                    title: "直播间".into(),
                    cover: String::new(),
                    area: "英雄联盟".into(),
                    online: 200,
                    face: String::new(),
                }],
                num_pages: 1,
            },
            LiveRoomObject::new,
        );
        page.land(SearchKind::Live, room_merged);
        page.chip(SearchKind::Live).set_active(true);
        spin(20);
        assert_eq!(page.kind.get(), SearchKind::Live);
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("live"));
        assert!(page.live.ui.filters.is_visible());

        // Logged out with live_user never started: switching live_type snaps back.
        page.set_logged_in(false);
        page.filters.live_type.set_selected(1);
        spin(10);
        assert_eq!(page.kind.get(), SearchKind::Live);
        assert_eq!(page.filters.live_type.selected(), 0);

        // Once started (or logged in), switching to 主播 shows live_user while
        // keeping live's filter row visible, and switching back retains both lists.
        page.live_user.ui.started.set(true);
        page.filters.live_type.set_selected(1);
        spin(20);
        assert_eq!(page.kind.get(), SearchKind::LiveUser);
        assert_eq!(
            page.stack.visible_child_name().as_deref(),
            Some("live_user")
        );
        assert!(
            page.live.ui.filters.is_visible(),
            "live_user borrows live's filter row"
        );
        let user_ticket = page.live_user.begin_load().expect("user ticket");
        let user_merged = page.live_user.merge(
            user_ticket,
            bili_api::LiveUserPage {
                items: vec![LiveUserItem {
                    uid: 1002,
                    uname: "主播A".into(),
                    face: String::new(),
                    room_id: 99,
                    is_live: true,
                    attentions: 5000,
                    area: "英雄联盟".into(),
                }],
                num_pages: 1,
            },
            LiveUserObject::new,
        );
        page.land(SearchKind::LiveUser, user_merged);
        spin(20);
        assert_eq!(page.live_user.ui.store.n_items(), 1);
        assert_eq!(page.live.ui.store.n_items(), 1);

        page.filters.live_type.set_selected(0);
        spin(20);
        assert_eq!(page.kind.get(), SearchKind::Live);
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("live"));
        assert_eq!(page.live.ui.store.n_items(), 1);
        assert_eq!(page.live_user.ui.store.n_items(), 1);
        win.close();
    }

    fn pgc_tabs_keep_lists_park_focus_and_reset_for_identity() {
        let (page, win) = page_in_window();
        let pgc_item = |season_id, title: &str| PgcSearchItem {
            season_id,
            media_id: season_id + 100,
            season_type: 1,
            season_type_name: "番剧".into(),
            title: title.into(),
            cover: String::new(),
            areas: "日本".into(),
            styles: "奇幻".into(),
            index_show: "全12话".into(),
            desc: String::new(),
            pubtime: 0,
            fix_pubtime_str: String::new(),
            badge: String::new(),
            score: Some(9.2),
            ep_size: 12,
        };
        page.bangumi.ui.started.set(true);
        let b_ticket = page.bangumi.begin_load().expect("bangumi ticket");
        let b_merged = page.bangumi.merge(
            b_ticket,
            bili_api::PgcSearchPage {
                items: vec![pgc_item(42290, "番剧一")],
                num_pages: 1,
            },
            PgcSearchObject::new,
        );
        page.land(SearchKind::Bangumi, b_merged);

        page.cinema.ui.started.set(true);
        let c_ticket = page.cinema.begin_load().expect("cinema ticket");
        let c_merged = page.cinema.merge(
            c_ticket,
            bili_api::PgcSearchPage {
                items: vec![pgc_item(41863, "影视一")],
                num_pages: 1,
            },
            PgcSearchObject::new,
        );
        page.land(SearchKind::Cinema, c_merged);

        page.chip(SearchKind::Bangumi).set_active(true);
        spin(20);
        assert_eq!(page.kind.get(), SearchKind::Bangumi);
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("bangumi"));
        page.bangumi.ui.grid.grab_focus();
        spin(10);
        assert!(focus_in(&win, &page.bangumi.ui.grid));

        page.chip(SearchKind::Cinema).set_active(true);
        spin(20);
        assert_eq!(page.kind.get(), SearchKind::Cinema);
        assert!(
            focus_in(&win, &page.entry),
            "switching parks focus on entry"
        );
        assert_eq!(page.bangumi.ui.store.n_items(), 1);
        assert_eq!(page.cinema.ui.store.n_items(), 1);

        page.reset_for_identity();
        spin(10);
        assert_eq!(page.bangumi.ui.store.n_items(), 0);
        assert_eq!(page.cinema.ui.store.n_items(), 0);
        assert!(!page.bangumi.ui.started.get());
        assert!(!page.cinema.ui.started.get());
        win.close();
    }

    fn history_records_searches_and_shows_on_empty_entry() {
        let (page, win) = page_in_window();
        page.keyword.borrow_mut().clear();
        // Logged out: the gate stops the search and nothing is recorded.
        page.search_word("原神");
        assert!(page.home.history_words().is_empty());
        assert!(
            !page.home.history_visible(),
            "no history, show empty record list"
        );
        page.set_logged_in(true);
        page.search_word("原神");
        page.search_word("影视飓风");
        page.search_word(" 原神 ");
        assert_eq!(page.home.history_words(), ["原神", "影视飓风"]);
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("all"));
        assert_eq!(page.entry.text().as_str(), "原神");
        // Tag entry: 综合 tab, recorded.
        page.chip(SearchKind::Video).set_active(true);
        spin(10);
        assert_eq!(page.kind.get(), SearchKind::Video);
        page.search_keyword("标签");
        assert_eq!(page.kind.get(), SearchKind::All);
        assert!(page.chip(SearchKind::All).is_active());
        assert_eq!(page.home.history_words()[0], "标签");
        // Empty entry: history + trending.
        page.entry.set_text("");
        spin(10);
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("home"));
        assert!(page.home.history_visible());
        // History pill pins the remove button to the far right edge.
        let first_pill = page.home.history_child_at(0).expect("word");
        let pill_box = first_pill
            .child()
            .and_downcast::<gtk4::Box>()
            .expect("pill box");
        let pill_label = pill_box
            .first_child()
            .and_downcast::<gtk4::Label>()
            .expect("pill label");
        let pill_remove = pill_label
            .next_sibling()
            .and_downcast::<gtk4::Button>()
            .expect("pill remove");
        assert!(pill_label.hexpands() && pill_label.xalign() == 0.0);
        assert_eq!(pill_remove.valign(), gtk4::Align::Center);
        // Delete via the remove path keeps focus on a neighbouring word.
        first_pill.grab_focus();
        spin(10);
        page.edit_history(Edit::Remove("标签".into()));
        spin(10);
        assert_eq!(page.home.history_words(), ["原神", "影视飓风"]);
        assert!(focus_in(&win, &page.home.history_child_at(0).unwrap()));
        page.home.clear_btn.emit_clicked();
        spin(10);
        assert!(page.home.history_words().is_empty());
        assert!(!page.home.history_visible());
        page.record_history("新输入");
        let undo = crate::toasts::undo_toast_for_test(&page.toasts);
        undo.emit_by_name::<()>("button-clicked", &[]);
        undo.dismiss();
        assert_eq!(page.home.history_words(), ["新输入", "原神", "影视飓风"]);
        page.home.clear_btn.emit_clicked();
        crate::toasts::flush_undo_toasts_on(&page.toasts);
        assert!(page.pending_history_clears.borrow().is_empty());
        // Empty Enter searches the default word.
        page.default_word.replace(Some(DefaultWord {
            show_name: "默认展示".into(),
            keyword: "默认词".into(),
        }));
        page.on_entry();
        assert_eq!(page.entry.text().as_str(), "默认词");
        assert_eq!(page.home.history_words(), ["默认词"]);
        win.close();
    }

    fn identity_reset_returns_to_a_fresh_page() {
        let (page, win) = page_in_window();
        page.set_logged_in(true);
        page.search_word("原神");
        land_videos(&page, SearchKind::Video);
        page.chip(SearchKind::Video).set_active(true);
        page.filters.video_order.set_selected(1);
        spin(10);
        page.opening.set(true);
        page.reset_for_identity();
        spin(10);
        assert!(page.keyword.borrow().is_empty());
        assert_eq!(page.entry.text().as_str(), "");
        assert_eq!(page.kind.get(), SearchKind::All);
        assert!(page.chip(SearchKind::All).is_active());
        assert_eq!(page.filters.video_order.selected(), 0);
        assert_eq!(page.video.ui.store.n_items(), 0, "results dropped");
        assert!(!page.video.ui.started.get());
        assert!(!page.opening.get());
        assert_eq!(page.stack.visible_child_name().as_deref(), Some("home"));
        assert!(!page.filter_bar.widget().is_visible());
        assert_eq!(page.home.history_words(), ["原神"], "history kept");
        win.close();
    }

    fn suggestion(value: &str) -> bili_api::Suggestion {
        bili_api::Suggestion {
            value: value.to_owned(),
            segments: vec![(value.to_owned(), true)],
        }
    }

    fn suggestions_keep_focus_and_pick() {
        let (page, win) = page_in_window();
        page.keyword.borrow_mut().clear();
        page.set_logged_in(true);
        page.entry.grab_focus();
        page.entry.set_text("原");
        spin(10);
        page.show_suggestions(&[suggestion("原神"), suggestion("原神攻略")]);
        spin(40);
        assert!(page.suggest.is_open());
        assert_eq!(page.suggest.shown(), ["原神", "原神攻略"]);
        assert!(focus_in(&win, &page.entry), "the list never takes focus");
        assert_eq!(page.suggest.selected(), None, "nothing selected yet");
        // Keys only while open; Up from nothing wraps to the last row.
        let none = gdk::ModifierType::empty();
        assert_eq!(
            page.on_entry_key(gdk::Key::Up, none),
            glib::Propagation::Stop
        );
        assert_eq!(page.suggest.selected().as_deref(), Some("原神攻略"));
        page.on_entry_key(gdk::Key::Down, none);
        assert_eq!(page.suggest.selected().as_deref(), Some("原神"));
        page.on_entry_key(gdk::Key::Return, none);
        spin(10);
        assert!(!page.suggest.is_open(), "search closes the list");
        assert_eq!(page.entry.text().as_str(), "原神");
        assert_eq!(page.home.history_words(), ["原神"]);
        assert!(page.throttle.borrow().wanted().is_none());
        // Esc closes; closed, keys go to the entry.
        page.show_suggestions(&[suggestion("x")]);
        spin(20);
        assert_eq!(
            page.on_entry_key(gdk::Key::Escape, none),
            glib::Propagation::Stop
        );
        spin(10);
        assert!(!page.suggest.is_open());
        assert_eq!(
            page.on_entry_key(gdk::Key::Down, none),
            glib::Propagation::Proceed
        );
        // Enter without a selection is the entry's own.
        page.show_suggestions(&[suggestion("x")]);
        spin(20);
        assert_eq!(
            page.on_entry_key(gdk::Key::Return, none),
            glib::Propagation::Proceed
        );
        // An empty answer does not open the list.
        page.close_suggest();
        page.show_suggestions(&[]);
        assert!(!page.suggest.is_open());
        win.close();
    }

    fn entry_width_520_at_1280_and_shrinks_at_480() {
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let env = PageEnv {
            history_path: None,
            offline: true,
        };
        let page = SearchPage::with_env(client, cache, adw::ToastOverlay::new(), "", env, None);
        let win = gtk4::Window::builder()
            .default_width(1280)
            .default_height(700)
            .child(page.nav_page())
            .build();
        win.present();
        spin(150);
        // GTK4 `width()` is content-box: 506 + padding (10 + 4) = 520 px border-box.
        assert_eq!(
            page.entry.width(),
            506,
            "1280px window clamps SearchEntry to 520px border-box"
        );
        win.close();

        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client.clone());
        let env = PageEnv {
            history_path: None,
            offline: true,
        };
        let page = SearchPage::with_env(client, cache, adw::ToastOverlay::new(), "", env, None);
        let win = gtk4::Window::builder()
            .default_width(480)
            .default_height(700)
            .child(page.nav_page())
            .build();
        win.present();
        spin(150);
        assert!(
            page.entry.width() > 0 && page.entry.width() < 480,
            "480px window shrinks SearchEntry ({})",
            page.entry.width()
        );
        win.close();
    }

    fn breakpoints_cascade_up_card_filter_bar_and_user_columns() {
        let make_at = |width: i32| {
            let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
            let cache = CoverCache::new(client.clone());
            let env = PageEnv {
                history_path: None,
                offline: true,
            };
            let page = SearchPage::with_env(client, cache, adw::ToastOverlay::new(), "", env, None);
            let win = gtk4::Window::builder()
                .default_width(width)
                .default_height(700)
                .child(page.nav_page())
                .build();
            win.present();
            spin(150);
            (page, win)
        };

        let (p_wide, w_wide) = make_at(960);
        assert!(!p_wide.up_narrow.get());
        assert!(
            !p_wide
                .filter_bar
                .widget()
                .has_css_class(theme::FILTER_BAR_NARROW)
        );
        assert_eq!(p_wide.user.ui.grid.max_columns(), 2);
        assert_eq!(p_wide.live_user.ui.grid.max_columns(), 2);
        w_wide.close();

        let (p_900, w_900) = make_at(820);
        assert!(p_900.up_narrow.get(), "<= 900px switches UP card to narrow");
        assert!(
            !p_900
                .filter_bar
                .widget()
                .has_css_class(theme::FILTER_BAR_NARROW)
        );
        assert_eq!(p_900.user.ui.grid.max_columns(), 2);
        w_900.close();

        let (p_760, w_760) = make_at(740);
        assert!(p_760.up_narrow.get(), "760px keeps UP card narrow");
        assert!(
            p_760
                .filter_bar
                .widget()
                .has_css_class(theme::FILTER_BAR_NARROW)
        );
        assert_eq!(p_760.user.ui.grid.max_columns(), 2);
        w_760.close();

        let (p_720, w_720) = make_at(640);
        assert!(p_720.up_narrow.get(), "720px keeps UP card narrow");
        assert!(
            p_720
                .filter_bar
                .widget()
                .has_css_class(theme::FILTER_BAR_NARROW)
        );
        assert_eq!(p_720.user.ui.grid.max_columns(), 1);
        assert_eq!(p_720.live_user.ui.grid.max_columns(), 1);
        w_720.close();
    }

    fn hot_list_is_ranked_and_top_three_accented() {
        let (page, win) = page_in_window();
        let words: Vec<bili_api::HotWord> = (1..=10)
            .map(|i| bili_api::HotWord {
                keyword: format!("kw{i}"),
                show_name: format!("热词{i}"),
            })
            .collect();
        page.home.set_hot(&words);
        spin(20);
        let grid = page.home.hot_grid();
        let top0 = grid
            .child_at(0, 0)
            .and_downcast::<gtk4::Button>()
            .expect("0,0");
        let fifth = grid
            .child_at(0, 4)
            .and_downcast::<gtk4::Button>()
            .expect("0,4");
        let sixth = grid
            .child_at(0, 5)
            .and_downcast::<gtk4::Button>()
            .expect("0,5");
        let tenth = grid
            .child_at(0, 9)
            .and_downcast::<gtk4::Button>()
            .expect("0,9");
        let label_texts = |btn: &gtk4::Button| -> (String, bool, String) {
            let bx = btn.child().and_downcast::<gtk4::Box>().expect("box");
            let rank = bx
                .first_child()
                .and_downcast::<gtk4::Label>()
                .expect("rank");
            let word = rank
                .next_sibling()
                .and_downcast::<gtk4::Label>()
                .expect("word");
            assert_eq!(rank.valign(), gtk4::Align::Center);
            (
                rank.label().to_string(),
                rank.has_css_class(theme::SEARCH_HOT_TOP),
                word.label().to_string(),
            )
        };
        assert_eq!(label_texts(&top0), ("1".into(), true, "热词1".into()));
        assert_eq!(label_texts(&fifth), ("5".into(), false, "热词5".into()));
        assert_eq!(label_texts(&sixth), ("6".into(), false, "热词6".into()));
        assert_eq!(label_texts(&tenth), ("10".into(), false, "热词10".into()));
        win.close();
    }

    fn empty_state_clear_filters_button_resets_and_reloads() {
        let (page, win) = page_in_window();
        page.set_logged_in(true);
        page.kind.set(SearchKind::Video);
        page.show_tab(SearchKind::Video);
        page.filters.video_order.set_selected(2);
        page.filters.video_duration.set_selected(1);
        spin(10);
        for p in 1..=3 {
            let ticket = page.video.begin_load().expect("ticket");
            let merged = page.video.merge(
                ticket,
                bili_api::SearchPage {
                    items: Vec::new(),
                    page: p,
                },
                feed_object,
            );
            page.land(SearchKind::Video, merged);
        }
        spin(20);
        assert!(page.video.end());
        assert!(page.video.ui.clear_filters_btn.is_visible());
        page.video.ui.clear_filters_btn.emit_clicked();
        spin(20);
        assert_eq!(page.filters.video_order.selected(), 0);
        assert_eq!(page.filters.video_duration.selected(), 0);
        assert_eq!(page.filters.video_date.selected(), 0);
        assert_eq!(page.filters.video_zone.selected(), 0);
        win.close();
    }

    fn hidden_tab_and_hot_spinners_stay_stopped_when_not_visible() {
        let (page, win) = page_in_window();
        page.home.hot_loading();
        page.sync_spinners();
        assert!(page.home.hot_spinner().is_spinning());

        // Switching to a tab stops hot_spinner and only spins the visible tab.
        page.kind.set(SearchKind::All);
        page.show_tab(SearchKind::All);
        assert!(!page.home.hot_spinner().is_spinning());
        assert!(page.all.ui.status_spinner.is_spinning());
        for kind in SearchKind::ALL {
            if kind != SearchKind::All {
                assert!(!page.tab(kind).ui().status_spinner.is_spinning());
            }
        }

        // `TabUi::clear()` must stop the spinner.
        page.all.ui.clear();
        assert!(!page.all.ui.status_spinner.is_spinning());

        // Unmapping stops all spinners.
        page.all.ui.show_loading();
        page.sync_spinners();
        assert!(page.all.ui.status_spinner.is_spinning());
        win.set_visible(false);
        spin(30);
        assert!(!page.all.ui.status_spinner.is_spinning());
        assert!(!page.home.hot_spinner().is_spinning());
        win.close();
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
        assert!(pred(), "timed out waiting for async UI state");
    }

    fn logged_out_short_link_resolves_article_gates_video_and_handles_reset() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        listener.set_nonblocking(true).expect("nonblocking");
        let origin = format!("http://{}", listener.local_addr().expect("addr"));
        let stop = Arc::new(AtomicBool::new(false));
        let hold_slow = Arc::new(AtomicBool::new(true));
        let slow_entered = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let hold_bg = Arc::clone(&hold_slow);
        let entered_bg = Arc::clone(&slow_entered);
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
                let response = match path {
                    "/art-cv" => {
                        "HTTP/1.1 302 Found\r\nLocation: https://www.bilibili.com/read/cv41358718\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    }
                    "/vid-bv" => {
                        "HTTP/1.1 302 Found\r\nLocation: https://www.bilibili.com/video/BV1xx411c7mD\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    }
                    "/bad-host" => {
                        "HTTP/1.1 302 Found\r\nLocation: https://evil.example/read/cv1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    }
                    "/slow-art" => {
                        entered_bg.store(true, Ordering::Release);
                        while hold_bg.load(Ordering::Acquire)
                            && !stop_bg.load(Ordering::Acquire)
                            && std::time::Instant::now() < deadline
                        {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                        }
                        "HTTP/1.1 302 Found\r\nLocation: https://www.bilibili.com/read/cv999\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    }
                    _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                };
                // Best-effort mock response write; client assertions catch dropped replies.
                let _ = stream.write_all(response.as_bytes());
            }
        });

        let client = bili_api::Client::new(bili_api::ClientConfig {
            short_link_base: Some(origin),
            persist_session: false,
            ..bili_api::ClientConfig::default()
        })
        .expect("client");
        let cache = CoverCache::new(client.clone());
        let env = PageEnv {
            history_path: None,
            offline: true,
        };
        let page = SearchPage::with_env(client, cache, adw::ToastOverlay::new(), "", env, None);
        let opened_articles: Rc<RefCell<Vec<bili_api::ArticleRef>>> =
            Rc::new(RefCell::new(Vec::new()));
        {
            let opened = Rc::clone(&opened_articles);
            page.connect_open_article(Rc::new(move |article| {
                opened.borrow_mut().push(article);
            }));
        }
        let opened_vod = Rc::new(Cell::new(0u32));
        {
            let opened = Rc::clone(&opened_vod);
            page.connect_prepared(Rc::new(move |_| {
                opened.set(opened.get() + 1);
                Ok(())
            }));
        }
        let win = gtk4::Window::builder()
            .default_width(1000)
            .default_height(700)
            .child(page.nav_page())
            .build();
        win.present();
        spin(100);
        assert!(!page.logged_in.get(), "starts logged out");

        // 1. Short link pointing to an article opens directly without login.
        page.set_entry_text("https://b23.tv/art-cv");
        page.on_entry();
        assert!(page.opening.get());
        assert!(page.spinner.is_spinning());
        spin_until(|| !page.opening.get());
        assert!(!page.spinner.is_spinning());
        assert_eq!(
            *opened_articles.borrow(),
            vec![bili_api::ArticleRef::Cv(41358718)]
        );
        assert!(page.test_toasts.borrow().is_empty());
        assert!(page.home.history_words().is_empty());

        // 2. Short link pointing to a video triggers login gate and does not open.
        page.set_entry_text("https://b23.tv/vid-bv");
        page.on_entry();
        spin_until(|| !page.opening.get());
        assert_eq!(opened_vod.get(), 0);
        assert_eq!(page.test_toasts.borrow().as_slice(), ["搜索需要登录"]);
        assert!(page.home.history_words().is_empty());

        // 3. Resolve error shows a failure toast and does not record history.
        page.test_toasts.borrow_mut().clear();
        page.set_entry_text("https://b23.tv/bad-host");
        page.on_entry();
        spin_until(|| !page.opening.get());
        assert_eq!(page.test_toasts.borrow().len(), 1);
        assert_ne!(page.test_toasts.borrow()[0], "搜索需要登录");
        assert!(page.home.history_words().is_empty());

        // 4. Identity reset mid-flight drops the late resolved article.
        opened_articles.borrow_mut().clear();
        page.test_toasts.borrow_mut().clear();
        page.set_entry_text("https://b23.tv/slow-art");
        page.on_entry();
        spin_until(|| slow_entered.load(Ordering::Acquire));
        assert!(page.opening.get());
        assert!(page.spinner.is_spinning());
        page.reset_for_identity();
        assert!(!page.opening.get());
        assert!(!page.spinner.is_spinning());
        hold_slow.store(false, Ordering::Release);
        spin(40);
        assert!(
            opened_articles.borrow().is_empty(),
            "late resolve after identity reset must be dropped"
        );
        assert!(page.test_toasts.borrow().is_empty());

        win.close();
        stop.store(true, Ordering::Release);
        // Mock listener thread exits on `stop`; join result is not load-bearing.
        let _ = worker.join();
    }

    fn focus_entry_selects_text_and_respects_sensitivity() {
        let (page, win) = page_in_window();
        let rail_btn = win
            .child()
            .and_downcast::<gtk4::Box>()
            .and_then(|b| b.first_child())
            .expect("rail button");
        rail_btn.grab_focus();
        spin(20);
        assert!(!focus_in(&win, &page.entry));

        page.focus_entry();
        spin(20);
        assert!(focus_in(&win, &page.entry), "empty entry takes focus");
        assert_eq!(page.entry.position(), 0);

        page.set_entry_text("rust");
        rail_btn.grab_focus();
        spin(20);
        page.focus_entry();
        spin(20);
        assert!(focus_in(&win, &page.entry), "non-empty entry takes focus");
        assert_eq!(
            page.entry.selection_bounds(),
            Some((0, 4)),
            "non-empty entry selects all text for quick replacement"
        );

        rail_btn.grab_focus();
        page.entry.set_sensitive(false);
        spin(20);
        page.focus_entry();
        spin(20);
        assert!(
            !focus_in(&win, &page.entry),
            "insensitive entry must not take focus"
        );
        page.entry.set_sensitive(true);
        win.close();
    }
}
