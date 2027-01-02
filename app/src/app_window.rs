//! Main browsing window shell: a persistent rail plus destination
//! `adw::NavigationView`s inside a `gtk::Stack`. Rail side, order, and
//! visibility come from `layout.json` via [`LayoutStore`].
//!
//! Playback (VOD, PGC, and Live) runs in the independent
//! [`crate::player_window::PlayerWindow`] coordinated by
//! [`crate::app_coordinator::AppCoordinator`]. All child callbacks capture
//! `Weak<AppWindow>` and the controller lifetime is anchored to
//! `window.connect_destroy`, so closing the browsing window releases it
//! immediately while the playback window keeps running.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::VideoPath;
use crate::app_coordinator::{AppCoordinator, is_quit_shortcut_for_window};
use crate::appearance::AppearanceState;
use crate::layout_config::{NavId, NavLayout};
use crate::link_open::{LinkFn, LinkHooks, LinkRouter, RichLink};
use crate::msg_alert::MsgBadge;
use crate::msg_model::MsgTab;
use crate::pages::account::{self, LoginState};
use crate::pages::article::{self as article_page, ArticleHooks, ArticlePage};
use crate::pages::article_list::{ArticleListHooks, ArticleListPage};
use crate::pages::dynamic::{DynHooks, DynPage};
use crate::pages::fans::FansPage;
use crate::pages::fav::FavPage;
use crate::pages::fav_folders::FavFoldersPage;
use crate::pages::follow::FollowPage;
use crate::pages::history::HistoryPage;
use crate::pages::home::Home;
use crate::pages::later::LaterPage;
use crate::pages::messages::MessagesPage;
use crate::pages::search::SearchPage;
use crate::pages::season::{SeasonPage, SeasonViewer};
use crate::pages::settings;
use crate::pages::space::SpacePage;
use crate::runtime;
use crate::stats::Stats;
use crate::subscribe_button::{OnSubscriptionChanged, SubTarget};
use crate::tab_open::TabOpenHooks;
use crate::vod;
use crate::widgets::page_chrome;
use crate::widgets::rail::Rail;
use crate::widgets::reply_composer::BackGuard;

/// Mouse back side-button (X11 / Wayland BTN_SIDE = 8).
const BUTTON_BACK: u32 = 8;
/// Toast shown when mouse back is swallowed to protect an unsent comment draft.
const DRAFT_BACK_TOAST: &str = "评论框有未发送内容，已拦截后退";
/// `dest_stack` child name for the dedicated cross-window browsing stack.
const EXTERNAL_STACK_NAME: &str = "external";
/// Tag of the invisible sentinel root page at the bottom of the external stack.
const EXTERNAL_ROOT_TAG: &str = "external-root";

fn is_refresh_shortcut(key: gdk::Key, mods: gdk::ModifierType) -> bool {
    key == gdk::Key::F5 && crate::shortcuts::ShortcutMods::from_gdk(mods).is_empty()
}

fn refresh_blocked(viewer: bool, editing: bool, comment: BackGuard) -> bool {
    viewer || editing || comment != BackGuard::Allow
}

fn editing_input(window: &gtk4::Window) -> bool {
    GtkWindowExt::focus(window).is_some_and(|focus| {
        focus.ancestor(gtk4::SearchEntry::static_type()).is_none()
            && (focus.ancestor(gtk4::Editable::static_type()).is_some()
                || focus.ancestor(gtk4::TextView::static_type()).is_some()
                || focus.ancestor(gtk4::Popover::static_type()).is_some())
    })
}

#[derive(Debug, PartialEq, Eq)]
enum RefreshRoute {
    Root(NavId),
    Pushed,
}

fn refresh_route(root: Option<NavId>, logged_in: bool) -> Option<RefreshRoute> {
    match root {
        None => Some(RefreshRoute::Pushed),
        Some(NavId::Settings) => None,
        Some(NavId::Dynamics | NavId::Messages | NavId::Mine) if !logged_in => None,
        Some(dest) => Some(RefreshRoute::Root(dest)),
    }
}

struct DestNav {
    view: adw::NavigationView,
    root: adw::NavigationPage,
}

pub struct AppWindow {
    coordinator: Rc<AppCoordinator>,
    /// Weak ref to the top-level GTK window (owned by `adw::Application`) so
    /// the window's `destroy` handler holding `Rc<AppWindow>` never forms a
    /// GObject ↔ `Rc` reference cycle.
    window: glib::WeakRef<adw::ApplicationWindow>,
    shell: gtk4::Box,
    dest_stack: crate::widgets::detached_stack::DetachedStack,
    navs: RefCell<HashMap<NavId, DestNav>>,
    /// Dedicated browsing stack for cross-window links from `PlayerWindow`
    /// (UP space, dynamic detail, article) so they never push onto main
    /// destination stacks. Lazily created on first cross-window open.
    external: RefCell<Option<DestNav>>,
    external_active: Cell<bool>,
    rail: Rail,
    /// Rail 动态 unread badge (no timer; see `dyn_alert`).
    dyn_badge: Rc<crate::dyn_alert::DynBadge>,
    /// Shared message counts and desktop notifications (see `msg_alert`).
    msg_badge: Rc<MsgBadge>,
    visible_dest: Cell<NavId>,
    toasts: adw::ToastOverlay,
    /// Shared cross-window background-open / replace-active handle for every
    /// browsing page hosted by this window (holds weak references only).
    tab_open: TabOpenHooks,
    /// Main-window-only paint counter for idle browsing (`paints=0`); kept
    /// separate from `AppCoordinator::stats()` so main-window toasts or
    /// scrolling never contaminate the playback window's `paints` counter.
    stats: Arc<Stats>,
    home: Rc<Home>,
    /// Search destination root; new keywords `restart` this page.
    search: Rc<SearchPage>,
    /// Mine destination root; built on first select, never popped.
    account: RefCell<Option<Rc<account::AccountPage>>>,
    /// Messages destination root; built on first select, never popped.
    messages: RefCell<Option<Rc<MessagesPage>>>,
    /// A video opened from the messages page is being prepared (one at a
    /// time).
    msg_opening: Cell<bool>,
    /// Pushed space pages, any number and in any stack (space →
    /// dynamic detail → another space); each is dropped when popped. Their
    /// handlers capture the page weakly, so the shell must own every one
    /// still in a stack.
    spaces: RefCell<Vec<Rc<SpacePage>>>,
    /// Pushed season/series detail pages (space → season → player); each is
    /// dropped when popped.
    season_pages: RefCell<Vec<Rc<SeasonPage>>>,
    /// Pushed followings list; covering it with a space page keeps it alive.
    follow: RefCell<Option<Rc<FollowPage>>>,
    /// Pushed fans list. Independent of the follow slot.
    fans: RefCell<Option<Rc<FansPage>>>,
    /// Pushed watch-later list.
    later: RefCell<Option<Rc<LaterPage>>>,
    /// Pushed watch-history list.
    history: RefCell<Option<Rc<HistoryPage>>>,
    /// Pushed created-folder list.
    fav_folders: RefCell<Option<Rc<FavFoldersPage>>>,
    /// Pushed favourite-folder contents.
    fav: RefCell<Option<Rc<FavPage>>>,
    /// Pushed dynamic detail pages, any number and in any stack (detail →
    /// space → another detail); each is torn down and dropped when popped.
    dynamic_pages: RefCell<Vec<Rc<DynPage>>>,
    /// Makes dynamic page tags unique (one dynamic can be stacked twice).
    dynamic_serial: Cell<u64>,
    /// Pushed article pages, any number and in any stack; each is torn
    /// down and dropped when popped.
    article_pages: RefCell<Vec<Rc<ArticlePage>>>,
    /// Makes article page tags unique.
    article_serial: Cell<u64>,
    /// Pushed article collection pages; each is torn down and dropped when popped.
    article_list_pages: RefCell<Vec<Rc<ArticleListPage>>>,
    /// Makes article collection page tags unique.
    article_list_serial: Cell<u64>,
    paint_report: RefCell<Option<glib::SourceId>>,
    /// Rich-text link router shared by comments and dynamic bodies; built
    /// on first use (it holds the shell weakly).
    link_router: std::cell::OnceCell<Rc<LinkRouter>>,
}

impl AppWindow {
    /// Entry point for `Command::Home` and `--leak-selftest`: constructs the
    /// process-wide [`AppCoordinator`], opens the browsing window, and boots
    /// the stored session once. `None` only if the API client cannot be built.
    pub fn present(
        app: &adw::Application,
        qr_ttl: Duration,
        hwdec: String,
        video_path: VideoPath,
    ) -> Option<Rc<Self>> {
        let coordinator = AppCoordinator::new(app, qr_ttl, hwdec, video_path)?;
        let main = coordinator.ensure_main_window();
        coordinator.boot_session();
        Some(main)
    }

    /// Build a browsing window backed by `coordinator` (used both at startup
    /// and when the playback window recreates a closed browsing window).
    pub(crate) fn new_on(coordinator: Rc<AppCoordinator>) -> Rc<Self> {
        let client = coordinator.client().clone();
        let layout = Rc::clone(coordinator.layout());
        let cover_cache = Rc::clone(coordinator.cover_cache());
        let dyn_store = Rc::clone(coordinator.dyn_store());

        let nav_layout = layout.current().nav;
        let visible = nav_layout.visible_ids();
        let first = visible[0];
        let position = nav_layout.position;
        page_chrome::set_show_page_window_controls(position != crate::layout_config::RailSide::Top);

        let toasts = adw::ToastOverlay::new();
        let window = adw::ApplicationWindow::builder()
            .application(coordinator.app())
            .title("bilinux")
            .default_width(1280)
            .default_height(720)
            .content(&toasts)
            .build();

        let stats = Arc::new(Stats::from_env());
        let tab_open = TabOpenHooks::for_main(&coordinator, &toasts);
        let home = Home::new(
            client.clone(),
            toasts.clone(),
            Rc::clone(&cover_cache),
            Rc::clone(&layout),
            Rc::clone(&dyn_store),
            Some(tab_open.clone()),
        );
        let search = SearchPage::new(
            client.clone(),
            Rc::clone(&cover_cache),
            toasts.clone(),
            "",
            Some(tab_open.clone()),
        );

        let dest_stack = crate::widgets::detached_stack::DetachedStack::new();
        dest_stack.set_hexpand(true);
        dest_stack.set_vexpand(true);

        let rail = Rail::new(&nav_layout.visible_destinations(), position);
        let dyn_badge = crate::dyn_alert::DynBadge::new(
            client.clone(),
            &rail,
            AppearanceState::get().dyn_rail_badge(),
        );
        let msg_badge = Rc::clone(coordinator.msg_badge());
        let shell = gtk4::Box::new(position.shell_orientation(), 0);
        page_chrome::apply_shell_side(&shell, position);
        if position.rail_first() {
            shell.append(&rail);
            shell.append(&dest_stack);
        } else {
            shell.append(&dest_stack);
            shell.append(&rail);
        }
        toasts.set_child(Some(&shell));

        let this = Rc::new(Self {
            coordinator,
            window: window.downgrade(),
            shell,
            dest_stack,
            navs: RefCell::new(HashMap::new()),
            external: RefCell::new(None),
            external_active: Cell::new(false),
            rail,
            dyn_badge,
            msg_badge,
            visible_dest: Cell::new(first),
            toasts,
            tab_open,
            stats,
            home,
            search,
            account: RefCell::new(None),
            messages: RefCell::new(None),
            msg_opening: Cell::new(false),
            spaces: RefCell::new(Vec::new()),
            season_pages: RefCell::new(Vec::new()),
            follow: RefCell::new(None),
            fans: RefCell::new(None),
            later: RefCell::new(None),
            history: RefCell::new(None),
            fav_folders: RefCell::new(None),
            fav: RefCell::new(None),
            dynamic_pages: RefCell::new(Vec::new()),
            dynamic_serial: Cell::new(0),
            article_pages: RefCell::new(Vec::new()),
            article_serial: Cell::new(0),
            article_list_pages: RefCell::new(Vec::new()),
            article_list_serial: Cell::new(0),
            paint_report: RefCell::new(None),
            link_router: std::cell::OnceCell::new(),
        });

        {
            let weak = Rc::downgrade(&this);
            this.home
                .connect_prepared(Rc::new(move |prepared| match weak.upgrade() {
                    Some(this) => this.push_player(prepared),
                    None => Ok(()),
                }));
        }
        {
            let weak = Rc::downgrade(&this);
            this.home.connect_open_space(Rc::new(move |mid, name| {
                if let Some(this) = weak.upgrade() {
                    this.open_space(mid, name);
                }
            }));
        }
        {
            let weak = Rc::downgrade(&this);
            this.home
                .connect_live(Rc::new(move |session| match weak.upgrade() {
                    Some(this) => this.push_live(session),
                    None => Ok(()),
                }));
        }
        {
            // 正在直播的关注: pushed like any other page (no `add` first).
            let weak = Rc::downgrade(&this);
            this.home.connect_push_page(Rc::new(move |page| {
                if let Some(this) = weak.upgrade() {
                    this.current_nav().push(page);
                }
            }));
        }
        this.home.connect_open_dynamic(this.open_dynamic_fn());
        this.home.connect_open_article(this.open_article_fn());
        this.home.connect_open_fav(this.open_fav_fn());
        this.home.connect_open_link(this.link_fn());
        this.search.connect_open_article(this.open_article_fn());
        {
            let weak = Rc::downgrade(&this);
            this.search
                .connect_prepared(Rc::new(move |prepared| match weak.upgrade() {
                    Some(this) => this.push_player(prepared),
                    None => Ok(()),
                }));
        }
        {
            let weak = Rc::downgrade(&this);
            this.search
                .connect_live(Rc::new(move |session| match weak.upgrade() {
                    Some(this) => this.push_live(session),
                    None => Ok(()),
                }));
        }
        {
            let weak = Rc::downgrade(&this);
            this.search.connect_open_space(Rc::new(move |mid, name| {
                if let Some(this) = weak.upgrade() {
                    this.open_space(mid, name);
                }
            }));
        }
        {
            let weak = Rc::downgrade(&this);
            this.rail.connect_selected(Rc::new(move |dest| {
                if let Some(this) = weak.upgrade() {
                    this.on_rail_selected(dest);
                }
            }));
        }
        {
            let weak = Rc::downgrade(&this);
            this.rail.connect_reselected(Rc::new(move |dest| {
                if dest == NavId::Search
                    && let Some(this) = weak.upgrade()
                {
                    this.maybe_focus_search();
                }
            }));
        }

        {
            let weak = Rc::downgrade(&this);
            this.coordinator
                .layout()
                .subscribe_while(Box::new(move |cfg| {
                    let Some(this) = weak.upgrade() else {
                        return false;
                    };
                    this.apply_nav(&cfg.nav);
                    true
                }));
        }

        this.msg_badge
            .attach_window(&this, &this.rail, visible.contains(&NavId::Messages));
        // Apply the coordinator's current login state before showing the first
        // destination (essential when recreating a closed browsing window).
        let login = this.coordinator.login_state();
        this.apply_login(&login);
        this.show_dest(first);
        // On initial startup `boot_session()` will call `on_boot_login()` →
        // `refresh_recommend()`. Once settled, a recreated browsing window must
        // kick off its own initial recommend batch immediately.
        if this.coordinator.is_session_settled() {
            this.home.refresh_recommend();
        }

        {
            // Window focus: the badge's throttled re-check and the dynamics
            // page's in-page check both follow it.
            let weak = Rc::downgrade(&this);
            window.connect_notify_local(Some("is-active"), move |w, _| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                let active = w.is_active();
                this.home.set_window_active(active);
                if active {
                    this.dyn_badge.window_activated();
                    this.msg_badge.window_activated();
                }
            });
            this.home.set_window_active(window.is_active());
        }
        {
            let weak = Rc::downgrade(&this);
            AppearanceState::get().connect_dyn_rail_badge_while(&window, move |_, on| {
                if let Some(this) = weak.upgrade() {
                    this.dyn_badge.set_enabled(on);
                }
            });
        }

        // Capture phase: active ReplyText selection handles Ctrl+C / Escape
        // before child Capture/Bubble handlers (CommentsPanel Esc-to-leave-thread,
        // AdwNavigationView pop-on-escape), while yielding to editable inputs,
        // open popovers, and open ImageViewer overlays.
        let selection_keys = gtk4::EventControllerKey::new();
        selection_keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let win_weak = window.downgrade();
            selection_keys.connect_key_pressed(move |_, key, _, mods| match win_weak.upgrade() {
                Some(window) => {
                    crate::widgets::reply_text::handle_window_key(window.upcast_ref(), key, mods)
                }
                None => glib::Propagation::Proceed,
            });
        }
        window.add_controller(selection_keys);

        // Bubble after focused inputs and their IM contexts have handled the key.
        let keys = gtk4::EventControllerKey::new();
        {
            let weak = Rc::downgrade(&this);
            keys.connect_key_pressed(move |ctrl, key, _, mods| {
                let Some(window) = ctrl.widget().and_downcast::<gtk4::Window>() else {
                    return glib::Propagation::Proceed;
                };
                if is_refresh_shortcut(key, mods) {
                    if let Some(this) = weak.upgrade()
                        && !refresh_blocked(
                            crate::widgets::image_viewer::any_open_in(&window),
                            editing_input(&window),
                            this.visible_comment_back_guard(),
                        )
                    {
                        this.refresh_visible();
                    }
                    return glib::Propagation::Stop;
                }
                if is_quit_shortcut_for_window(&window, key, mods)
                    && let Some(this) = weak.upgrade()
                {
                    this.coordinator.quit_all();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            });
        }
        window.add_controller(keys);
        reset_stale_focus_chain(window.upcast_ref());

        // Capture-phase mouse back-button guard on `dest_stack`: runs before
        // `AdwNavigationView` so an active comment draft or focused input is
        // never discarded by accidental side-button presses, while keeping
        // header back buttons (`can_pop`) untouched.
        {
            let guard_weak = Rc::downgrade(&this);
            let toast_weak = Rc::downgrade(&this);
            install_mouse_back_guard(
                &this.dest_stack,
                move || {
                    guard_weak
                        .upgrade()
                        .map_or(BackGuard::Allow, |this| this.visible_comment_back_guard())
                },
                move || {
                    if let Some(this) = toast_weak.upgrade() {
                        this.toast(DRAFT_BACK_TOAST);
                    }
                },
            );
        }

        // Anchor controller lifetime to the GTK window (zero Rc ↔ GObject cycles):
        // releasing `hold` in `close-request` (with `destroy` as fallback) drops
        // `AppWindow` immediately when the window closes while `PlayerWindow` stays open.
        let hold: Rc<RefCell<Option<Rc<Self>>>> = Rc::new(RefCell::new(Some(Rc::clone(&this))));
        {
            let hold = Rc::clone(&hold);
            window.connect_close_request(move |_| {
                if let Some(this) = hold.borrow_mut().take() {
                    crate::toasts::flush_undo_toasts_on(&this.toasts);
                    this.coordinator.on_window_close_request();
                    this.teardown_on_destroy();
                }
                glib::Propagation::Proceed
            });
        }

        if this.stats.enabled() {
            let stats = Arc::clone(&this.stats);
            window.connect_realize({
                let stats = Arc::clone(&stats);
                move |w| stats.attach_paint_counter(w)
            });
            // Paints-only 1 Hz line while no playback window is active (the
            // playback window runs the full reporter against its own counter).
            let coord = Rc::downgrade(&this.coordinator);
            if let Some(id) = stats.start_paint_reporter(move || {
                coord.upgrade().is_some_and(|c| c.has_active_player())
            }) {
                *this.paint_report.borrow_mut() = Some(id);
            }
        }

        {
            window.connect_destroy(move |_| {
                if let Some(this) = hold.borrow_mut().take() {
                    this.teardown_on_destroy();
                }
            });
        }

        {
            let weak = Rc::downgrade(&this);
            window.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.maybe_toast_layout_source();
                }
            });
        }

        this
    }

    pub(crate) fn coordinator(&self) -> std::rc::Weak<AppCoordinator> {
        Rc::downgrade(&self.coordinator)
    }

    pub(crate) fn present_window(&self) {
        if let Some(window) = self.window.upgrade() {
            window.present();
        }
    }

    #[cfg(test)]
    pub(crate) fn close_for_test(&self) {
        if let Some(window) = self.window.upgrade() {
            window.close();
        }
    }

    fn teardown_on_destroy(&self) {
        self.msg_badge.detach_window();
        if let Some(id) = self.paint_report.borrow_mut().take() {
            id.remove();
        }
        self.home.set_window_active(false);
        self.close_space_viewers();
        self.external_active.set(false);
        self.pop_external_to_root();
        for page in std::mem::take(&mut *self.spaces.borrow_mut()) {
            page.teardown();
        }
        for page in std::mem::take(&mut *self.season_pages.borrow_mut()) {
            page.teardown();
        }
        if let Some(page) = self.follow.borrow_mut().take() {
            page.teardown();
        }
        if let Some(page) = self.fans.borrow_mut().take() {
            page.teardown();
        }
        if let Some(page) = self.later.borrow_mut().take() {
            page.teardown();
        }
        if let Some(page) = self.history.borrow_mut().take() {
            page.teardown();
        }
        if let Some(page) = self.fav_folders.borrow_mut().take() {
            page.teardown();
        }
        if let Some(page) = self.fav.borrow_mut().take() {
            page.teardown();
        }
        for page in std::mem::take(&mut *self.dynamic_pages.borrow_mut()) {
            page.teardown();
        }
        for page in std::mem::take(&mut *self.article_pages.borrow_mut()) {
            page.teardown();
        }
        for page in std::mem::take(&mut *self.article_list_pages.borrow_mut()) {
            page.teardown();
        }
        self.dest_stack.clear();
    }

    fn mount_account(self: &Rc<Self>) -> adw::NavigationPage {
        let on_change = {
            let coord = Rc::downgrade(&self.coordinator);
            Rc::new(move |state: LoginState| {
                if let Some(coord) = coord.upgrade() {
                    coord.on_account_state(state);
                }
            }) as Rc<dyn Fn(LoginState)>
        };
        let hooks = account::MineHooks {
            cache: Rc::clone(self.coordinator.cover_cache()),
            toasts: self.toasts.clone(),
            on_prepared: {
                let this = Rc::downgrade(self);
                Rc::new(move |prepared| match this.upgrade() {
                    Some(this) => this.push_player(prepared),
                    None => Ok(()),
                })
            },
            on_open_live: {
                let this = Rc::downgrade(self);
                Rc::new(move |session| match this.upgrade() {
                    Some(this) => this.push_live(session),
                    None => Ok(()),
                })
            },
            on_open_space: {
                let this = Rc::downgrade(self);
                Rc::new(move |mid, name| {
                    if let Some(this) = this.upgrade() {
                        this.open_space(mid, name);
                    }
                })
            },
            on_open_follow: {
                let this = Rc::downgrade(self);
                Rc::new(move |vmid| {
                    if let Some(this) = this.upgrade() {
                        this.open_follow(vmid);
                    }
                })
            },
            on_open_fans: {
                let this = Rc::downgrade(self);
                Rc::new(move |vmid| {
                    if let Some(this) = this.upgrade() {
                        this.open_fans(vmid);
                    }
                })
            },
            on_open_later: {
                let this = Rc::downgrade(self);
                Rc::new(move || {
                    if let Some(this) = this.upgrade() {
                        this.open_later();
                    }
                })
            },
            on_open_history: {
                let this = Rc::downgrade(self);
                Rc::new(move || {
                    if let Some(this) = this.upgrade() {
                        this.open_history();
                    }
                })
            },
            on_open_fav: {
                let this = Rc::downgrade(self);
                Rc::new(move |media_id, title| {
                    if let Some(this) = this.upgrade() {
                        let own = this.own_mid();
                        if own > 0 {
                            this.open_fav_folders_with_selection(own, Some((media_id, title)));
                        } else {
                            this.open_fav(media_id, title);
                        }
                    }
                })
            },
            on_open_fav_folders: {
                let this = Rc::downgrade(self);
                Rc::new(move |up_mid| {
                    if let Some(this) = this.upgrade() {
                        this.open_fav_folders(up_mid);
                    }
                })
            },
            on_identity_switch: {
                let coord = Rc::downgrade(&self.coordinator);
                Rc::new(move |kind| {
                    if let Some(coord) = coord.upgrade() {
                        coord.on_identity_switch(kind);
                    }
                })
            },
            tab_open: Some(self.tab_open.clone()),
        };
        let page = account::build_page(
            self.coordinator.client().clone(),
            self.coordinator.qr_ttl(),
            on_change,
            hooks,
            self.coordinator.cached_nav(),
        );
        let root = page.nav_page().clone();
        *self.account.borrow_mut() = Some(page);
        root
    }

    fn mount_messages(self: &Rc<Self>) -> adw::NavigationPage {
        let page = MessagesPage::new(
            self.coordinator.client().clone(),
            Rc::clone(self.coordinator.cover_cache()),
            self.toasts.clone(),
            Rc::clone(&self.msg_badge),
            self.link_fn(),
            self.is_logged_in(),
        );
        {
            let this = Rc::downgrade(self);
            page.connect_open(Rc::new(move |open| {
                if let Some(this) = this.upgrade() {
                    this.open_msg(open);
                }
            }));
        }
        {
            let this = Rc::downgrade(self);
            page.connect_open_space(Rc::new(move |mid, name| {
                if let Some(this) = this.upgrade() {
                    this.open_space(mid, name);
                }
            }));
        }
        {
            let this = Rc::downgrade(self);
            page.connect_login(Rc::new(move || {
                if let Some(this) = this.upgrade() {
                    this.show_dest(NavId::Mine);
                }
            }));
        }
        let root = page.nav_page().clone();
        *self.messages.borrow_mut() = Some(page);
        root
    }

    /// Route a clicked message: open the content, handing the comment
    /// thread (`ThreadAnchor`) to the opened page to expand.
    fn open_msg(self: &Rc<Self>, open: bili_api::MsgOpen) {
        use bili_api::MsgOpen;
        match open {
            MsgOpen::Video { aid, thread } => self.open_msg_video(aid, thread),
            MsgOpen::Dynamic { id, thread } => self.open_dynamic_at(id, thread),
            MsgOpen::Article { cvid, thread } => {
                self.open_article_at(bili_api::ArticleRef::Cv(cvid), thread);
            }
            MsgOpen::FavFolder { media_id } => match i64::try_from(media_id) {
                Ok(media_id) => self.open_fav(media_id, "收藏夹".to_owned()),
                Err(_) => self.toast("暂不支持"),
            },
            MsgOpen::Unsupported => self.toast("暂不支持"),
        }
    }

    /// Prepare `av<aid>` like the list pages do, then open in the player window.
    fn open_msg_video(self: &Rc<Self>, aid: u64, thread: Option<bili_api::ThreadAnchor>) {
        if self.msg_opening.replace(true) {
            self.toast("正在打开…");
            return;
        }
        let switches = crate::guest_mode::switches();
        let req = vod::VodRequest::in_app(format!("av{aid}"));
        crate::open_timing::begin();
        let client = self.coordinator.client().clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { vod::prepare_on(client, &req).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if crate::guest_mode::switches() != switches {
                return;
            }
            this.msg_opening.set(false);
            match result {
                Ok(Ok(prepared)) => {
                    if let Err(e) = this.push_player_at(prepared, thread) {
                        tracing::error!(error = %e, "cannot open player window");
                        this.toast(&format!("{e:#}"));
                    }
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "vod prepare failed");
                    this.toast(&format!("{e:#}"));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "vod prepare join failed");
                    this.toast("后台任务失败");
                }
            }
        });
    }

    fn mount_settings(self: &Rc<Self>) -> adw::NavigationPage {
        settings::build_page(settings::SettingsCtx {
            toasts: Some(self.toasts.clone()),
            layout: Rc::clone(self.coordinator.layout()),
            toast: {
                let this = Rc::downgrade(self);
                Rc::new(move |message: &str| {
                    if let Some(this) = this.upgrade() {
                        this.toast(message);
                    }
                })
            },
            push: {
                let this = Rc::downgrade(self);
                Rc::new(move |page| {
                    if let Some(this) = this.upgrade() {
                        this.nav_for(NavId::Settings).push(&page);
                    }
                })
            },
            load_source: self.coordinator.layout_source(),
        })
    }

    fn maybe_toast_layout_source(&self) {
        if let Some(message) = self.coordinator.take_layout_toast_message() {
            self.toast(message);
        }
        if let Some(message) = self.coordinator.take_boot_toast_message() {
            self.toast(message);
        }
    }

    /// Create the destination's `NavigationView` on first use; later
    /// hides and rearranges keep it.
    fn nav_for(self: &Rc<Self>, id: NavId) -> adw::NavigationView {
        if let Some(slot) = self.navs.borrow().get(&id) {
            return slot.view.clone();
        }
        let view = adw::NavigationView::new();
        view.set_animate_transitions(false);
        let root = match id {
            NavId::Home => self.home.recommend_page().clone(),
            NavId::Dynamics => self.home.dynamics_page().clone(),
            NavId::Mine => self.mount_account(),
            NavId::Search => self.search.nav_page().clone(),
            NavId::Messages => self.mount_messages(),
            NavId::Settings => self.mount_settings(),
        };
        view.add(&root);
        self.dest_stack.add_named(&view, Some(id.id()));
        self.bind_popped(&view);
        self.navs.borrow_mut().insert(
            id,
            DestNav {
                view: view.clone(),
                root,
            },
        );
        view
    }

    /// Create the dedicated cross-window browsing `NavigationView` on first
    /// use, anchored on an empty sentinel root page so pushed pages display a
    /// normal back button and popping the last page returns to `visible_dest`.
    fn ensure_external_nav(self: &Rc<Self>) -> (adw::NavigationView, adw::NavigationPage) {
        if let Some(slot) = self.external.borrow().as_ref() {
            return (slot.view.clone(), slot.root.clone());
        }
        let view = adw::NavigationView::new();
        view.set_animate_transitions(false);
        let sentinel = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let root = adw::NavigationPage::builder()
            .tag(EXTERNAL_ROOT_TAG)
            .title("主窗口")
            .child(&sentinel)
            .build();
        view.add(&root);
        self.dest_stack.add_named(&view, Some(EXTERNAL_STACK_NAME));
        self.bind_popped(&view);
        *self.external.borrow_mut() = Some(DestNav {
            view: view.clone(),
            root: root.clone(),
        });
        (view, root)
    }

    fn pop_external_to_root(&self) {
        let external = self
            .external
            .borrow()
            .as_ref()
            .map(|slot| (slot.view.clone(), slot.root.clone()));
        if let Some((view, root)) = external {
            let _ = view.pop_to_page(&root);
        }
    }

    /// Clear any previous external pages and direct `current_nav()` to the
    /// external stack without flashing `visible_dest`. Call only after
    /// preconditions (e.g. login check) succeed; pair with
    /// [`Self::activate_external_nav`] immediately after pushing the page.
    fn prepare_external_nav(self: &Rc<Self>) {
        let (view, root) = self.ensure_external_nav();
        self.close_space_viewers();
        // Suppress auto-return in `on_nav_popped` while clearing stale pages.
        self.external_active.set(false);
        let _ = view.pop_to_page(&root);
        self.external_active.set(true);
    }

    fn activate_external_nav(&self) {
        self.dest_stack.set_visible_child_name(EXTERNAL_STACK_NAME);
        self.rail.clear_selection();
        self.dyn_badge.set_on_dynamics(false);
        self.msg_badge.set_on_messages(false);
        let messages = self.messages.borrow().clone();
        if let Some(messages) = messages {
            messages.set_shown(false);
        }
        self.home.set_active(None);
    }

    fn leave_external_to(self: &Rc<Self>, dest: NavId) {
        self.external_active.set(false);
        self.rail.set_selected(dest);
        self.show_dest(dest);
    }

    fn apply_nav(self: &Rc<Self>, nav: &NavLayout) {
        let visible = nav.visible_ids();

        self.rail.set_items(&nav.visible_destinations());
        self.msg_badge
            .set_nav_visible(visible.contains(&NavId::Messages));
        self.rail.set_side(nav.position);
        page_chrome::set_show_page_window_controls(
            nav.position != crate::layout_config::RailSide::Top,
        );
        page_chrome::apply_shell_side(&self.shell, nav.position);

        self.shell.set_orientation(nav.position.shell_orientation());
        if nav.position.rail_first() {
            self.shell
                .reorder_child_after(&self.rail, None::<&gtk4::Widget>);
        } else {
            self.shell
                .reorder_child_after(&self.rail, Some(&self.dest_stack));
        }

        let current = self.visible_dest.get();
        if !visible.contains(&current) {
            let first = visible[0];
            if self.external_active.get() {
                self.visible_dest.set(first);
            } else {
                self.rail.set_selected(first);
                self.show_dest(first);
            }
        }
    }

    /// `NavigationPage::hidden` also fires when a page is merely covered,
    /// so slots are released on the view's `popped` signal instead: a
    /// covered page stays alive and functional when revealed again. All
    /// destination navs (plus the external browse nav) share this dispatcher
    /// (match by page pointer).
    fn bind_popped(self: &Rc<Self>, nav: &adw::NavigationView) {
        let weak = Rc::downgrade(self);
        nav.connect_popped(move |view, popped| {
            if let Some(this) = weak.upgrade() {
                this.on_nav_popped(view, popped);
            }
        });
    }

    fn on_nav_popped(self: &Rc<Self>, view: &adw::NavigationView, popped: &adw::NavigationPage) {
        // Drop outside the borrow (page drop may run widget callbacks).
        let space = {
            let mut pages = self.spaces.borrow_mut();
            pages
                .iter()
                .position(|p| p.nav_page() == popped)
                .map(|i| pages.remove(i))
        };
        if let Some(space) = space {
            space.teardown();
        }
        let season = {
            let mut pages = self.season_pages.borrow_mut();
            pages
                .iter()
                .position(|p| p.nav_page() == popped)
                .map(|i| pages.remove(i))
        };
        if let Some(season) = season {
            season.teardown();
        }
        let follow = {
            let mut slot = self.follow.borrow_mut();
            if slot.as_ref().is_some_and(|f| f.nav_page() == popped) {
                slot.take()
            } else {
                None
            }
        };
        if let Some(follow) = follow {
            follow.teardown();
        }
        let fans = {
            let mut slot = self.fans.borrow_mut();
            if slot.as_ref().is_some_and(|f| f.nav_page() == popped) {
                slot.take()
            } else {
                None
            }
        };
        if let Some(fans) = fans {
            fans.teardown();
        }
        let is_later = self
            .later
            .borrow()
            .as_ref()
            .is_some_and(|p| p.nav_page() == popped);
        if is_later && let Some(page) = self.later.borrow_mut().take() {
            page.teardown();
        }
        let popped_history = {
            let mut slot = self.history.borrow_mut();
            if slot.as_ref().is_some_and(|p| p.nav_page() == popped) {
                slot.take()
            } else {
                None
            }
        };
        if let Some(page) = popped_history {
            page.teardown();
        }
        let is_fav_folders = self
            .fav_folders
            .borrow()
            .as_ref()
            .is_some_and(|p| p.nav_page() == popped);
        if is_fav_folders && let Some(page) = self.fav_folders.borrow_mut().take() {
            page.teardown();
        }
        let is_fav = self
            .fav
            .borrow()
            .as_ref()
            .is_some_and(|p| p.nav_page() == popped);
        if is_fav && let Some(page) = self.fav.borrow_mut().take() {
            page.teardown();
        }
        let dynamic = {
            let mut pages = self.dynamic_pages.borrow_mut();
            pages
                .iter()
                .position(|p| p.nav_page() == popped)
                .map(|i| pages.remove(i))
        };
        if let Some(page) = dynamic {
            page.teardown();
        }
        let article = {
            let mut pages = self.article_pages.borrow_mut();
            pages
                .iter()
                .position(|p| p.nav_page() == popped)
                .map(|i| pages.remove(i))
        };
        if let Some(page) = article {
            page.teardown();
        }
        let article_list = {
            let mut pages = self.article_list_pages.borrow_mut();
            pages
                .iter()
                .position(|p| p.nav_page() == popped)
                .map(|i| pages.remove(i))
        };
        if let Some(page) = article_list {
            page.teardown();
        }
        let external_returned_to_root = self.external_active.get()
            && self.external.borrow().as_ref().is_some_and(|slot| {
                &slot.view == view && view.visible_page().as_ref() == Some(&slot.root)
            });
        if external_returned_to_root {
            self.leave_external_to(self.visible_dest.get());
        }
    }

    fn current_nav(&self) -> adw::NavigationView {
        if self.external_active.get()
            && let Some(slot) = self.external.borrow().as_ref()
        {
            return slot.view.clone();
        }
        self.navs
            .borrow()
            .get(&self.visible_dest.get())
            .expect("current destination has a navigation view")
            .view
            .clone()
    }

    fn is_logged_in(&self) -> bool {
        self.coordinator.is_logged_in()
    }

    fn toast(&self, message: &str) {
        crate::toasts::show(&self.toasts, message);
    }

    fn on_rail_selected(self: &Rc<Self>, dest: NavId) {
        if !self.external_active.get() && dest == self.visible_dest.get() {
            return;
        }
        if dest == NavId::Dynamics && !self.is_logged_in() {
            self.toast("查看动态需要登录");
            if self.external_active.get() {
                self.rail.clear_selection();
            } else {
                self.rail.set_selected(self.visible_dest.get());
            }
            return;
        }
        self.show_dest(dest);
    }

    /// Close every pushed space page's picture viewer (destination switch,
    /// logout, window destroy). Clone first: `close` runs widget code.
    fn close_space_viewers(&self) {
        let spaces: Vec<Rc<SpacePage>> = self.spaces.borrow().clone();
        for space in spaces {
            space.close_viewer();
        }
    }

    /// Identity change: pop every created destination stack back to
    /// its root and reset feed / search state.
    pub(crate) fn on_identity_switch(self: &Rc<Self>, kind: account::IdentitySwitchKind) {
        if let Some(router) = self.link_router.get() {
            router.reset_for_identity();
        }
        self.msg_opening.set(false);
        // A direct account switch keeps logged_in=true. Reset boolean-only
        // consumers before the new cookie jar can trigger any reloads.
        if kind == account::IdentitySwitchKind::Account {
            self.apply_login(&LoginState::LoggedOut);
            self.show_dest(NavId::Mine);
        }
        self.pop_all_to_root(kind);
        self.home.reset_for_identity();
        self.search.reset_for_identity();
    }

    /// Every created destination stack back to its root, as if restarted with
    /// the new identity. List pages are released by the shared `popped`
    /// dispatcher. Clone the views out first: `popped` runs synchronously and
    /// borrows slots.
    fn pop_all_to_root(self: &Rc<Self>, kind: account::IdentitySwitchKind) {
        self.close_space_viewers();
        let was_external = self.external_active.replace(false);
        self.pop_external_to_root();
        let navs: Vec<(adw::NavigationView, adw::NavigationPage)> = self
            .navs
            .borrow()
            .values()
            .map(|slot| (slot.view.clone(), slot.root.clone()))
            .collect();
        for (view, root) in navs {
            // `false` only when the view is already at its root.
            let _ = view.pop_to_page(&root);
        }
        if was_external {
            self.show_dest(self.visible_dest.get());
        }
        match kind {
            account::IdentitySwitchKind::Guest => {
                tracing::info!("guest mode: destinations popped to root");
            }
            account::IdentitySwitchKind::Logout | account::IdentitySwitchKind::Account => {
                tracing::info!("account page: destinations popped to root");
            }
        }
    }

    pub(crate) fn focused_message_tab(&self) -> Option<MsgTab> {
        if self.external_active.get()
            || self.visible_dest.get() != NavId::Messages
            || !self.window.upgrade()?.is_active()
        {
            return None;
        }
        self.messages.borrow().as_ref()?.visible_tab()
    }

    pub(crate) fn open_messages(self: &Rc<Self>, tab: MsgTab) {
        let nav = self.nav_for(NavId::Messages);
        let messages = self.messages.borrow().clone().expect("mounted messages");
        messages.select_tab(tab);
        let _ = nav.pop_to_page(messages.nav_page());
        self.show_dest(NavId::Messages);
        if !self
            .coordinator
            .layout()
            .current()
            .nav
            .visible_ids()
            .contains(&NavId::Messages)
        {
            self.rail.clear_selection();
        }
    }

    fn show_dest(self: &Rc<Self>, dest: NavId) {
        let _ = self.nav_for(dest);
        // Leaving a destination closes any space page's picture viewer
        // (pages stay pushed). Leaving the external browse stack also pops
        // its transient pages cleanly.
        self.close_space_viewers();
        if self.external_active.replace(false) {
            self.pop_external_to_root();
        }
        self.visible_dest.set(dest);
        self.rail.set_selected(dest);
        self.dest_stack.set_visible_child_name(dest.id());
        self.dyn_badge.set_on_dynamics(dest == NavId::Dynamics);
        self.msg_badge.set_on_messages(dest == NavId::Messages);
        let messages = self.messages.borrow().clone();
        if let Some(messages) = messages {
            messages.set_shown(dest == NavId::Messages);
        }
        match dest {
            NavId::Home => {
                self.home.set_active(Some(false));
                self.home.ensure_recommend();
            }
            NavId::Dynamics => {
                self.home.set_active(Some(true));
                self.home.ensure_dynamics();
            }
            NavId::Search => {
                self.home.set_active(None);
                self.maybe_focus_search();
            }
            NavId::Mine | NavId::Messages | NavId::Settings => self.home.set_active(None),
        }
    }

    /// Focus the search entry when `search_auto_focus` is enabled and the
    /// Search root page is actually on top of its navigation stack.
    fn maybe_focus_search(&self) {
        if !AppearanceState::get().search_auto_focus()
            || self.external_active.get()
            || self.visible_dest.get() != NavId::Search
        {
            return;
        }
        let at_root =
            self.navs.borrow().get(&NavId::Search).is_some_and(|slot| {
                slot.view.visible_page().as_ref() == Some(self.search.nav_page())
            });
        if at_root {
            self.search.focus_entry();
        }
    }

    /// First login state from startup bootstrap; always reloads recommend.
    pub(crate) fn on_boot_login(self: &Rc<Self>, state: &LoginState) {
        self.apply_login(state);
        if let Some(message) = self.coordinator.take_boot_toast_message() {
            self.toast(message);
        }
        self.home.refresh_recommend();
    }

    /// Later transitions from the account page (deduplicated in coordinator).
    pub(crate) fn on_account_login(self: &Rc<Self>, state: &LoginState, logout: bool) {
        self.apply_login(state);
        if logout && self.visible_dest.get() == NavId::Dynamics {
            let visible = self.coordinator.layout().current().nav.visible_ids();
            let target = if visible.contains(&NavId::Home) {
                NavId::Home
            } else {
                visible
                    .into_iter()
                    .find(|id| *id != NavId::Dynamics)
                    .unwrap_or(NavId::Settings)
            };
            self.rail.set_selected(target);
            self.show_dest(target);
        }
        if logout {
            self.close_space_viewers();
        }
        self.home.reset_dynamics();
        self.home.refresh_recommend();
    }

    fn apply_login(&self, state: &LoginState) {
        let logged_in = matches!(state, LoginState::LoggedIn { .. });
        if let Some(router) = self.link_router.get() {
            router.reset_for_identity();
        }
        self.home.set_logged_in(logged_in);
        self.search.set_logged_in(logged_in);
        self.rail.set_login(state, self.coordinator.cover_cache());
        // Guest mode reports `LoggedOut` too.
        self.dyn_badge.set_logged_in(logged_in);
        let messages = self.messages.borrow().clone();
        if let Some(messages) = messages {
            messages.set_logged_in(logged_in);
        }
    }

    /// Search `keyword` in the search destination (e.g. detail-page tag click
    /// routed back from `PlayerWindow`).
    pub(crate) fn open_search(self: &Rc<Self>, keyword: String) {
        if !self.is_logged_in() {
            self.toast("搜索需要登录");
            return;
        }
        if !self
            .coordinator
            .layout()
            .current()
            .nav
            .visible_ids()
            .contains(&NavId::Search)
        {
            self.toast("搜索已从导航栏隐藏");
            return;
        }
        let nav = self.nav_for(NavId::Search);
        let _ = nav.pop_to_page(self.search.nav_page());
        if self.external_active.get() || self.visible_dest.get() != NavId::Search {
            self.rail.set_selected(NavId::Search);
            self.show_dest(NavId::Search);
        }
        self.search.search_keyword(&keyword);
    }

    /// Cross-window UP space open from `PlayerWindow`: uses the dedicated
    /// external browsing stack so main destinations (Home / Dynamics / ...)
    /// remain untouched.
    pub(crate) fn open_external_space(self: &Rc<Self>, mid: i64, name: String) {
        if !self.is_logged_in() {
            self.toast("查看投稿列表需要登录");
            return;
        }
        self.prepare_external_nav();
        self.open_space(mid, name);
        self.activate_external_nav();
    }

    /// Open a UP's upload list (card owner name, player top bar). Like
    /// search, the endpoint is risk-controlled for anonymous non-browser
    /// clients, so logged-out users get a toast and no request.
    fn open_space(self: &Rc<Self>, mid: i64, name: String) {
        if !self.is_logged_in() {
            self.toast("查看投稿列表需要登录");
            return;
        }
        let page = SpacePage::new(
            self.coordinator.client().clone(),
            Rc::clone(self.coordinator.cover_cache()),
            self.toasts.clone(),
            self.coordinator.layout(),
            Rc::clone(self.coordinator.dyn_store()),
            Rc::clone(self.coordinator.pgc_follow()),
            self.own_mid(),
            mid,
            &name,
            Some(self.tab_open.clone()),
        );
        {
            let weak = Rc::downgrade(self);
            page.connect_prepared(Rc::new(move |prepared| match weak.upgrade() {
                Some(this) => this.push_player(prepared),
                None => Ok(()),
            }));
        }
        {
            let weak = Rc::downgrade(self);
            page.connect_open_space(Rc::new(move |mid, name| {
                if let Some(this) = weak.upgrade() {
                    this.open_space(mid, name);
                }
            }));
        }
        {
            let weak = Rc::downgrade(self);
            page.connect_live(Rc::new(move |session| match weak.upgrade() {
                Some(this) => this.push_live(session),
                None => Ok(()),
            }));
        }
        page.connect_open_dynamic(self.open_dynamic_fn());
        page.connect_open_article(self.open_article_fn());
        page.connect_open_fav(self.open_fav_fn());
        page.connect_open_link(self.link_fn());
        {
            let weak = Rc::downgrade(self);
            page.connect_open_collection(Rc::new(move |col, owner, face| {
                if let Some(this) = weak.upgrade() {
                    this.open_collection(col, owner, face, None);
                }
            }));
        }
        {
            let weak = Rc::downgrade(self);
            page.connect_open_whisper(Rc::new(move |talker_id, name, face| {
                if let Some(this) = weak.upgrade() {
                    this.open_whisper_with_user(talker_id, name, face);
                }
            }));
        }
        self.spaces.borrow_mut().push(Rc::clone(&page));
        self.current_nav().push(page.nav_page());
    }

    /// Open (or create an ephemeral) private-message conversation with a user
    /// from their UP space page.
    fn open_whisper_with_user(self: &Rc<Self>, talker_id: u64, name: String, face: String) {
        if !self.is_logged_in() {
            self.toast("发私信需要登录");
            return;
        }
        let nav = self.nav_for(NavId::Messages);
        let Some(messages) = self.messages.borrow().clone() else {
            return;
        };
        let _ = nav.pop_to_page(messages.nav_page());
        // Select Whisper and queue `pending_whisper_tab` before `show_dest`
        // so `MessagesPage::set_shown(true)` does not first enter and mark-read
        // `default_tab()` (Reply / At / Like / SysMsg).
        messages.open_whisper_talker(talker_id, name, face);
        if self.external_active.get() || self.visible_dest.get() != NavId::Messages {
            self.rail.set_selected(NavId::Messages);
            self.show_dest(NavId::Messages);
        }
    }

    /// `subscribed_hint`: the subscription state when the opener knows it
    /// (the subscription list); `None` lets the page look it up.
    fn open_collection(
        self: &Rc<Self>,
        collection: bili_api::SpaceCollection,
        owner_name: String,
        owner_face: String,
        subscribed_hint: Option<bool>,
    ) {
        let page = SeasonPage::new(
            self.coordinator.client().clone(),
            Rc::clone(self.coordinator.cover_cache()),
            self.toasts.clone(),
            collection,
            &owner_name,
            &owner_face,
            SeasonViewer {
                own_mid: self.own_mid(),
                subscribed_hint,
            },
            Some(self.tab_open.clone()),
        );
        {
            let weak = Rc::downgrade(self);
            page.connect_prepared(Rc::new(move |prepared| match weak.upgrade() {
                Some(this) => this.push_player(prepared),
                None => Ok(()),
            }));
        }
        {
            let weak = Rc::downgrade(self);
            page.connect_open_space(Rc::new(move |mid, name| {
                if let Some(this) = weak.upgrade() {
                    this.open_space(mid, name);
                }
            }));
        }
        page.connect_subscription_changed(self.subscription_changed_fn());
        self.season_pages.borrow_mut().push(Rc::clone(&page));
        self.current_nav().push(page.nav_page());
    }

    /// The shared rich-text link router (weak on the shell).
    fn link_router(self: &Rc<Self>) -> Rc<LinkRouter> {
        Rc::clone(self.link_router.get_or_init(|| {
            let this = Rc::downgrade(self);
            let space = this.clone();
            let search = this.clone();
            let prepared = this.clone();
            let live = this.clone();
            let toast = this.clone();
            let window = self
                .window
                .upgrade()
                .expect("AppWindow GTK window alive while creating LinkRouter");
            LinkRouter::new(
                self.coordinator.client().clone(),
                &window,
                LinkHooks {
                    open_space: Rc::new(move |mid, name| {
                        if let Some(this) = space.upgrade() {
                            this.open_space(mid, name);
                        }
                    }),
                    open_search: Rc::new(move |keyword| {
                        if let Some(this) = search.upgrade() {
                            this.open_search(keyword);
                        }
                    }),
                    open_dynamic: self.open_dynamic_fn(),
                    open_article: self.open_article_fn(),
                    open_prepared: Rc::new(move |p| match prepared.upgrade() {
                        Some(this) => this.push_player(p),
                        None => Ok(()),
                    }),
                    open_live: Rc::new(move |session| match live.upgrade() {
                        Some(this) => this.push_live(session),
                        None => Ok(()),
                    }),
                    toast: Rc::new(move |message: &str| {
                        if let Some(this) = toast.upgrade() {
                            this.toast(message);
                        }
                    }),
                },
            )
        }))
    }

    /// Link click handler for dynamics grids (home, space pages).
    fn link_fn(self: &Rc<Self>) -> LinkFn {
        let router = self.link_router();
        Rc::new(move |link: &RichLink| router.open(link))
    }

    /// Shell callback for feed / space dynamic cards (weak: the pages hold it).
    fn open_dynamic_fn(self: &Rc<Self>) -> Rc<dyn Fn(String)> {
        let this = Rc::downgrade(self);
        Rc::new(move |dyn_id| {
            if let Some(this) = this.upgrade() {
                this.open_dynamic(dyn_id);
            }
        })
    }

    /// Cross-window dynamic detail open from `PlayerWindow`: opens on the
    /// dedicated external browsing stack without touching main destinations.
    pub(crate) fn open_external_dynamic(self: &Rc<Self>, dyn_id: String) {
        if !self.is_logged_in() {
            self.toast("查看动态需要登录");
            return;
        }
        self.prepare_external_nav();
        self.open_dynamic(dyn_id);
        self.activate_external_nav();
    }

    /// Picture / text / forward dynamic detail, pushed onto the visible
    /// destination. Several can be stacked; each lives in `dynamic_pages`
    /// until popped.
    fn open_dynamic(self: &Rc<Self>, dyn_id: String) {
        self.open_dynamic_at(dyn_id, None);
    }

    /// `thread`: a comment thread to expand once the dynamic has loaded.
    fn open_dynamic_at(self: &Rc<Self>, dyn_id: String, thread: Option<bili_api::ThreadAnchor>) {
        if !self.is_logged_in() {
            self.toast("查看动态需要登录");
            return;
        }
        let serial = self.dynamic_serial.get().wrapping_add(1);
        self.dynamic_serial.set(serial);
        let tag = format!("dynamic-{dyn_id}-{serial}");
        let hooks = DynHooks {
            open_space: {
                let this = Rc::downgrade(self);
                Rc::new(move |mid: i64, name: String| {
                    if let Some(this) = this.upgrade() {
                        this.open_space(mid, name);
                    }
                })
            },
            open_dynamic: self.open_dynamic_fn(),
            open_article: self.open_article_fn(),
            open_fav: self.open_fav_fn(),
            router: self.link_router(),
            open_prepared: {
                let this = Rc::downgrade(self);
                Rc::new(move |prepared| match this.upgrade() {
                    Some(this) => this.push_player(prepared),
                    None => Ok(()),
                })
            },
            open_live: {
                let this = Rc::downgrade(self);
                Rc::new(move |session| match this.upgrade() {
                    Some(this) => this.push_live(session),
                    None => Ok(()),
                })
            },
            tab_open: Some(self.tab_open.clone()),
        };
        let page = DynPage::new(
            self.coordinator.client().clone(),
            Rc::clone(self.coordinator.cover_cache()),
            self.toasts.clone(),
            Rc::clone(self.coordinator.dyn_store()),
            dyn_id,
            &tag,
            hooks,
        );
        page.set_anchor(thread);
        self.dynamic_pages.borrow_mut().push(Rc::clone(&page));
        self.current_nav().push(page.nav_page());
    }

    /// Shell callback for medialist dynamic cards (weak: the pages hold it).
    fn open_fav_fn(self: &Rc<Self>) -> Rc<dyn Fn(i64, String)> {
        let this = Rc::downgrade(self);
        Rc::new(move |media_id, title| {
            if let Some(this) = this.upgrade() {
                this.open_fav(media_id, title);
            }
        })
    }

    /// Shell callback for article entries (feed / space cards, history,
    /// search; weak: the pages hold it).
    fn open_article_fn(self: &Rc<Self>) -> Rc<dyn Fn(bili_api::ArticleRef)> {
        let this = Rc::downgrade(self);
        Rc::new(move |article| {
            if let Some(this) = this.upgrade() {
                this.open_article(article);
            }
        })
    }

    /// Cross-window article open from `PlayerWindow`: opens on the dedicated
    /// external browsing stack without touching main destinations.
    pub(crate) fn open_external_article(self: &Rc<Self>, article: bili_api::ArticleRef) {
        self.prepare_external_nav();
        self.open_article(article);
        self.activate_external_nav();
    }

    /// Article reader, pushed onto the visible destination. No login
    /// needed (the article endpoints work anonymously). Several can be
    /// stacked; each lives in `article_pages` until popped.
    fn open_article(self: &Rc<Self>, article: bili_api::ArticleRef) {
        self.open_article_at(article, None);
    }

    /// `thread`: a comment thread to expand once the article has loaded.
    fn open_article_at(
        self: &Rc<Self>,
        article: bili_api::ArticleRef,
        thread: Option<bili_api::ThreadAnchor>,
    ) {
        let serial = self.article_serial.get().wrapping_add(1);
        self.article_serial.set(serial);
        let tag = format!("article-{}-{serial}", article_page::tag_id(&article));
        let hooks = ArticleHooks {
            open_space: {
                let this = Rc::downgrade(self);
                Rc::new(move |mid: i64, name: String| {
                    if let Some(this) = this.upgrade() {
                        this.open_space(mid, name);
                    }
                })
            },
            open_dynamic: self.open_dynamic_fn(),
            open_prepared: {
                let this = Rc::downgrade(self);
                Rc::new(move |prepared| match this.upgrade() {
                    Some(this) => this.push_player(prepared),
                    None => Ok(()),
                })
            },
            open_article: self.open_article_fn(),
            open_article_list: self.open_article_list_fn(),
            router: self.link_router(),
            tab_open: Some(self.tab_open.clone()),
        };
        let page = ArticlePage::new(
            self.coordinator.client().clone(),
            Rc::clone(self.coordinator.cover_cache()),
            self.toasts.clone(),
            Rc::clone(self.coordinator.dyn_store()),
            self.own_mid(),
            article,
            &tag,
            hooks,
        );
        page.set_anchor(thread);
        self.article_pages.borrow_mut().push(Rc::clone(&page));
        self.current_nav().push(page.nav_page());
    }

    fn open_article_list_fn(self: &Rc<Self>) -> Rc<dyn Fn(i64, String, u64)> {
        let this = Rc::downgrade(self);
        Rc::new(move |id, name, current_cv| {
            if let Some(this) = this.upgrade() {
                this.open_article_list(id, name, current_cv);
            }
        })
    }

    /// Article collection list page, pushed onto the visible destination.
    /// Anonymous-readable; multiple collection pages can be stacked.
    fn open_article_list(self: &Rc<Self>, id: i64, name: String, current_cv: u64) {
        if id <= 0 {
            return;
        }
        let serial = self.article_list_serial.get().wrapping_add(1);
        self.article_list_serial.set(serial);
        let tag = format!("article-list-{id}-{serial}");
        let hooks = ArticleListHooks {
            open_article: self.open_article_fn(),
            open_space: {
                let this = Rc::downgrade(self);
                Rc::new(move |mid: i64, author_name: String| {
                    if let Some(this) = this.upgrade() {
                        this.open_space(mid, author_name);
                    }
                })
            },
        };
        let page = ArticleListPage::new(
            self.coordinator.client().clone(),
            Rc::clone(self.coordinator.cover_cache()),
            id,
            name,
            current_cv,
            &tag,
            hooks,
        );
        self.article_list_pages.borrow_mut().push(Rc::clone(&page));
        self.current_nav().push(page.nav_page());
    }

    /// Own followings list from the mine overview. One slot: a second push
    /// is ignored while the page is still in the stack (including when a
    /// space page covers it).
    fn open_follow(self: &Rc<Self>, vmid: i64) {
        if !self.is_logged_in() {
            self.toast("查看关注列表需要登录");
            return;
        }
        if self.follow.borrow().is_some() {
            return;
        }
        let page = FollowPage::new(
            self.coordinator.client().clone(),
            Rc::clone(self.coordinator.cover_cache()),
            self.toasts.clone(),
            vmid,
        );
        {
            let weak = Rc::downgrade(self);
            page.connect_open_space(Rc::new(move |mid, name| {
                if let Some(this) = weak.upgrade() {
                    this.open_space(mid, name);
                }
            }));
        }
        {
            let cb = Rc::downgrade(self);
            page.connect_following_delta(Rc::new(move |delta| {
                if let Some(cb) = cb.upgrade() {
                    let account = cb.account.borrow().clone();
                    if let Some(account) = account {
                        account.adjust_following(delta);
                    }
                }
            }));
        }
        *self.follow.borrow_mut() = Some(page.clone());
        self.current_nav().push(page.nav_page());
    }

    /// Own fans list from the mine overview. One slot: a second push is
    /// ignored while the page is still in the stack (including when a
    /// space page covers it). Independent of the follow slot.
    fn open_fans(self: &Rc<Self>, vmid: i64) {
        if !self.is_logged_in() {
            self.toast("查看粉丝列表需要登录");
            return;
        }
        if self.fans.borrow().is_some() {
            return;
        }
        let page = FansPage::new(
            self.coordinator.client().clone(),
            Rc::clone(self.coordinator.cover_cache()),
            self.toasts.clone(),
            vmid,
        );
        {
            let weak = Rc::downgrade(self);
            page.connect_open_space(Rc::new(move |mid, name| {
                if let Some(this) = weak.upgrade() {
                    this.open_space(mid, name);
                }
            }));
        }
        *self.fans.borrow_mut() = Some(page.clone());
        self.current_nav().push(page.nav_page());
    }

    /// Own watch-later list from the mine overview heading. One slot: a
    /// second push is ignored while the page is still in the stack.
    fn open_later(self: &Rc<Self>) {
        if !self.is_logged_in() {
            self.toast("查看稍后再看需要登录");
            return;
        }
        if self.later.borrow().is_some() {
            return;
        }
        let page = LaterPage::new(
            self.coordinator.client().clone(),
            Rc::clone(self.coordinator.cover_cache()),
            self.toasts.clone(),
            Some(self.tab_open.clone()),
        );
        {
            let weak = Rc::downgrade(self);
            page.connect_prepared(Rc::new(move |prepared| match weak.upgrade() {
                Some(this) => this.push_player(prepared),
                None => Ok(()),
            }));
        }
        *self.later.borrow_mut() = Some(page.clone());
        self.current_nav().push(page.nav_page());
    }

    /// Own watch-history list from the mine overview heading. One slot: a
    /// second push is ignored while the page is still in the stack.
    fn open_history(self: &Rc<Self>) {
        if !self.is_logged_in() {
            self.toast("查看观看记录需要登录");
            return;
        }
        if self.history.borrow().is_some() {
            return;
        }
        let page = HistoryPage::new(
            self.coordinator.client().clone(),
            Rc::clone(self.coordinator.cover_cache()),
            self.toasts.clone(),
            Some(self.tab_open.clone()),
        );
        {
            let weak = Rc::downgrade(self);
            page.connect_prepared(Rc::new(move |prepared| match weak.upgrade() {
                Some(this) => this.push_player(prepared),
                None => Ok(()),
            }));
        }
        {
            let weak = Rc::downgrade(self);
            page.connect_live(Rc::new(move |session| match weak.upgrade() {
                Some(cb) => cb.push_live(session),
                None => Ok(()),
            }));
        }
        page.connect_open_article(self.open_article_fn());
        *self.history.borrow_mut() = Some(page.clone());
        self.current_nav().push(page.nav_page());
    }

    /// Own folder list (created folders, subscribed folders and seasons)
    /// from the mine overview heading. One slot: a second push is ignored
    /// while the page is still in the stack (including when a folder
    /// contents page or a season page covers it).
    fn open_fav_folders(self: &Rc<Self>, up_mid: i64) {
        self.open_fav_folders_with_selection(up_mid, None);
    }

    fn open_fav_folders_with_selection(
        self: &Rc<Self>,
        up_mid: i64,
        initial: Option<(i64, String)>,
    ) {
        if !self.is_logged_in() {
            self.toast("查看收藏夹需要登录");
            return;
        }
        if up_mid <= 0 {
            return;
        }
        if let Some(existing) = self.fav_folders.borrow().clone() {
            if let Some((media_id, title)) = initial {
                existing.select_folder(media_id, title);
            }
            return;
        }
        let own_mid = self.own_mid();
        let page = FavFoldersPage::new_with_initial(
            self.coordinator.client().clone(),
            Rc::clone(self.coordinator.cover_cache()),
            self.toasts.clone(),
            up_mid,
            own_mid,
            Some(self.tab_open.clone()),
            initial,
        );
        {
            let weak = Rc::downgrade(self);
            page.connect_prepared(Rc::new(move |prepared| match weak.upgrade() {
                Some(this) => this.push_player(prepared),
                None => Ok(()),
            }));
        }
        {
            let weak = Rc::downgrade(self);
            page.connect_open_space(Rc::new(move |mid, name| {
                if let Some(this) = weak.upgrade() {
                    this.open_space(mid, name);
                }
            }));
        }
        {
            let weak = Rc::downgrade(self);
            // Listed there, so subscribed.
            page.connect_open_collection(Rc::new(move |col, owner, face| {
                if let Some(this) = weak.upgrade() {
                    this.open_collection(col, owner, face, Some(true));
                }
            }));
        }
        page.connect_subscription_changed(self.subscription_changed_fn());
        *self.fav_folders.borrow_mut() = Some(page.clone());
        self.current_nav().push(page.nav_page());
    }

    /// Folder contents from a mine-overview cover, the folder list or a
    /// dynamic card. One slot: a second open toasts while the page is still
    /// in the stack. The page is read-only unless the folder's owner is the
    /// logged-in mid.
    fn open_fav(self: &Rc<Self>, media_id: i64, title: String) {
        if !self.is_logged_in() {
            self.toast("查看收藏夹需要登录");
            return;
        }
        let own_mid = self.own_mid();
        if media_id <= 0 {
            return;
        }
        if self.fav.borrow().is_some() {
            self.toast("已打开一个收藏夹");
            return;
        }
        let page = FavPage::new(
            self.coordinator.client().clone(),
            Rc::clone(self.coordinator.cover_cache()),
            self.toasts.clone(),
            media_id,
            &title,
            own_mid,
            Some(self.tab_open.clone()),
        );
        {
            let weak = Rc::downgrade(self);
            page.connect_prepared(Rc::new(move |prepared| match weak.upgrade() {
                Some(this) => this.push_player(prepared),
                None => Ok(()),
            }));
        }
        {
            let weak = Rc::downgrade(self);
            page.connect_open_space(Rc::new(move |mid, name| {
                if let Some(this) = weak.upgrade() {
                    this.open_space(mid, name);
                }
            }));
        }
        {
            let weak = Rc::downgrade(self);
            page.connect_folder_deleted(Rc::new(move |media_id| {
                if let Some(this) = weak.upgrade() {
                    this.on_fav_folder_deleted(media_id);
                }
            }));
        }
        page.connect_subscription_changed(self.subscription_changed_fn());
        *self.fav.borrow_mut() = Some(page.clone());
        self.current_nav().push(page.nav_page());
    }

    /// Logged-in mid, 0 when logged out.
    fn own_mid(&self) -> i64 {
        self.coordinator.own_mid()
    }

    /// Subscribe / unsubscribe callback for the folder contents and season
    /// pages (weak: the pages hold it).
    fn subscription_changed_fn(self: &Rc<Self>) -> OnSubscriptionChanged {
        let this = Rc::downgrade(self);
        Rc::new(move |target, subscribed| {
            if let Some(this) = this.upgrade() {
                this.on_subscription_changed(target, subscribed);
            }
        })
    }

    /// A subscription changed on another page (or in `PlayerWindow`): the
    /// folder list page, if it is in the stack, follows.
    pub(crate) fn on_subscription_changed(&self, target: SubTarget, subscribed: bool) {
        let folders = self.fav_folders.borrow().clone();
        if let Some(folders) = folders {
            folders.note_subscription(target, subscribed);
        }
    }

    /// Contents-page folder delete: drop the list row if that page is
    /// still around, then pop back to it (or to the overview).
    fn on_fav_folder_deleted(self: &Rc<Self>, media_id: i64) {
        if let Some(folders) = self.fav_folders.borrow().clone() {
            folders.remove_id(media_id);
        }
        let nav = self.current_nav();
        let should_pop = self
            .fav
            .borrow()
            .as_ref()
            .is_some_and(|p| nav.visible_page().as_ref() == Some(p.nav_page()));
        if should_pop {
            nav.pop();
        }
    }

    fn refresh_visible(&self) {
        let Some(visible) = self.current_nav().visible_page() else {
            return;
        };
        let dest = self.visible_dest.get();
        let root = !self.external_active.get()
            && self
                .navs
                .borrow()
                .get(&dest)
                .is_some_and(|slot| slot.root == visible);
        let logged_in = self.is_logged_in();
        match refresh_route(root.then_some(dest), logged_in) {
            Some(RefreshRoute::Root(NavId::Home)) => self.home.refresh(),
            Some(RefreshRoute::Root(NavId::Dynamics)) => self.home.refresh_dynamics(),
            Some(RefreshRoute::Root(NavId::Search)) => self.search.refresh(),
            Some(RefreshRoute::Root(NavId::Messages)) if !self.msg_opening.get() => {
                let page = self.messages.borrow().clone();
                if let Some(page) = page {
                    page.refresh();
                }
            }
            Some(RefreshRoute::Root(NavId::Mine)) => {
                let page = self.account.borrow().clone();
                if let Some(page) = page {
                    page.refresh();
                }
            }
            Some(RefreshRoute::Pushed) => self.refresh_pushed(&visible, logged_in),
            _ => {}
        }
    }

    fn refresh_pushed(&self, visible: &adw::NavigationPage, logged_in: bool) {
        // Both Vec and Option slots can own pages on hidden stacks. Match by
        // object identity and drop the RefCell borrow before running widget code.
        macro_rules! refresh_matching {
            ($slot:ident) => {
                let page = self
                    .$slot
                    .borrow()
                    .iter()
                    .find(|p| p.nav_page() == visible)
                    .cloned();
                if let Some(page) = page {
                    page.refresh();
                    return;
                }
            };
        }
        refresh_matching!(article_pages);
        refresh_matching!(article_list_pages);
        if !logged_in {
            return;
        }
        refresh_matching!(dynamic_pages);
        refresh_matching!(spaces);
        refresh_matching!(season_pages);
        refresh_matching!(later);
        refresh_matching!(history);
        refresh_matching!(follow);
        refresh_matching!(fans);
        refresh_matching!(fav_folders);
        refresh_matching!(fav);
        self.home.refresh_live_follow(visible);
    }

    /// Comment back-guard of the currently visible page. Only matches when the
    /// exact visible page is a dynamic detail or article page; pages pushed on
    /// top of them (e.g. a space page) return `Allow`.
    fn visible_comment_back_guard(&self) -> BackGuard {
        let visible = if self.external_active.get() {
            self.external
                .borrow()
                .as_ref()
                .and_then(|slot| slot.view.visible_page())
        } else {
            self.navs
                .borrow()
                .get(&self.visible_dest.get())
                .and_then(|slot| slot.view.visible_page())
        };
        let Some(visible) = visible else {
            return BackGuard::Allow;
        };
        if let Some(page) = self
            .dynamic_pages
            .borrow()
            .iter()
            .find(|p| p.nav_page() == &visible)
        {
            return page.comment_back_guard();
        }
        if let Some(page) = self
            .article_pages
            .borrow()
            .iter()
            .find(|p| p.nav_page() == &visible)
        {
            return page.comment_back_guard();
        }
        BackGuard::Allow
    }

    /// Open a VOD/PGC stream in the independent playback window via
    /// [`AppCoordinator`]. Keeps the existing method name for feed / search /
    /// mine / leak-selftest callers.
    pub fn push_player(self: &Rc<Self>, prepared: vod::PreparedVod) -> anyhow::Result<()> {
        self.push_player_at(prepared, None)
    }

    fn push_player_at(
        self: &Rc<Self>,
        prepared: vod::PreparedVod,
        thread: Option<bili_api::ThreadAnchor>,
    ) -> anyhow::Result<()> {
        self.coordinator.open_vod(prepared, thread)
    }

    /// Open a live room in the independent playback window via
    /// [`AppCoordinator`].
    pub fn push_live(self: &Rc<Self>, session: crate::live::LiveSession) -> anyhow::Result<()> {
        self.coordinator.open_live(session)
    }

    /// Leak selftest driver: close the independent playback window (triggering
    /// the H8 release chain) when a player is active, or pop the current nav.
    pub(crate) fn navigate_back(&self) {
        if self.coordinator.has_active_player() {
            self.coordinator.close_player_window();
            return;
        }
        self.current_nav().pop();
    }

    /// Leak selftest driver: whether a player is currently active in the
    /// independent playback window.
    pub(crate) fn player_pushed(&self) -> bool {
        self.coordinator.has_active_player()
    }

    /// Leak selftest driver: current playback position; `None` while no
    /// player is active (or before playback starts).
    pub(crate) fn player_time_pos(&self) -> Option<f64> {
        self.coordinator.player_time_pos()
    }
}

/// GTK keeps the ancestors' `focus-child` chain when the focused widget is
/// removed or hidden (a cleared grid cell, the search top-match card): a
/// later Tab only tries that stale branch, which is no longer visible, and
/// skips the whole content (focus wraps to the rail). Such a removal leaves
/// the window with no focus widget, so drop the chain right then.
pub(crate) fn reset_stale_focus_chain(window: &gtk4::Window) {
    window.connect_notify_local(Some("focus-widget"), |window, _| {
        if GtkWindowExt::focus(window).is_some() {
            return;
        }
        let mut node = window.focus_child();
        while let Some(widget) = node {
            node = widget.focus_child();
            widget.set_focus_child(None::<&gtk4::Widget>);
        }
    });
}

/// Mouse button 8 (back) press/release interception decision.
/// Returns `(propagation, should_toast)`.
fn handle_mouse_back_event(
    event_type: gdk::EventType,
    button: u32,
    swallow_release: &Cell<bool>,
    guard: impl FnOnce() -> BackGuard,
) -> (glib::Propagation, bool) {
    if button != BUTTON_BACK {
        return (glib::Propagation::Proceed, false);
    }
    match event_type {
        gdk::EventType::ButtonPress => match guard() {
            BackGuard::BlockWithDraft => {
                swallow_release.set(true);
                (glib::Propagation::Stop, true)
            }
            BackGuard::BlockSilent => {
                swallow_release.set(true);
                (glib::Propagation::Stop, false)
            }
            BackGuard::Allow => {
                swallow_release.set(false);
                (glib::Propagation::Proceed, false)
            }
        },
        gdk::EventType::ButtonRelease => {
            if swallow_release.replace(false) {
                (glib::Propagation::Stop, false)
            } else {
                (glib::Propagation::Proceed, false)
            }
        }
        _ => (glib::Propagation::Proceed, false),
    }
}

/// Attach a Capture-phase mouse back-button guard to `widget`.
/// Intercepts button 8 press and its matching release before
/// `AdwNavigationView` can pop the page, without altering
/// `AdwNavigationPage::can_pop` so header back buttons remain directly usable.
fn install_mouse_back_guard(
    widget: &impl IsA<gtk4::Widget>,
    guard: impl Fn() -> BackGuard + 'static,
    on_draft_blocked: impl Fn() + 'static,
) {
    let legacy = gtk4::EventControllerLegacy::new();
    legacy.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let swallow_release = Cell::new(false);
    legacy.connect_event(move |_, event| {
        let Some(btn) = event.downcast_ref::<gdk::ButtonEvent>() else {
            return glib::Propagation::Proceed;
        };
        let (prop, toast) =
            handle_mouse_back_event(event.event_type(), btn.button(), &swallow_release, &guard);
        if toast {
            on_draft_blocked();
        }
        prop
    });
    widget.add_controller(legacy);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_only_accepts_bare_f5() {
        use gdk::ModifierType as M;
        assert!(is_refresh_shortcut(gdk::Key::F5, M::empty()));
        assert!(is_refresh_shortcut(gdk::Key::F5, M::LOCK_MASK));
        assert!(!is_refresh_shortcut(gdk::Key::F6, M::empty()));
        for modifier in [
            M::SHIFT_MASK,
            M::CONTROL_MASK,
            M::ALT_MASK,
            M::SUPER_MASK,
            M::META_MASK,
        ] {
            assert!(!is_refresh_shortcut(gdk::Key::F5, modifier | M::LOCK_MASK));
        }
    }

    #[test]
    fn refresh_routes_only_visible_roots_and_respects_login() {
        for id in [NavId::Home, NavId::Search] {
            assert_eq!(refresh_route(Some(id), false), Some(RefreshRoute::Root(id)));
        }
        for id in [NavId::Dynamics, NavId::Messages, NavId::Mine] {
            assert_eq!(refresh_route(Some(id), false), None);
            assert_eq!(refresh_route(Some(id), true), Some(RefreshRoute::Root(id)));
        }
        for signed_in in [true, false] {
            assert_eq!(refresh_route(Some(NavId::Settings), signed_in), None);
            assert_eq!(refresh_route(None, signed_in), Some(RefreshRoute::Pushed));
        }
    }

    #[test]
    fn refresh_protects_viewer_editor_and_unfocused_comment_draft() {
        assert!(!refresh_blocked(false, false, BackGuard::Allow));
        assert!(refresh_blocked(true, false, BackGuard::Allow));
        assert!(refresh_blocked(false, true, BackGuard::Allow));
        assert!(refresh_blocked(false, false, BackGuard::BlockSilent));
        assert!(refresh_blocked(false, false, BackGuard::BlockWithDraft));
    }

    #[test]
    fn mouse_back_guard_event_decisions() {
        let swallow = Cell::new(false);
        // Non-back mouse buttons always proceed untouched.
        assert_eq!(
            handle_mouse_back_event(gdk::EventType::ButtonPress, 1, &swallow, || {
                BackGuard::BlockWithDraft
            }),
            (glib::Propagation::Proceed, false)
        );
        assert!(!swallow.get());

        // Draft present: press stops + toasts, paired release stops silently,
        // subsequent stray release proceeds.
        assert_eq!(
            handle_mouse_back_event(gdk::EventType::ButtonPress, BUTTON_BACK, &swallow, || {
                BackGuard::BlockWithDraft
            }),
            (glib::Propagation::Stop, true)
        );
        assert!(swallow.get());
        assert_eq!(
            handle_mouse_back_event(gdk::EventType::ButtonRelease, BUTTON_BACK, &swallow, || {
                unreachable!("release does not re-query guard")
            }),
            (glib::Propagation::Stop, false)
        );
        assert!(!swallow.get());
        assert_eq!(
            handle_mouse_back_event(gdk::EventType::ButtonRelease, BUTTON_BACK, &swallow, || {
                BackGuard::BlockWithDraft
            }),
            (glib::Propagation::Proceed, false)
        );

        // Focused empty composer: press stops silently, paired release stops.
        assert_eq!(
            handle_mouse_back_event(gdk::EventType::ButtonPress, BUTTON_BACK, &swallow, || {
                BackGuard::BlockSilent
            }),
            (glib::Propagation::Stop, false)
        );
        assert!(swallow.get());
        assert_eq!(
            handle_mouse_back_event(gdk::EventType::ButtonRelease, BUTTON_BACK, &swallow, || {
                unreachable!("release does not re-query guard")
            }),
            (glib::Propagation::Stop, false)
        );
        assert!(!swallow.get());

        // Allowed: press and release both proceed.
        assert_eq!(
            handle_mouse_back_event(gdk::EventType::ButtonPress, BUTTON_BACK, &swallow, || {
                BackGuard::Allow
            }),
            (glib::Propagation::Proceed, false)
        );
        assert!(!swallow.get());
        assert_eq!(
            handle_mouse_back_event(gdk::EventType::ButtonRelease, BUTTON_BACK, &swallow, || {
                BackGuard::Allow
            }),
            (glib::Propagation::Proceed, false)
        );
    }

    /// Real `AdwNavigationView` + `ReplyComposer` + `install_mouse_back_guard`:
    /// verifies live focus/draft guard transitions, that an overlay page pushed
    /// on top is not blocked, and that `can_pop` (header back button) stays true.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn mouse_back_guard_protects_nav_view() {
        use crate::widgets::reply_composer::{Availability, ReplyComposer};
        use adw::prelude::*;
        gtk4::init().expect("display");
        adw::init().expect("adw");
        crate::theme::install();
        let pump = || while glib::MainContext::default().iteration(false) {};

        let composer = ReplyComposer::new();
        let other_focus = gtk4::Button::with_label("其他按钮");
        let detail_box = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        detail_box.append(&other_focus);
        detail_box.append(composer.widget());

        let root_page = adw::NavigationPage::new(&gtk4::Label::new(Some("首页")), "首页");
        let detail_page = adw::NavigationPage::new(&detail_box, "详情");
        let overlay_page = adw::NavigationPage::new(&gtk4::Label::new(Some("空间")), "空间");

        let nav = adw::NavigationView::new();
        nav.set_animate_transitions(false);
        nav.add(&root_page);

        let stack = gtk4::Stack::new();
        stack.add_named(&nav, Some("home"));

        let nav_for_guard = nav.clone();
        let detail_for_guard = detail_page.clone();
        let composer_for_guard = Rc::clone(&composer);
        let query_guard = Rc::new(move || -> BackGuard {
            if nav_for_guard.visible_page().as_ref() == Some(&detail_for_guard) {
                composer_for_guard.back_guard()
            } else {
                BackGuard::Allow
            }
        });
        let toasts = Rc::new(Cell::new(0u32));
        {
            let q = Rc::clone(&query_guard);
            let t = Rc::clone(&toasts);
            install_mouse_back_guard(&stack, move || q(), move || t.set(t.get() + 1));
        }

        let window = gtk4::Window::builder()
            .default_width(480)
            .default_height(320)
            .child(&stack)
            .build();
        window.present();
        pump();

        nav.push(&detail_page);
        pump();
        assert!(detail_page.can_pop(), "header back button remains enabled");

        // Unfocused empty composer -> Allow.
        other_focus.grab_focus();
        pump();
        assert_eq!(query_guard(), BackGuard::Allow);

        // Focus empty composer (via reply target or direct focus): wait for focus
        // state, then verify BlockSilent; typing text -> BlockWithDraft.
        composer.insert_text("a");
        pump();
        assert_eq!(query_guard(), BackGuard::BlockWithDraft);
        composer.backspace();
        pump();
        assert_eq!(composer.text(), "");
        // Empty focused -> BlockSilent.
        assert_eq!(query_guard(), BackGuard::BlockSilent);

        // Whitespace only while unfocused -> Allow.
        composer.insert_text("   \n");
        other_focus.grab_focus();
        pump();
        assert_eq!(query_guard(), BackGuard::Allow);

        // Real draft while unfocused -> BlockWithDraft.
        composer.insert_text("草稿");
        other_focus.grab_focus();
        pump();
        assert_eq!(query_guard(), BackGuard::BlockWithDraft);

        // Non-ready availability never blocks even with draft.
        composer.set_availability(Availability::LoggedOut);
        assert_eq!(query_guard(), BackGuard::Allow);
        composer.set_availability(Availability::Ready);
        assert_eq!(query_guard(), BackGuard::BlockWithDraft);

        // Overlay page pushed on top: visible page is not detail -> Allow.
        nav.push(&overlay_page);
        pump();
        assert_eq!(query_guard(), BackGuard::Allow);
        assert!(nav.pop(), "overlay pops normally");
        pump();
        assert_eq!(query_guard(), BackGuard::BlockWithDraft);

        // Header back button (`nav.pop()`) is never blocked by mouse-back guard.
        assert!(detail_page.can_pop());
        assert!(nav.pop(), "explicit back button pop still works");
        pump();
        assert_eq!(nav.visible_page().as_ref(), Some(&root_page));

        composer.clear();
        window.destroy();
        pump();
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 1280x720x24' cargo test -p bilinux external_browse_stack -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn external_browse_stack_isolates_destinations_widget_checks() {
        adw::init().expect("display");
        let app = adw::Application::builder()
            .application_id("io.github._12331ms.Bilinux.ExternalStackTest")
            .flags(gtk4::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        app.register(gtk4::gio::Cancellable::NONE)
            .expect("register app");
        let pump = || {
            let ctx = glib::MainContext::default();
            for _ in 0..8 {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        // Keep an extra sentinel window registered so closing `main` never
        // arms the process-wide 3s exit watchdog.
        let sentinel = gtk4::Window::builder().application(&app).build();

        let coord = AppCoordinator::new(
            &app,
            Duration::from_secs(60),
            "no".to_owned(),
            VideoPath::Offload,
        )
        .expect("coordinator");
        // Deterministic default nav layout (Home visible and first) without
        // touching the user's on-disk `layout.json`.
        coord
            .layout()
            .replace_in_memory(crate::layout_config::LayoutConfig::default());
        coord.on_account_state(LoginState::LoggedIn {
            uname: "Fixture".to_owned(),
            mid: 1000,
            face: String::new(),
        });

        let main = coord.ensure_main_window();
        let weak_main = Rc::downgrade(&main);
        let weak_coord = Rc::downgrade(&coord);
        main.show_dest(NavId::Home);
        pump();

        let home_nav = main.nav_for(NavId::Home);
        let home_root = main.navs.borrow().get(&NavId::Home).unwrap().root.clone();
        assert_eq!(
            main.dest_stack.visible_child_name().as_deref(),
            Some("home")
        );
        assert_eq!(main.rail.selected_for_test(), Some(NavId::Home));
        assert_eq!(home_nav.navigation_stack().n_items(), 1);
        assert_eq!(home_nav.visible_page().as_ref(), Some(&home_root));
        assert!(!main.external_active.get());

        // A pushed page gets F5 even over a non-refreshable destination.
        let make_space = || {
            SpacePage::new_offline(
                coord.client().clone(),
                Rc::clone(coord.cover_cache()),
                main.toasts.clone(),
                coord.layout(),
                Rc::clone(coord.dyn_store()),
                Rc::clone(coord.pgc_follow()),
                1000,
                42,
                "Fixture",
            )
        };
        let space = make_space();
        main.show_dest(NavId::Settings);
        main.spaces.borrow_mut().push(Rc::clone(&space));
        let settings = main.current_nav();
        settings.push(space.nav_page());
        let before = space.uploads_generation();
        main.refresh_visible();
        assert_eq!(space.uploads_generation(), before.wrapping_add(1));
        main.show_dest(NavId::Home);

        main.prepare_external_nav();
        let external_space = make_space();
        main.spaces.borrow_mut().push(Rc::clone(&external_space));
        main.current_nav().push(external_space.nav_page());
        main.activate_external_nav();
        let external_before = external_space.uploads_generation();
        main.refresh_visible();
        assert_eq!(
            external_space.uploads_generation(),
            external_before.wrapping_add(1)
        );
        assert_eq!(space.uploads_generation(), before.wrapping_add(1));
        main.show_dest(NavId::Home);
        assert!(settings.pop());
        drop((settings, space, external_space));

        // 1. Cross-window UP space open uses the dedicated `"external"` stack,
        // leaves `Home` untouched, and clears `Rail` selection.
        coord.open_space_in_main(12345, "TestUP".to_owned());
        pump();
        assert_eq!(home_nav.navigation_stack().n_items(), 1);
        assert_eq!(home_nav.visible_page().as_ref(), Some(&home_root));
        assert!(main.external_active.get());
        assert_eq!(
            main.dest_stack.visible_child_name().as_deref(),
            Some(EXTERNAL_STACK_NAME)
        );
        assert_eq!(main.rail.selected_for_test(), None);
        assert_eq!(main.rail.active_button_count_for_test(), 0);
        let external_nav = main.external.borrow().as_ref().unwrap().view.clone();
        assert_eq!(external_nav.navigation_stack().n_items(), 2);
        assert_eq!(main.spaces.borrow().len(), 1);

        // 2. Drilling down inside the external space stays on `"external"`.
        main.open_space(67890, "NestedUP".to_owned());
        pump();
        assert_eq!(home_nav.navigation_stack().n_items(), 1);
        assert_eq!(external_nav.navigation_stack().n_items(), 3);
        assert_eq!(main.spaces.borrow().len(), 2);

        // 3. Clicking `Home` on `Rail` returns directly to the untouched Home
        // root and pops + releases the external pages.
        main.rail.toggle_for_test(NavId::Home);
        pump();
        assert!(!main.external_active.get());
        assert_eq!(
            main.dest_stack.visible_child_name().as_deref(),
            Some("home")
        );
        assert_eq!(main.rail.selected_for_test(), Some(NavId::Home));
        assert_eq!(main.rail.active_button_count_for_test(), 1);
        assert_eq!(home_nav.navigation_stack().n_items(), 1);
        assert_eq!(home_nav.visible_page().as_ref(), Some(&home_root));
        assert_eq!(external_nav.navigation_stack().n_items(), 1);
        assert!(main.spaces.borrow().is_empty());

        // 4. Replacing a multi-page external stack (Space -> Space) with
        // another cross-window open (space / dynamic / article) must pop all
        // stale external pages synchronously without prematurely flipping back
        // to `Home` or panicking on re-entrant `RefCell` borrows.
        coord.open_space_in_main(22222, "SecondUP".to_owned());
        pump();
        main.open_space(22223, "SecondNestedUP".to_owned());
        pump();
        assert_eq!(external_nav.navigation_stack().n_items(), 3);
        assert_eq!(main.spaces.borrow().len(), 2);

        coord.open_dynamic_in_main("999001".to_owned());
        pump();
        assert!(main.external_active.get());
        assert_eq!(
            main.dest_stack.visible_child_name().as_deref(),
            Some(EXTERNAL_STACK_NAME)
        );
        assert_eq!(main.rail.selected_for_test(), None);
        assert_eq!(external_nav.navigation_stack().n_items(), 2);
        assert!(main.spaces.borrow().is_empty());
        assert_eq!(main.dynamic_pages.borrow().len(), 1);

        coord.open_article_in_main(bili_api::ArticleRef::Cv(41358718));
        pump();
        assert!(main.external_active.get());
        assert_eq!(
            main.dest_stack.visible_child_name().as_deref(),
            Some(EXTERNAL_STACK_NAME)
        );
        assert_eq!(main.rail.selected_for_test(), None);
        assert_eq!(external_nav.navigation_stack().n_items(), 2);
        assert!(main.dynamic_pages.borrow().is_empty());
        assert_eq!(main.article_pages.borrow().len(), 1);

        // Popping the last external page auto-returns to `Home` and re-selects
        // `Home` on `Rail`.
        assert!(
            external_nav.pop(),
            "external page must pop back to sentinel"
        );
        pump();
        assert!(!main.external_active.get());
        assert_eq!(
            main.dest_stack.visible_child_name().as_deref(),
            Some("home")
        );
        assert_eq!(main.rail.selected_for_test(), Some(NavId::Home));
        assert_eq!(main.rail.active_button_count_for_test(), 1);
        assert_eq!(home_nav.navigation_stack().n_items(), 1);
        assert_eq!(home_nav.visible_page().as_ref(), Some(&home_root));
        assert_eq!(external_nav.navigation_stack().n_items(), 1);
        assert!(main.article_pages.borrow().is_empty());

        // 5. Clicking "发私信" from an external `SpacePage` cleanly leaves the
        // external stack, releases the space page, switches to `Messages`, and
        // highlights `Messages` on `Rail`.
        coord.open_space_in_main(33333, "WhisperTarget".to_owned());
        pump();
        assert!(main.external_active.get());
        assert_eq!(main.spaces.borrow().len(), 1);
        assert_eq!(main.rail.selected_for_test(), None);

        main.open_whisper_with_user(33333, "WhisperTarget".to_owned(), String::new());
        pump();
        assert!(!main.external_active.get());
        assert_eq!(
            main.dest_stack.visible_child_name().as_deref(),
            Some("messages")
        );
        assert_eq!(main.rail.selected_for_test(), Some(NavId::Messages));
        assert_eq!(main.rail.active_button_count_for_test(), 1);
        assert_eq!(external_nav.navigation_stack().n_items(), 1);
        assert!(main.spaces.borrow().is_empty());

        // 6. Search auto-focus switch, revisit, reselect, and subpage guard.
        let win = main.window.upgrade().expect("main window");
        let search_focused = |w: &adw::ApplicationWindow| {
            gtk4::prelude::GtkWindowExt::focus(w)
                .is_some_and(|f| f.is_ancestor(main.search.nav_page()))
        };
        AppearanceState::get().set_search_auto_focus(true);
        main.show_dest(NavId::Search);
        pump();
        assert!(search_focused(&win), "entering Search focuses entry");
        assert!(!editing_input(win.upcast_ref()), "SearchEntry allows F5");

        main.show_dest(NavId::Home);
        pump();
        main.show_dest(NavId::Search);
        pump();
        assert!(search_focused(&win), "revisiting Search focuses entry");

        // Re-clicking Search while already at root refocuses the entry.
        gtk4::prelude::GtkWindowExt::set_focus(&win, None::<&gtk4::Widget>);
        pump();
        main.maybe_focus_search();
        pump();
        assert!(
            search_focused(&win),
            "reselect at Search root focuses entry"
        );

        // Pushing a subpage over Search must not steal focus back to entry.
        let sub = adw::NavigationPage::builder()
            .tag("search-sub-test")
            .title("子页")
            .child(&gtk4::Button::with_label("sub"))
            .build();
        let search_nav = main.nav_for(NavId::Search);
        search_nav.push(&sub);
        pump();
        gtk4::prelude::GtkWindowExt::set_focus(&win, None::<&gtk4::Widget>);
        main.maybe_focus_search();
        pump();
        assert!(
            !search_focused(&win),
            "covered Search page must not steal focus"
        );
        let _ = search_nav.pop();
        pump();

        // Disabled switch prevents auto-focus.
        AppearanceState::get().set_search_auto_focus(false);
        main.show_dest(NavId::Home);
        pump();
        main.show_dest(NavId::Search);
        pump();
        assert!(
            !search_focused(&win),
            "search_auto_focus=false disables auto-focus"
        );
        AppearanceState::get().set_search_auto_focus(true);
        drop(search_nav);
        drop(sub);
        drop(win);

        main.close_for_test();
        drop(home_nav);
        drop(home_root);
        drop(external_nav);
        drop(main);
        pump();
        assert!(
            weak_main.upgrade().is_none(),
            "AppWindow must drop cleanly after using the external stack"
        );
        // A notification can recreate the browsing window while the
        // coordinator is still alive, then switch tabs in that same window.
        for tab in [MsgTab::Like, MsgTab::At] {
            app.activate_action("open-messages", Some(&tab.key().to_variant()));
            let reopened = coord.ensure_main_window();
            assert_eq!(reopened.visible_dest.get(), NavId::Messages);
            assert_eq!(
                reopened.messages.borrow().as_ref().unwrap().visible_tab(),
                Some(tab)
            );
        }
        coord.ensure_main_window().close_for_test();
        pump();
        drop(coord);
        pump();
        assert!(
            weak_coord.upgrade().is_none(),
            "AppCoordinator must drop cleanly"
        );

        sentinel.destroy();
        pump();
    }
}
