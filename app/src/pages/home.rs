//! Recommend and dynamics destination roots. Two `NavigationPage`s share
//! one [`Home`] so each grid keeps its content and scroll position while
//! the shell switches destinations. The home dest's header switches between
//! 推荐 and the discovery tabs (`pages/discover.rs`, each with its own lists)
//! and the 直播 tab (`pages/live_discover.rs`) with chips; its refresh
//! button reloads the visible tab only. The
//! dynamics header is refresh + type chips (`pages/dyn_home.rs`, which owns
//! the dynamics lists and the UP strip) + column picker.
//!
//! Loading is event-driven: the scroll adjustment's `value-changed` /
//! `changed` and button/activation signals call into the [`FeedModel`]
//! state machine; no timers or tick callbacks drive the list.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use bili_api::{Client, DynPic, FeedItem};
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::cover_cache::CoverCache;
use crate::dyn_interact::{DynActions, DynStateStore};
use crate::feed_model::{
    DynAction, FeedModel, GRID_MARGIN, LoadTicket, batch_size, content_shorter_than_viewport,
    dyn_action, dyn_clamp_max, max_columns_for_grid_width,
};
use crate::layout_config::{HomeLayout, LayoutStore};
use crate::link_open::{LinkFn, RichLink};
use crate::pages::discover::{Discover, DiscoverTab};
use crate::pages::dyn_home::{DynHome, DynHomeCallbacks};
use crate::pages::live_discover::LiveDiscover;
use crate::pages::pgc_discover::PgcDiscover;
use crate::runtime;
use crate::tab_open::TabOpenHooks;
use crate::vod::{self, VodRequest};
use crate::widgets::chips::group_chip;
use crate::widgets::detached_stack::DetachedStack;
use crate::widgets::dyn_card::DynObject;
use crate::widgets::dyn_masonry_view::{DynMasonryCallbacks, DynMasonryView};
use crate::widgets::feed_card::{CardMenu, FeedCard};
use crate::widgets::feed_grid_view::FeedGridView;
use crate::widgets::image_viewer::ImageViewer;
use crate::widgets::page_chrome;

/// Shell callbacks, connected right after construction (before the window
/// is presented) to avoid strong back-references during build.
#[derive(Default)]
struct Handlers {
    open_prepared: Option<Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>>,
    /// Open a prepared live room (直播 tab cards / avatars).
    open_live: Option<Rc<dyn Fn(crate::live::LiveSession) -> anyhow::Result<()>>>,
    /// Open a UP's upload list (owner-name click on a card).
    open_space: Option<Rc<dyn Fn(i64, String)>>,
    /// Open a picture / text dynamic's detail page (by `dyn_id`).
    open_dynamic: Option<Rc<dyn Fn(String)>>,
    /// Open the article reader.
    open_article: Option<Rc<dyn Fn(bili_api::ArticleRef)>>,
    /// Open a favourite folder's contents (medialist dynamic cards).
    open_fav: Option<Rc<dyn Fn(i64, String)>>,
    /// Open an @ / link clicked in a dynamic body.
    open_link: Option<LinkFn>,
}

// Read-only feed payload plus session-only dislike and cover display state.
glib::wrapper! {
    pub struct FeedObject(ObjectSubclass<imp::FeedObjectImp>);
}

mod imp {
    use super::*;
    use std::sync::OnceLock;

    pub struct FeedObjectImp {
        pub item: OnceCell<FeedItem>,
        /// 0: normal; otherwise the submitted `reason_id`.
        pub dislike_state: Cell<u8>,
        /// A dislike / undo request for this item is in flight.
        pub dislike_busy: Cell<bool>,
        /// First cover display belongs to the item, not a recycled widget.
        pub cover_displayed: Cell<bool>,
        /// Reuse a live texture during a handoff without pinning an evicted image.
        pub last_cover: glib::WeakRef<gtk4::gdk::Texture>,
        pub last_cover_size: Cell<(u32, u32)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FeedObjectImp {
        type ParentType = glib::Object;
        type Type = super::FeedObject;
        const NAME: &'static str = "BilinuxFeedObject";

        fn new() -> Self {
            Self {
                item: OnceCell::new(),
                dislike_state: Cell::new(0),
                dislike_busy: Cell::new(false),
                cover_displayed: Cell::new(false),
                last_cover: glib::WeakRef::new(),
                last_cover_size: Cell::default(),
            }
        }
    }

    impl ObjectImpl for FeedObjectImp {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPS: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPS.get_or_init(|| {
                vec![
                    glib::ParamSpecUInt::builder("dislike-state")
                        .read_only()
                        .build(),
                    glib::ParamSpecBoolean::builder("dislike-busy")
                        .read_only()
                        .build(),
                ]
            })
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "dislike-state" => u32::from(self.dislike_state.get()).to_value(),
                "dislike-busy" => self.dislike_busy.get().to_value(),
                name => unreachable!("unknown FeedObject property {name}"),
            }
        }
    }
}

impl FeedObject {
    pub(crate) fn new(item: FeedItem) -> Self {
        let this: Self = glib::Object::new();
        this.imp().item.set(item).expect("feed item set once");
        this
    }

    pub fn item(&self) -> &FeedItem {
        self.imp().item.get().expect("feed item set in constructor")
    }

    pub(crate) fn cover_displayed(&self) -> bool {
        self.imp().cover_displayed.get()
    }

    pub(crate) fn mark_cover_displayed(&self) {
        self.imp().cover_displayed.set(true);
    }

    pub(crate) fn remember_cover(&self, texture: &gtk4::gdk::Texture, size: (u32, u32)) {
        self.imp().last_cover.set(Some(texture));
        self.imp().last_cover_size.set(size);
    }

    pub(crate) fn displayed_cover(&self) -> Option<(gtk4::gdk::Texture, (u32, u32))> {
        if !self.cover_displayed() {
            return None;
        }
        Some((
            self.imp().last_cover.upgrade()?,
            self.imp().last_cover_size.get(),
        ))
    }

    /// 0 while normal; the submitted `reason_id` once "not interested"
    /// succeeded.
    pub fn dislike_state(&self) -> u8 {
        self.imp().dislike_state.get()
    }

    /// The card shows the "not interested" mask: no playback, no menu.
    pub fn is_disliked(&self) -> bool {
        self.dislike_state() != 0
    }

    /// Notifies `dislike-state` on change only.
    pub fn set_dislike_state(&self, state: u8) {
        if self.imp().dislike_state.replace(state) != state {
            self.notify("dislike-state");
        }
    }

    pub fn dislike_busy(&self) -> bool {
        self.imp().dislike_busy.get()
    }

    /// Notifies `dislike-busy` on change only.
    pub fn set_dislike_busy(&self, busy: bool) {
        if self.imp().dislike_busy.replace(busy) != busy {
            self.notify("dislike-busy");
        }
    }
}

/// Which feed dest is currently visible in the outer stack. `None` while
/// the shell is showing mine/search, so hidden grids do not autofill.
/// `Recommend` is the whole home dest (any of its tabs, see [`HomeTab`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveFeed {
    Recommend,
    Dynamics,
}

/// Tabs of the home dest, in chip order. Session-only (not saved).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HomeTab {
    Recommend,
    Hot,
    Rank,
    Region,
    Live,
    Bangumi,
    Cinema,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HomeRefresh {
    Recommend,
    Discover,
    Live,
    Bangumi,
    Cinema,
}

impl HomeTab {
    fn refresh_target(self, opening: bool) -> Option<HomeRefresh> {
        if opening {
            return None;
        }
        Some(match self {
            Self::Recommend => HomeRefresh::Recommend,
            Self::Hot | Self::Rank | Self::Region => HomeRefresh::Discover,
            Self::Live => HomeRefresh::Live,
            Self::Bangumi => HomeRefresh::Bangumi,
            Self::Cinema => HomeRefresh::Cinema,
        })
    }

    const ALL: [HomeTab; 7] = [
        Self::Recommend,
        Self::Hot,
        Self::Rank,
        Self::Region,
        Self::Live,
        Self::Bangumi,
        Self::Cinema,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Recommend => "推荐",
            Self::Hot => "热门",
            Self::Rank => "排行榜",
            Self::Region => "分区",
            Self::Live => "直播",
            Self::Bangumi => "番剧",
            Self::Cinema => "影视",
        }
    }

    /// Name in the home dest's outer stack.
    fn name(self) -> &'static str {
        match self {
            Self::Recommend => "recommend",
            Self::Hot => "hot",
            Self::Rank => "rank",
            Self::Region => "region",
            Self::Live => "live",
            Self::Bangumi => "bangumi",
            Self::Cinema => "cinema",
        }
    }

    fn discover(self) -> Option<DiscoverTab> {
        match self {
            Self::Recommend | Self::Live | Self::Bangumi | Self::Cinema => None,
            Self::Hot => Some(DiscoverTab::Hot),
            Self::Rank => Some(DiscoverTab::Rank),
            Self::Region => Some(DiscoverTab::Region),
        }
    }
}

/// Only recommendations have a loading tail. Plain GObjects reserve slots
/// without inventing video IDs, cache keys, or playable feed items.
pub(crate) struct RecommendationItems {
    pub(crate) store: gio::ListStore,
    videos: Cell<u32>,
}

impl RecommendationItems {
    pub(crate) fn new() -> Self {
        Self {
            store: gio::ListStore::new::<glib::Object>(),
            videos: Cell::new(0),
        }
    }

    fn clear(&self) {
        self.videos.set(0);
        self.store.remove_all();
    }

    pub(crate) fn show_loading(&self, grid: &FeedGridView) {
        let n = self.videos.get();
        if n == 0 || grid.width() <= 0 {
            return;
        }
        let columns = max_columns_for_grid_width(grid.width()).min(grid.max_columns());
        // Complete a partially filled row, then reserve one full row.
        let end = (n.div_ceil(columns) + 1) * columns;
        let current = self.store.n_items();
        if end > current {
            let slots: Vec<glib::Object> = (current..end).map(|_| glib::Object::new()).collect();
            self.store.splice(current, 0, &slots);
        } else if end < current {
            self.store
                .splice(end, current - end, &[] as &[glib::Object]);
        }
    }

    /// A single model notification avoids collapsing and re-expanding the
    /// scroll range while the user is sitting on the last row.
    pub(crate) fn replace_loading(&self, fresh: &[FeedObject]) {
        let start = self.videos.get();
        let slots = self.store.n_items() - start;
        if slots != 0 || !fresh.is_empty() {
            self.videos.set(start + fresh.len() as u32);
            self.store.splice(start, slots, fresh);
        }
    }
}

pub struct Home {
    recommend_page: adw::NavigationPage,
    dynamics_page: adw::NavigationPage,
    toasts: adw::ToastOverlay,
    client: Client,
    model: RefCell<FeedModel>,
    /// Shared with the grid factory's owner-click closure, which is built
    /// before `Self` exists.
    handlers: Rc<RefCell<Handlers>>,
    rec_refresh: gtk4::Button,
    rec_spinner: gtk4::Spinner,
    rec_stack: gtk4::Stack,
    rec_status: adw::StatusPage,
    rec_status_spinner: gtk4::Spinner,
    rec_retry: gtk4::Button,
    items: RecommendationItems,
    loading_update_queued: Cell<bool>,
    grid: FeedGridView,
    vadj: gtk4::Adjustment,
    dyn_refresh: gtk4::Button,
    dyn_spinner: gtk4::Spinner,
    /// Which dest the shell is showing; drives scroll/autofill guards.
    active: Cell<Option<ActiveFeed>>,
    /// Selected tab of the home dest.
    tab: Cell<HomeTab>,
    /// Home dest content: the recommend stack and the discovery tabs.
    home_stack: DetachedStack,
    discover: Rc<Discover>,
    /// The 直播 tab.
    live: Rc<LiveDiscover>,
    /// The 番剧 and 影视 tabs.
    bangumi: Rc<PgcDiscover>,
    cinema: Rc<PgcDiscover>,
    /// Mirrors the shell's login; dynamics refuses to request while false.
    logged_in: Cell<bool>,
    /// The dynamics destination's content: type lists, UP list, UP strip.
    dyn_home: Rc<DynHome>,
    /// Picture viewer over the dynamics destination page (header + grid;
    /// the rail stays visible). Closed whenever dynamics stops showing.
    viewer: Rc<ImageViewer>,
    /// Header column picker (1 / 2 / 3, one group); mirrors
    /// `home.dynamics_columns`.
    dyn_col_checks: [gtk4::CheckButton; 3],
    /// Setting used for the next `home_feed` `ps`; updated from LayoutStore
    /// without reloading the list.
    feed_columns: Cell<u8>,
    /// A `vod::prepare` for this page is running; cards must not trigger a
    /// second one.
    opening: Cell<bool>,
    /// Bumped by [`Self::reset_for_identity`]: an open prepared under the
    /// old identity is dropped instead of pushing a page.
    open_gen: Cell<u64>,
}

impl Home {
    /// `cache` is shared with every other grid page (search), so the
    /// process-wide texture budget stays at one LRU.
    pub fn new(
        client: Client,
        toasts: adw::ToastOverlay,
        cache: Rc<CoverCache>,
        layout: Rc<LayoutStore>,
        dyn_store: Rc<DynStateStore>,
        tab_open: Option<TabOpenHooks>,
    ) -> Rc<Self> {
        install_css();

        let handlers = Rc::new(RefCell::new(Handlers::default()));
        let items = RecommendationItems::new();
        let grid = FeedGridView::new(
            &items.store,
            &cache,
            GridOptions {
                on_owner: Some({
                    let handlers = Rc::clone(&handlers);
                    Rc::new(move |mid, name| {
                        if let Some(open) = handlers.borrow().open_space.clone() {
                            open(mid, name);
                        }
                    })
                }),
                hide_owner: false,
                card_menu: Some(CardMenu {
                    dislike: Some(crate::feed_dislike::menu(&client, &toasts)),
                    ..watch_later_menu(&client, &toasts, tab_open.clone())
                }),
            },
        );
        grid.set_margin_start(GRID_MARGIN);
        grid.set_margin_end(GRID_MARGIN);
        let scrolled = gtk4::ScrolledWindow::new();
        scrolled.set_child(Some(&grid));
        scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);
        let vadj = scrolled.vadjustment().clone();

        let discover = Discover::new(
            &client,
            &toasts,
            &cache,
            {
                let handlers = Rc::clone(&handlers);
                Rc::new(move |mid, name| {
                    if let Some(open) = handlers.borrow().open_space.clone() {
                        open(mid, name);
                    }
                })
            },
            tab_open.clone(),
        );

        let live = LiveDiscover::new(&client, &toasts, &cache, tab_open.clone());
        let bangumi = PgcDiscover::new(
            bili_api::PgcChannel::Bangumi,
            &client,
            &toasts,
            &cache,
            tab_open.clone(),
        );
        let cinema = PgcDiscover::new(
            bili_api::PgcChannel::Cinema,
            &client,
            &toasts,
            &cache,
            tab_open.clone(),
        );
        {
            let handlers = Rc::clone(&handlers);
            live.connect_open_space(Rc::new(move |mid, name| {
                if let Some(open) = handlers.borrow().open_space.clone() {
                    open(mid, name);
                }
            }));
        }

        let dyn_on_owner: Option<Rc<dyn Fn(i64, String)>> = {
            let handlers = Rc::clone(&handlers);
            Some(Rc::new(move |mid, name| {
                if let Some(open) = handlers.borrow().open_space.clone() {
                    open(mid, name);
                }
            }))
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
        // `Self` does not exist yet: activation resolves it at click time.
        let home_ref: Rc<OnceCell<std::rc::Weak<Self>>> = Rc::default();
        let dyn_home = DynHome::new(
            &client,
            &toasts,
            &cache,
            &dyn_store,
            DynHomeCallbacks {
                on_activate: {
                    let home_ref = Rc::clone(&home_ref);
                    Rc::new(move |object| {
                        if let Some(this) = home_ref.get().and_then(std::rc::Weak::upgrade) {
                            this.on_dyn_activate(object);
                        }
                    })
                },
                on_orig: {
                    let home_ref = Rc::clone(&home_ref);
                    Rc::new(move |action| {
                        if let Some(this) = home_ref.get().and_then(std::rc::Weak::upgrade) {
                            this.run_dyn_action(action);
                        }
                    })
                },
                on_owner: dyn_on_owner,
                on_pic: Some(dyn_on_pic),
                on_link: {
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
                        let open = handlers.borrow().open_link.clone();
                        if let Some(open) = open {
                            open(link);
                        }
                    })
                },
                on_space: {
                    let handlers = Rc::clone(&handlers);
                    Rc::new(move |mid, name| {
                        if let Some(open) = handlers.borrow().open_space.clone() {
                            open(mid, name);
                        }
                    })
                },
                on_live: {
                    let home_ref = Rc::clone(&home_ref);
                    Rc::new(move |room_id| {
                        if let Some(this) = home_ref.get().and_then(std::rc::Weak::upgrade) {
                            this.start_open(format!("https://live.bilibili.com/{room_id}"));
                        }
                    })
                },
                tab_open,
            },
        );

        let rec = build_rec_chrome(&scrolled);
        let tab_chips = HomeTab::ALL.map(|tab| group_chip(tab.label()));
        for chip in &tab_chips[1..] {
            chip.set_group(Some(&tab_chips[0]));
        }
        tab_chips[0].set_active(true);
        install_home_tab_chips(&rec.header, &tab_chips);
        let home_stack = DetachedStack::new();
        home_stack.add_named(&rec.stack, Some(HomeTab::Recommend.name()));
        for tab in &HomeTab::ALL[1..] {
            if let Some(d) = tab.discover() {
                home_stack.add_named(&discover.tab_widget(d), Some(tab.name()));
            }
        }
        home_stack.add_named(live.widget(), Some(HomeTab::Live.name()));
        home_stack.add_named(bangumi.widget(), Some(HomeTab::Bangumi.name()));
        home_stack.add_named(cinema.widget(), Some(HomeTab::Cinema.name()));
        home_stack.set_visible_child_name(HomeTab::Recommend.name());
        home_stack.set_vexpand(true);
        let home_body = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        home_body.append(discover.bar());
        home_body.append(&home_stack);
        let home_bin = adw::BreakpointBin::builder()
            .width_request(320)
            .height_request(240)
            .child(&home_body)
            .build();
        let condition =
            adw::BreakpointCondition::parse(crate::widgets::filter_bar::NARROW_BREAKPOINT)
                .expect("static breakpoint condition parses");
        let breakpoint = adw::Breakpoint::new(condition);
        let rec_toolbar = page_chrome::page_toolbar(&rec.header, &[], home_bin.upcast_ref());
        let recommend_page = adw::NavigationPage::with_tag(&rec_toolbar, "首页", "home");
        let (dyn_columns_btn, dyn_col_checks) = dyn_columns_menu();
        let dyn_ui = dyn_chrome(&dyn_home, dyn_columns_btn.upcast_ref(), &viewer);

        let this = Rc::new(Self {
            recommend_page,
            dynamics_page: dyn_ui.page,
            toasts,
            client,
            model: RefCell::new(FeedModel::new()),
            handlers,
            rec_refresh: rec.refresh,
            rec_spinner: rec.spinner,
            rec_stack: rec.stack,
            rec_status: rec.status,
            rec_status_spinner: rec.status_spinner,
            rec_retry: rec.retry.clone(),
            items,
            loading_update_queued: Cell::new(false),
            grid,
            vadj,
            dyn_refresh: dyn_ui.refresh,
            dyn_spinner: dyn_ui.spinner,
            active: Cell::new(Some(ActiveFeed::Recommend)),
            tab: Cell::new(HomeTab::Recommend),
            home_stack,
            discover,
            live,
            bangumi,
            cinema,
            logged_in: Cell::new(false),
            dyn_home,
            viewer,
            dyn_col_checks,
            feed_columns: Cell::new(layout.current().home.feed_columns),
            opening: Cell::new(false),
            open_gen: Cell::new(0),
        });

        let _ = home_ref.set(Rc::downgrade(&this));
        {
            let weak = Rc::downgrade(&this);
            breakpoint.connect_apply(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.discover.set_narrow(true);
                    this.live.set_narrow(true);
                    this.bangumi.set_narrow(true);
                    this.cinema.set_narrow(true);
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            breakpoint.connect_unapply(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.discover.set_narrow(false);
                    this.live.set_narrow(false);
                    this.bangumi.set_narrow(false);
                    this.cinema.set_narrow(false);
                }
            });
        }
        home_bin.add_breakpoint(breakpoint);
        this.apply_home_layout(&layout.current().home);
        {
            let weak = Rc::downgrade(&this);
            layout.subscribe_while(Box::new(move |cfg| {
                let Some(this) = weak.upgrade() else {
                    return false;
                };
                this.apply_home_layout(&cfg.home);
                true
            }));
        }
        let weak = Rc::downgrade(&this);
        crate::widgets::smooth_scroll::install_paginated(&scrolled, move || {
            let Some(home) = weak.upgrade().filter(|home| home.recommend_visible()) else {
                return false;
            };
            // Explicit input may retry after a failure or an empty streak.
            // begin_load still coalesces requests and respects a hard end.
            home.load_batch();
            home.model.borrow().is_loading()
        });
        this.bind_widgets(rec.retry);
        this.bind_dyn_columns(&layout, &dyn_columns_btn);
        this.bind_tabs(&tab_chips);
        this
    }

    fn bind_tabs(self: &Rc<Self>, chips: &[gtk4::ToggleButton; 7]) {
        for (chip, tab) in chips.iter().zip(HomeTab::ALL) {
            let this = Rc::downgrade(self);
            chip.connect_toggled(move |chip| {
                if !chip.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.select_tab(tab);
                }
            });
        }
        let this = Rc::downgrade(self);
        self.discover.connect_open(Rc::new(move |bvid| {
            if let Some(this) = this.upgrade() {
                this.start_open(bvid);
            }
        }));
        let this = Rc::downgrade(self);
        self.live.connect_open(Rc::new(move |room| {
            if let Some(this) = this.upgrade() {
                this.start_open(format!("https://live.bilibili.com/{room}"));
            }
        }));
        for pgc in [&self.bangumi, &self.cinema] {
            let this = Rc::downgrade(self);
            pgc.connect_open(Rc::new(move |id| {
                if let Some(this) = this.upgrade() {
                    this.start_open_pgc(bili_api::PgcRef { id, start: None });
                }
            }));
        }
    }

    /// Chip switch inside the home dest: show the tab, keep every other
    /// tab's list and scroll as they are, load the tab on its first show.
    fn select_tab(self: &Rc<Self>, tab: HomeTab) {
        if self.tab.replace(tab) == tab {
            return;
        }
        self.home_stack.set_visible_child_name(tab.name());
        self.sync_discover();
        if self.active.get() == Some(ActiveFeed::Recommend) {
            self.ensure_recommend();
        }
    }

    /// Tell the discovery tabs which one is selected and whether the home
    /// dest is on screen (hidden lists never load).
    fn sync_discover(&self) {
        let shown = self.active.get() == Some(ActiveFeed::Recommend);
        let tab = self.tab.get();
        self.discover.set_state(tab.discover(), shown);
        self.live.set_shown(shown && tab == HomeTab::Live);
        self.bangumi.set_shown(shown && tab == HomeTab::Bangumi);
        self.cinema.set_shown(shown && tab == HomeTab::Cinema);
    }

    /// The recommend grid is on screen (home dest and its 推荐 tab).
    fn recommend_visible(&self) -> bool {
        self.active.get() == Some(ActiveFeed::Recommend) && self.tab.get() == HomeTab::Recommend
    }

    pub fn recommend_page(&self) -> &adw::NavigationPage {
        &self.recommend_page
    }

    pub fn dynamics_page(&self) -> &adw::NavigationPage {
        &self.dynamics_page
    }

    pub fn connect_prepared(&self, f: Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>) {
        self.handlers.borrow_mut().open_prepared = Some(f);
    }

    pub fn connect_live(&self, f: Rc<dyn Fn(crate::live::LiveSession) -> anyhow::Result<()>>) {
        self.handlers.borrow_mut().open_live = Some(f);
    }

    /// Push a page of the 直播 tab (正在直播的关注) into the current nav.
    pub fn connect_push_page(&self, f: Rc<dyn Fn(&adw::NavigationPage)>) {
        self.live.connect_push_page(f);
    }

    pub fn connect_open_space(&self, f: Rc<dyn Fn(i64, String)>) {
        self.handlers.borrow_mut().open_space = Some(f);
    }

    pub fn connect_open_dynamic(&self, f: Rc<dyn Fn(String)>) {
        self.handlers.borrow_mut().open_dynamic = Some(f);
    }

    pub fn connect_open_article(&self, f: Rc<dyn Fn(bili_api::ArticleRef)>) {
        self.handlers.borrow_mut().open_article = Some(f);
    }

    pub fn connect_open_fav(&self, f: Rc<dyn Fn(i64, String)>) {
        self.handlers.borrow_mut().open_fav = Some(f);
    }

    pub fn connect_open_link(&self, f: LinkFn) {
        self.handlers.borrow_mut().open_link = Some(f);
    }

    pub fn set_logged_in(&self, logged_in: bool) {
        self.logged_in.set(logged_in);
        self.sync_dyn_shown();
        // Only the 直播 tab's follow block follows the login.
        self.live.set_logged_in(logged_in);
    }

    /// Window focus, for the dynamics destination's new-dynamics check.
    pub fn set_window_active(&self, active: bool) {
        self.dyn_home.set_window_active(active);
    }

    /// Which feed dest the outer stack is showing. Hidden feeds skip
    /// scroll/autofill so a dest switch cannot background-pull.
    pub fn set_active(&self, dynamics: Option<bool>) {
        self.active.set(match dynamics {
            Some(false) => Some(ActiveFeed::Recommend),
            Some(true) => Some(ActiveFeed::Dynamics),
            None => None,
        });
        self.sync_discover();
        self.sync_dyn_shown();
        if dynamics != Some(true) {
            // Leaving the dynamics destination: never come back to a
            // stale viewer (it also restores the nav's Esc-to-pop).
            self.viewer.close();
        }
    }

    /// The home dest became visible (or switched tab): restore recommend's
    /// grid vs empty end-state (boot / refresh already started its first
    /// load), or start a discovery tab's first load.
    pub fn ensure_recommend(&self) {
        match self.tab.get() {
            HomeTab::Live => {
                self.live.ensure();
                return;
            }
            HomeTab::Bangumi => {
                self.bangumi.ensure();
                return;
            }
            HomeTab::Cinema => {
                self.cinema.ensure();
                return;
            }
            HomeTab::Hot | HomeTab::Rank | HomeTab::Region => {
                self.discover.ensure();
                return;
            }
            HomeTab::Recommend => {}
        }
        if self.items.videos.get() > 0 {
            self.rec_status_spinner.stop();
            self.rec_stack.set_visible_child_name("grid");
        } else if self.model.borrow().end() {
            self.show_rec_empty();
        }
    }

    /// Dynamics lists may load only while their destination is on screen
    /// with a session.
    fn sync_dyn_shown(&self) {
        self.dyn_home
            .set_shown(self.logged_in.get() && self.active.get() == Some(ActiveFeed::Dynamics));
    }

    /// First visit (or empty after reset): show existing content, the
    /// empty end-state, or start loading. Login precheck is the shell's.
    pub fn ensure_dynamics(self: &Rc<Self>) {
        if !self.logged_in.get() {
            return;
        }
        self.dyn_home.ensure();
    }

    /// Refresh button / first boot / login: reset and reload recommend.
    pub fn refresh_recommend(self: &Rc<Self>) {
        self.model.borrow_mut().reset();
        self.items.clear();
        self.vadj.set_value(0.0);
        self.show_rec_loading();
        self.load_batch();
    }

    /// Shared by the header and F5. Keep the current sub-item and filters.
    pub fn refresh(self: &Rc<Self>) {
        match self.tab.get().refresh_target(self.opening.get()) {
            Some(HomeRefresh::Recommend) => self.refresh_recommend(),
            Some(HomeRefresh::Discover) => self.discover.refresh(),
            Some(HomeRefresh::Live) => self.live.refresh(),
            Some(HomeRefresh::Bangumi) => self.bangumi.refresh(),
            Some(HomeRefresh::Cinema) => self.cinema.refresh(),
            None => {}
        }
    }

    pub fn refresh_live_follow(&self, visible: &adw::NavigationPage) {
        if !self.opening.get() && self.logged_in.get() {
            self.live.refresh_follow_page(visible);
        }
    }

    /// Refresh button on the dynamics dest.
    pub fn refresh_dynamics(self: &Rc<Self>) {
        if self.opening.get() || !self.logged_in.get() {
            return;
        }
        self.viewer.close();
        self.dyn_home.refresh();
    }

    /// Drop dynamics content without requesting (logout). Next visit
    /// starts a fresh load.
    pub fn reset_dynamics(&self) {
        self.viewer.close();
        self.dyn_home.reset_all();
    }

    /// Guest mode / identity switch: discard late open results and reset
    /// personalized live and PGC channel recommendations.
    pub fn reset_for_identity(&self) {
        self.open_gen.set(self.open_gen.get().wrapping_add(1));
        self.opening.set(false);
        self.set_busy(false);
        self.live.reset_recommend();
        self.bangumi.reset_recommend();
        self.cinema.reset_recommend();
    }

    pub fn toast(&self, message: &str) {
        crate::toasts::show(&self.toasts, message);
    }

    fn bind_widgets(self: &Rc<Self>, rec_retry: gtk4::Button) {
        {
            let this = Rc::downgrade(self);
            self.rec_refresh.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.refresh();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.dyn_refresh.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.refresh_dynamics();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            rec_retry.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.load_batch();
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
                    this.queue_loading_row();
                    this.autofill_if_short();
                }
            });
        }
        if let Some(horizontal) = self.grid.hadjustment() {
            let weak = Rc::downgrade(self);
            horizontal.connect_changed(move |_| {
                if let Some(home) = weak.upgrade() {
                    home.queue_loading_row();
                }
            });
        }
        let weak = Rc::downgrade(self);
        self.grid.connect_map(move |_| {
            if let Some(home) = weak.upgrade() {
                home.queue_loading_row();
            }
        });
        self.rec_status_spinner.start();
    }

    /// Reflow the loading tail without disturbing existing videos.
    fn apply_home_layout(self: &Rc<Self>, home: &HomeLayout) {
        self.grid
            .set_max_columns(u32::from(home.feed_columns.max(1)));
        self.dyn_home.set_columns(home.dynamics_columns);
        self.feed_columns.set(home.feed_columns);
        self.queue_loading_row();
        // Reflect external changes (settings page, SIGUSR2). Only touch a
        // button that is not already active: its `toggled` then writes the
        // same value back, which `set_dynamics_columns` drops as a no-op.
        let index = usize::from(home.dynamics_columns.clamp(1, 3) - 1);
        if let Some(check) = self.dyn_col_checks.get(index)
            && !check.is_active()
        {
            check.set_active(true);
        }
    }

    /// Header column picker: a toggled-on button saves through the shared
    /// [`LayoutStore::set_dynamics_columns`]; the store's notify then runs
    /// `apply_home_layout` (columns + clamp, no reload, no scroll reset).
    fn bind_dyn_columns(self: &Rc<Self>, layout: &Rc<LayoutStore>, menu: &gtk4::MenuButton) {
        for (i, check) in self.dyn_col_checks.iter().enumerate() {
            let n = i as u8 + 1;
            let this = Rc::downgrade(self);
            let layout = Rc::downgrade(layout);
            let menu = menu.downgrade();
            check.connect_toggled(move |check| {
                if !check.is_active() {
                    return;
                }
                let (Some(this), Some(layout)) = (this.upgrade(), layout.upgrade()) else {
                    return;
                };
                if let Some(menu) = menu.upgrade() {
                    menu.popdown();
                }
                if let Err(e) = layout.set_dynamics_columns(n) {
                    tracing::warn!(error = %e, "cannot save dynamics columns");
                    this.toast(&format!("无法保存布局：{e}"));
                    // Show the value that is actually in effect again.
                    this.apply_home_layout(&layout.current().home);
                }
            });
        }
    }

    fn on_activate(self: &Rc<Self>, position: u32) {
        let Some(object) = self.items.store.item(position).and_downcast::<FeedObject>() else {
            return;
        };
        if object.is_disliked() {
            return; // the "not interested" mask is inert except 撤销
        }
        self.start_open(object.item().bvid.clone());
    }

    /// `vod::prepare_input_on` on tokio (videos, and live rooms from the
    /// 直播 tab); the grids stay inert and a header spinner runs until it
    /// settles. Success hands the prepared stream to the shell, which
    /// pushes the player / live page.
    fn start_open(self: &Rc<Self>, input: String) {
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

    fn start_open_pgc(self: &Rc<Self>, intent: bili_api::PgcRef) {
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
                tracing::warn!(error = %format!("{e:#}"), "open prepare failed");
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
        self.dyn_home.set_busy(busy);
        self.discover.set_sensitive(!busy);
        self.live.set_sensitive(!busy);
        self.bangumi.set_sensitive(!busy);
        self.cinema.set_sensitive(!busy);
        self.rec_refresh.set_sensitive(!busy);
        self.dyn_refresh.set_sensitive(!busy);
        for spinner in [&self.rec_spinner, &self.dyn_spinner] {
            spinner.set_visible(busy);
            if busy {
                spinner.start();
            } else {
                spinner.stop();
            }
        }
    }

    /// Range signals can fire inside GridView allocation. Defer list edits
    /// until GTK is done and recheck the current request after a refresh.
    fn queue_loading_row(self: &Rc<Self>) {
        if self.items.videos.get() == 0
            || !self.model.borrow().is_loading()
            || self.loading_update_queued.replace(true)
        {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(home) = weak.upgrade() {
                home.loading_update_queued.set(false);
                if home.model.borrow().is_loading() && home.grid.is_mapped() {
                    home.items.show_loading(&home.grid);
                }
            }
        });
    }

    /// Request the next batch (scroll trigger, retry button, auto-fill).
    fn load_batch(self: &Rc<Self>) {
        let Some(ticket) = self.model.borrow_mut().begin_load() else {
            return;
        };
        if self.items.videos.get() == 0 {
            self.show_rec_loading();
        } else {
            self.queue_loading_row();
        }
        let client = self.client.clone();
        let ps = batch_size(self.feed_columns.get());
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.home_feed(ticket.fresh_idx, ps).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            match result {
                Ok(Ok(items)) => this.on_loaded(ticket, items),
                Ok(Err(e)) => this.on_failed(ticket, &e.to_string()),
                Err(e) => this.on_failed(ticket, &format!("feed join: {e}")),
            }
        });
    }

    fn on_loaded(self: &Rc<Self>, ticket: LoadTicket, items: Vec<FeedItem>) {
        let Some(fresh) = self.model.borrow_mut().loaded(ticket, items) else {
            return; // refresh happened mid-flight
        };
        if fresh.is_empty()
            && self.recommend_visible()
            && self.model.borrow().should_skip_empty_page(
                self.vadj.upper(),
                self.vadj.value(),
                self.vadj.page_size(),
            )
        {
            // A fully filtered page cannot move the adjustment or re-arm
            // scrolling. Advance the cursor while demand is still visible.
            self.load_batch();
            return;
        }
        let objects: Vec<_> = fresh.into_iter().map(FeedObject::new).collect();
        self.items.replace_loading(&objects);
        if self.items.videos.get() == 0 {
            self.show_rec_empty();
            return;
        }
        self.rec_status_spinner.stop();
        self.rec_stack.set_visible_child_name("grid");
        // A grid shorter than the viewport never fires `value-changed`; the
        // next batch is pulled once layout has updated the adjustment.
        if self.model.borrow().can_autofill() {
            let this = Rc::downgrade(self);
            glib::idle_add_local_once(move || {
                if let Some(this) = this.upgrade() {
                    this.autofill_if_short();
                }
            });
        }
    }

    /// Pull the next batch when the grid is shorter than the viewport and
    /// no request is in flight. Shared by the post-load idle check and the
    /// adjustment's `changed` handler: a first batch that lands before the
    /// first layout makes the idle check see `page_size == 0`, and only
    /// the later `changed` (upper / page_size update) can revisit the
    /// decision. `begin_load` already merges duplicates, so no debounce.
    fn autofill_if_short(self: &Rc<Self>) {
        if !self.recommend_visible() {
            return; // another dest / tab is showing: no background pulls for a hidden grid
        }
        // Bind the decision first: `load_batch` borrows the model again
        // (see widgets spec and on_scroll).
        let fill = self.model.borrow().can_auto_page_recommendations(0.0)
            && content_shorter_than_viewport(self.vadj.upper(), self.vadj.page_size());
        if fill {
            self.load_batch();
        }
    }

    /// Grid activation: see [`dyn_action`] (a forward opens its own
    /// detail).
    fn on_dyn_activate(self: &Rc<Self>, object: &DynObject) {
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

    fn on_failed(self: &Rc<Self>, ticket: LoadTicket, message: &str) {
        if !self.model.borrow_mut().failed(ticket) {
            return;
        }
        self.items.replace_loading(&[]);
        if self.items.videos.get() == 0 {
            self.show_rec_failed(message);
        } else if self.recommend_visible() {
            self.toast(message);
        }
    }

    fn on_scroll(self: &Rc<Self>) {
        let adj = &self.vadj;
        let (upper, value, page) = (adj.upper(), adj.value(), adj.page_size());
        let remaining = upper - page - value;
        if !self.recommend_visible()
            || !self.model.borrow().can_auto_page_recommendations(remaining)
        {
            return; // In flight, exhausted, or clamped after failure.
        }
        // Bind the decision first: `load_batch` borrows the model again, and
        // a borrow held across the call would panic (see widgets spec).
        let should_load = self
            .model
            .borrow_mut()
            .scroll_should_load(upper, value, page);
        if should_load {
            self.load_batch();
        }
    }

    fn show_rec_loading(&self) {
        self.rec_retry.set_visible(false);
        self.rec_status.set_title("加载中");
        self.rec_status.set_description(None);
        self.rec_status.set_child(Some(&self.rec_status_spinner));
        self.rec_status_spinner.start();
        self.rec_stack.set_visible_child_name("status");
    }

    fn show_rec_failed(&self, message: &str) {
        self.rec_status_spinner.stop();
        self.rec_status.set_title("加载失败");
        self.rec_status.set_description(Some(message));
        self.rec_status.set_child(Some(&self.rec_retry));
        self.rec_retry.set_visible(true);
        self.rec_stack.set_visible_child_name("status");
    }

    fn show_rec_empty(&self) {
        self.rec_status_spinner.stop();
        self.rec_status.set_title("暂无内容");
        self.rec_status.set_description(None);
        self.rec_status.set_child(Some(&self.rec_retry));
        self.rec_retry.set_visible(true);
        self.rec_stack.set_visible_child_name("status");
    }
}

struct RecChrome {
    header: adw::HeaderBar,
    stack: gtk4::Stack,
    status: adw::StatusPage,
    status_spinner: gtk4::Spinner,
    retry: gtk4::Button,
    refresh: gtk4::Button,
    spinner: gtk4::Spinner,
}

/// Cap dynamics views at single-column card width × `columns` (centered on
/// wide displays: 560 / 1064 / 1568 px).
pub(crate) fn apply_dyn_clamp(clamp: &adw::ClampScrollable, columns: u8) {
    let max = dyn_clamp_max(columns);
    clamp.set_maximum_size(max);
    clamp.set_tightening_threshold(max);
}

/// Header column picker for the dynamics destination: a `MenuButton`
/// whose popover holds one radio group 「1 列 / 2 列 / 3 列」.
fn dyn_columns_menu() -> (gtk4::MenuButton, [gtk4::CheckButton; 3]) {
    let checks = ["1 列", "2 列", "3 列"].map(crate::widgets::popup_menu::check_row);
    checks[1].set_group(Some(&checks[0]));
    checks[2].set_group(Some(&checks[0]));
    let column = crate::widgets::popup_menu::body();
    for check in &checks {
        column.append(check);
    }
    let popover = crate::widgets::popup_menu::popover(&column);
    let button = gtk4::MenuButton::builder()
        .icon_name(crate::icons::GRID)
        .has_frame(false)
        .valign(gtk4::Align::Center)
        .css_classes([crate::theme::ICON_BTN])
        .tooltip_text("列数")
        .popover(&popover)
        .build();
    (button, checks)
}

fn install_home_tab_chips(
    header: &adw::HeaderBar,
    chips: &[gtk4::ToggleButton],
) -> gtk4::ScrolledWindow {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
    for chip in chips {
        row.append(chip);
    }
    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Never)
        .propagate_natural_width(true)
        .propagate_natural_height(true)
        .overlay_scrolling(true)
        .hexpand(true)
        .child(&row)
        .build();
    header.set_show_title(false);
    header.set_title_widget(None::<&gtk4::Widget>);
    header.pack_start(&scroll);
    scroll
}

fn build_rec_chrome(scrolled: &gtk4::ScrolledWindow) -> RecChrome {
    let refresh = gtk4::Button::builder()
        .icon_name(crate::icons::REFRESH)
        .css_classes(["flat", crate::theme::ICON_BTN])
        .tooltip_text("刷新")
        .valign(gtk4::Align::Center)
        .build();
    let spinner = gtk4::Spinner::builder().visible(false).build();
    let header = page_chrome::header_bar();
    header.pack_end(&refresh);
    header.pack_end(&spinner);
    header.set_title_widget(Some(&gtk4::Label::new(Some("首页"))));

    let status_spinner = gtk4::Spinner::new();
    status_spinner.set_size_request(32, 32);
    let retry = gtk4::Button::builder()
        .label("重试")
        .css_classes([crate::theme::STATUS_PILL])
        .build();
    let status = adw::StatusPage::builder()
        .title("加载中")
        .child(&status_spinner)
        .css_classes([crate::theme::STATUS_PAGE])
        .build();

    let stack = gtk4::Stack::new();
    stack.add_named(scrolled, Some("grid"));
    stack.add_named(&status, Some("status"));
    stack.set_visible_child_name("status");

    RecChrome {
        header,
        stack,
        status,
        status_spinner,
        retry,
        refresh,
        spinner,
    }
}

/// Header widgets of the dynamics destination that `Home` drives.
struct DynChrome {
    page: adw::NavigationPage,
    refresh: gtk4::Button,
    spinner: gtk4::Spinner,
}

/// Dynamics destination page: header [type chips / UP name | spinner,
/// refresh, column picker] over [`DynHome`]'s content, with the picture
/// viewer hosted over the whole page (header + content).
fn dyn_chrome(
    dyn_home: &DynHome,
    header_end: &gtk4::Widget,
    viewer: &Rc<ImageViewer>,
) -> DynChrome {
    let refresh = gtk4::Button::builder()
        .icon_name(crate::icons::REFRESH)
        .css_classes(["flat", crate::theme::ICON_BTN])
        .tooltip_text("刷新")
        .valign(gtk4::Align::Center)
        .build();
    let spinner = gtk4::Spinner::builder().visible(false).build();
    let header = page_chrome::header_bar();
    header.set_show_title(false);
    header.set_title_widget(None::<&gtk4::Widget>);
    header.pack_start(dyn_home.title());
    header.pack_end(header_end);
    header.pack_end(&refresh);
    header.pack_end(&spinner);
    let toolbar = page_chrome::page_toolbar(&header, &[], dyn_home.widget().upcast_ref());
    let child = host_viewer(toolbar.upcast_ref(), viewer);
    DynChrome {
        page: adw::NavigationPage::with_tag(&child, "动态", "dynamics"),
        refresh,
        spinner,
    }
}

/// Stack `viewer` over `content` in a new overlay (the page child). A
/// capture-phase key controller forwards arrows / Esc to the viewer, which
/// only consumes them while open (`Proceed` otherwise, so focus navigation
/// and the nav's Esc-to-pop are untouched when closed). Weak: the overlay
/// owns the controller. Shared with the space page.
pub(crate) fn host_viewer(content: &gtk4::Widget, viewer: &Rc<ImageViewer>) -> gtk4::Overlay {
    let overlay = gtk4::Overlay::new();
    overlay.set_child(Some(content));
    overlay.add_overlay(viewer.widget());
    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let viewer = Rc::downgrade(viewer);
    keys.connect_key_pressed(move |_, key, _, state| match viewer.upgrade() {
        Some(viewer) => viewer.on_key(key, state),
        None => glib::Propagation::Proceed,
    });
    overlay.add_controller(keys);
    overlay
}

/// Options for [`FeedGridView`] and [`build_grid`].
pub(crate) struct GridOptions {
    /// Called with `(mid, name)` when a card's owner line is clicked (home,
    /// search). `None` leaves the owner line inert.
    pub on_owner: Option<Rc<dyn Fn(i64, String)>>,
    /// Hide the owner line entirely (the whole page is one UP).
    pub hide_owner: bool,
    /// Card context menu (secondary click, Menu / Shift+F10). `None`: no
    /// menu.
    pub card_menu: Option<CardMenu>,
}

/// Card menu whose 稍后再看 adds the card's bvid (toast feedback); the item
/// is disabled without a session. Holds the overlay weakly. All cards of one
/// grid share a toast slot, so adding several in a row replaces the toast.
pub(crate) fn watch_later_menu(
    client: &Client,
    toasts: &adw::ToastOverlay,
    tab_open: Option<TabOpenHooks>,
) -> CardMenu {
    let add_client = client.clone();
    let toasts = toasts.downgrade();
    let slot: crate::watch_later::ToastSlot = Rc::default();
    let enabled_client = client.clone();
    CardMenu {
        on_watch_later: Rc::new(move |item: &FeedItem| {
            let Some(toasts) = toasts.upgrade() else {
                return;
            };
            if item.bvid.is_empty() {
                return;
            }
            crate::watch_later::add(&add_client, &toasts, &slot, item.bvid.clone(), |_| {});
        }),
        enabled: Rc::new(move || crate::watch_later::logged_in(&enabled_client)),
        dislike: None,
        tab_open,
    }
}

/// Whether `key` + `mods` is the context-menu key: Menu, or F10 with Shift.
pub(crate) fn is_menu_key(key: gtk4::gdk::Key, mods: gtk4::gdk::ModifierType) -> bool {
    key == gtk4::gdk::Key::Menu
        || (key == gtk4::gdk::Key::F10 && mods.contains(gtk4::gdk::ModifierType::SHIFT_MASK))
}

/// The card of the grid item that holds keyboard focus. Focus sits on the
/// list item widget (the card's parent), which is the grid's focus child.
pub(crate) fn focused_card(grid: &gtk4::GridView) -> Option<FeedCard> {
    grid.focus_child()
        .and_then(|item| item.first_child())
        .and_downcast::<FeedCard>()
}

/// Menu key / Shift+F10 on a focused grid item opens that card's menu.
/// The key is caught on the grid (bubble phase) and routed down to the card.
fn install_card_menu_keys(grid: &gtk4::GridView) {
    let keys = gtk4::EventControllerKey::new();
    let weak = grid.downgrade();
    keys.connect_key_pressed(move |_, key, _, mods| {
        if !is_menu_key(key, mods) {
            return glib::Propagation::Proceed;
        }
        let Some(grid) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        // Bubble phase only sees keys from inside the grid, but never steal
        // the key from a text field (search entry) should one end up there.
        let in_editable = grid
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|focus| focus.is::<gtk4::Editable>());
        let card = if in_editable {
            None
        } else {
            focused_card(&grid)
        };
        tracing::debug!(
            key = ?key.name(),
            in_editable,
            focus_child = grid.focus_child().map(|c| c.type_().name()),
            card_found = card.is_some(),
            "card grid: menu key"
        );
        match card {
            Some(card) => {
                card.popup_menu(None);
                glib::Propagation::Stop
            }
            None => glib::Propagation::Proceed,
        }
    });
    grid.add_controller(keys);
}

pub(crate) fn build_grid(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    opts: GridOptions,
) -> gtk4::GridView {
    let selection = gtk4::NoSelection::new(Some(items.clone()));
    let has_menu = opts.card_menu.is_some();

    let factory = gtk4::SignalListItemFactory::new();
    factory.connect_setup(move |_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        let card = FeedCard::new();
        card.set_show_owner(!opts.hide_owner);
        if let Some(menu) = &opts.card_menu {
            card.set_menu(menu.clone());
        }
        if let Some(on_owner) = &opts.on_owner {
            let on_owner = Rc::clone(on_owner);
            card.connect_owner_activated(move |_, mid, name| on_owner(mid, name.to_owned()));
        }
        list_item.set_child(Some(&card));
    });
    {
        let cache = Rc::clone(cache);
        factory.connect_bind(move |_, object| {
            let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
                return;
            };
            let Some(card) = list_item.child().and_downcast::<FeedCard>() else {
                return;
            };
            let video = list_item.item().and_downcast::<FeedObject>();
            list_item.set_activatable(video.is_some());
            list_item.set_selectable(video.is_some());
            list_item.set_focusable(video.is_some());
            if let Some(video) = video {
                card.bind(&video, &cache);
            } else {
                card.bind_placeholder();
            }
        });
    }
    factory.connect_unbind(|_, object| {
        let Some(list_item) = object.downcast_ref::<gtk4::ListItem>() else {
            return;
        };
        if let Some(card) = list_item.child().and_downcast::<FeedCard>() {
            card.unbind();
        }
    });

    let grid = gtk4::GridView::new(Some(selection), Some(factory));
    grid.add_css_class(FEED_GRID);
    grid.set_min_columns(1);
    grid.set_max_columns(6);
    grid.set_single_click_activate(true);
    grid.set_hexpand(true);
    grid.set_vexpand(true);
    if has_menu {
        install_card_menu_keys(&grid);
    }
    grid
}

/// GridView of [`FeedCard`]s (and of the other cards sharing its shell:
/// user and dynamics cards): libadwaita's child padding and hover /
/// selected / focus styling are cleared; the card takes the whole cell
/// (`FEED_CELL_WIDTH`) and draws hover and focus itself.
pub(crate) const FEED_GRID: &str = "bilinux-feed-grid";

/// Opens the picture viewer on a card's pictures at an index.
pub(crate) type DynPicFn = Rc<dyn Fn(Rc<[DynPic]>, usize)>;

/// Runs a [`DynAction`] on the page owning a dynamics grid (a forward's
/// original block, see [`crate::feed_model::entry_orig_action`]).
pub(crate) type DynOrigFn = Rc<dyn Fn(DynAction)>;

/// Dynamics grid factory: every entry kind binds onto a recycled
/// `DynCard`. Card clicks go through the grid's `activate` (see
/// [`crate::feed_model::dyn_action`]); the avatar / name and a forward's
/// "@author" call `on_owner` with `(mid, name)`; picture clicks call
/// `on_pic` with the clicked post's pictures (a forward's original for
/// nested pictures), resolved from the bound item at click time. A click
/// on a forward's available original calls `on_orig` with
/// [`crate::feed_model::entry_orig_action`] of the bound item. @ / links
/// in the bodies call `on_link` (and do not activate the item). The cards'
/// like / forward buttons go to `actions` (`None`: read-only). Shared with
/// the space page's dynamics tab.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_dyn_grid(
    items: &gio::ListStore,
    cache: &Rc<CoverCache>,
    on_owner: Option<Rc<dyn Fn(i64, String)>>,
    on_pic: Option<DynPicFn>,
    on_orig: Option<DynOrigFn>,
    on_link: Option<LinkFn>,
    actions: Option<Rc<DynActions>>,
    tab_open: Option<TabOpenHooks>,
) -> DynGrid {
    crate::theme::install();
    let view = DynMasonryView::new(
        items,
        cache,
        DynMasonryCallbacks {
            on_owner,
            on_pic,
            on_orig,
            on_link,
            tab_open,
        },
        actions,
    );
    DynGrid { view }
}

pub(crate) struct DynGrid {
    pub view: DynMasonryView,
}

impl DynGrid {
    pub(crate) fn apply_columns(&self, clamp: &adw::ClampScrollable, columns: u8) {
        self.view.set_max_columns(columns);
        apply_dyn_clamp(clamp, columns);
    }

    pub(crate) fn set_sensitive(&self, sensitive: bool) {
        self.view.set_sensitive(sensitive);
    }

    pub(crate) fn connect_activate<F: Fn(&DynMasonryView, u32) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.view.connect_activate(f)
    }

    #[cfg(test)]
    pub(crate) fn max_columns(&self) -> u8 {
        self.view.max_columns()
    }
}

pub(crate) fn install_css() {
    // One provider per process (see pages::player::install_css).
    use std::cell::Cell;
    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    INSTALLED.with(|installed| {
        if installed.get() {
            return;
        }
        let Some(display) = gtk4::gdk::Display::default() else {
            return;
        };
        let provider = crate::theme::new_provider("home");
        provider.load_from_string(CSS);
        gtk4::style_context_add_provider_for_display(
            &display,
            &provider,
            crate::theme::APP_STYLE_PRIORITY,
        );
        installed.set(true);
    });
}

// Over-media badge colors follow the OSD exception (see the osd spec): a
// translucent black pill with white text stays legible on any cover; the
// dynamics video bar's gradient is the same exception. Feed-card geometry
// and type scale: ui/visual-system.md (margin / padding constants in
// feed_model.rs; the shadow is drawn in FeedCard::snapshot, not CSS).
pub(crate) const CSS: &str = "\
.bilinux-duration {
  background-color: rgb(0 0 0 / 0.62); color: white;
  font-size: 11px; font-weight: 600;
  min-height: 18px; border-radius: var(--bilinux-radius-pill); padding: 0 6px;
  font-feature-settings: \"tnum\";
}
.bilinux-rank.bilinux-rank-top {
  background-color: var(--accent-bg-color); color: var(--accent-fg-color);
}
.bilinux-feed-dimmed {
  opacity: 0.2;
}
gridview.bilinux-feed-grid > child {
  background: none; box-shadow: none; outline: none; padding: 0;
}
.bilinux-feed-card {
  background-color: var(--card-bg-color); color: var(--card-fg-color);
  border-radius: var(--bilinux-radius-2xl);
  outline: 0 solid transparent; outline-offset: 2px;
}
.bilinux-feed-card.bilinux-media-card {
  background-color: transparent; color: var(--window-fg-color);
  border-radius: var(--bilinux-radius-lg); padding: 0;
}
gridview.bilinux-feed-grid > child:focus:focus-visible .bilinux-feed-card,
.bilinux-feed-grid > .bilinux-feed-grid-item:focus:focus-visible .bilinux-feed-card {
  outline: 2px solid var(--bilinux-focus-ring); outline-offset: 2px;
}
gridview.bilinux-feed-grid > child:focus:focus-visible .bilinux-feed-card.bilinux-media-card,
.bilinux-feed-grid > .bilinux-feed-grid-item:focus:focus-visible .bilinux-feed-card.bilinux-media-card {
  outline-offset: 6px;
}
.bilinux-feed-grid > .bilinux-feed-grid-item,
.bilinux-dyn-masonry > .bilinux-masonry-item {
  outline: none;
}
.bilinux-dyn-masonry > .bilinux-masonry-item:focus:focus-visible .bilinux-feed-card {
  outline: 2px solid var(--bilinux-focus-ring); outline-offset: 2px;
}
.bilinux-cover {
  background-color: transparent;
  color: color-mix(in srgb, var(--window-fg-color) 10%, var(--card-bg-color));
  border-radius: var(--bilinux-radius-lg);
}
.bilinux-feed-title {
  font-size: 14px; font-weight: 600; line-height: 1.4;
}
.bilinux-stats-row {
  color: color-mix(in srgb, currentColor var(--dim-opacity), transparent);
}
.bilinux-feed-caption, .bilinux-feed-caption label {
  font-size: 12px; font-weight: 400; line-height: 16px;
}
.bilinux-dyn-stat {
  font-size: 14px; line-height: 20px;
  font-feature-settings: \"tnum\";
}
.bilinux-stat-num {
  font-size: 15px; font-weight: 700;
  font-feature-settings: \"tnum\";
}
.bilinux-dyn-video-bar {
  background-color: transparent;
  background-image: linear-gradient(
    to top,
    var(--bilinux-scrim-bar) 0%,
    color-mix(in srgb, var(--bilinux-scrim-bar) 45%, transparent) 55%,
    transparent 100%
  );
  min-height: 0;
  padding: 16px 8px 6px 10px;
}
.bilinux-dyn-video-bar .bilinux-duration {
  min-height: 22px; border-radius: var(--bilinux-radius-pill);
}
.bilinux-dyn-video-bar label {
  color: white; font-size: 13px;
  text-shadow: 0 1px 2px var(--bilinux-scrim-bar);
  font-feature-settings: \"tnum\";
}
";

#[cfg(test)]
mod tests {
    use super::*;
    use gtk4::gdk::{Key, ModifierType};

    #[test]
    fn refresh_routes_each_visible_home_tab_unless_opening() {
        use HomeRefresh::*;
        assert_eq!(
            HomeTab::ALL.map(|tab| tab.refresh_target(false)),
            [
                Recommend, Discover, Discover, Discover, Live, Bangumi, Cinema
            ]
            .map(Some)
        );
        assert!(
            HomeTab::ALL
                .iter()
                .all(|tab| tab.refresh_target(true).is_none())
        );
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn home_header_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        crate::theme::apply_appearance(
            crate::appearance::UiStyle::Bilinux,
            crate::appearance::PaletteMode::Design,
        );
        crate::theme::install();
        gtk4::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        for width in [600, 800, 1280] {
            let chrome = build_rec_chrome(&gtk4::ScrolledWindow::new());
            let chips = HomeTab::ALL.map(|tab| group_chip(tab.label()));
            for chip in &chips[1..] {
                chip.set_group(Some(&chips[0]));
            }
            chips[0].set_active(true);
            let scroll = install_home_tab_chips(&chrome.header, &chips);
            let toolbar = page_chrome::page_toolbar(&chrome.header, &[], chrome.stack.upcast_ref());
            let page = adw::NavigationPage::with_tag(&toolbar, "首页", "home");
            assert!(!chrome.header.shows_title());
            assert!(chrome.header.title_widget().is_none());
            assert!(chrome.header.has_css_class(crate::theme::PAGE_HEADER));
            assert_eq!(toolbar.top_bar_style(), adw::ToolbarStyle::Flat);
            assert!(toolbar.has_css_class(crate::theme::PAGE_TOOLBAR));
            assert!(
                toolbar
                    .content()
                    .unwrap()
                    .has_css_class(crate::theme::PAGE_SURFACE)
            );
            assert_eq!(scroll.hscrollbar_policy(), gtk4::PolicyType::Automatic);
            assert_eq!(scroll.vscrollbar_policy(), gtk4::PolicyType::Never);
            assert!(chrome.refresh.has_css_class(crate::theme::ICON_BTN));
            assert_eq!(chrome.refresh.tooltip_text().as_deref(), Some("刷新"));
            chrome.spinner.set_visible(true);
            let window = gtk4::Window::builder()
                .default_width(width)
                .default_height(200)
                .child(&page)
                .build();
            window.present();
            let context = glib::MainContext::default();
            let start = std::time::Instant::now();
            while start.elapsed() < std::time::Duration::from_millis(150) {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            assert_eq!(
                window.width(),
                width,
                "chips must not increase the minimum width"
            );
            assert_eq!(chips[0].height(), 32);
            assert_eq!((chrome.refresh.width(), chrome.refresh.height()), (32, 32));
            let adjustment = scroll.hadjustment();
            let end = (adjustment.upper() - adjustment.page_size()).max(0.0);
            adjustment.set_value(end);
            assert_eq!(
                adjustment.value(),
                end,
                "overflow remains horizontally scrollable"
            );
            if width == 1280 {
                assert_eq!(end, 0.0, "all seven chips fit at the wide size");
            }
            let chip_bounds = scroll.compute_bounds(&chrome.header).unwrap();
            let spinner_bounds = chrome.spinner.compute_bounds(&chrome.header).unwrap();
            let refresh_bounds = chrome.refresh.compute_bounds(&chrome.header).unwrap();
            assert!(chip_bounds.x() + chip_bounds.width() <= spinner_bounds.x());
            assert!(spinner_bounds.x() + spinner_bounds.width() <= refresh_bounds.x());
            assert!(refresh_bounds.x() + refresh_bounds.width() <= chrome.header.width() as f32);
            window.destroy();
        }
        let (columns_btn, _) = dyn_columns_menu();
        assert!(!columns_btn.has_frame());
        assert!(columns_btn.has_css_class(crate::theme::ICON_BTN));
        let (_, cw, _, _) = columns_btn.measure(gtk4::Orientation::Horizontal, -1);
        let (_, ch, _, _) = columns_btn.measure(gtk4::Orientation::Vertical, -1);
        assert_eq!((cw, ch), (32, 32));
    }

    #[test]
    fn menu_key_is_menu_or_shift_f10() {
        assert!(is_menu_key(Key::Menu, ModifierType::empty()));
        assert!(is_menu_key(Key::F10, ModifierType::SHIFT_MASK));
        // NumLock (Mod2) is on in the user's niri config.
        assert!(is_menu_key(
            Key::F10,
            ModifierType::SHIFT_MASK | ModifierType::from_bits_truncate(1 << 4)
        ));
        assert!(!is_menu_key(Key::F10, ModifierType::empty()));
        assert!(!is_menu_key(Key::F9, ModifierType::SHIFT_MASK));
    }
}
