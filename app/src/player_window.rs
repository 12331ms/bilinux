//! Independent top-level playback window hosting a collapsible browser-style
//! vertical tab bar ([`VerticalTabBar`]) and a single active VOD/PGC
//! ([`DetailPage`]) or Live ([`LivePage`]) session.
//!
//! Invariants:
//! - Strictly at most ONE active `player::Player` (libmpv) and ONE pair of
//!   Wayland video/danmaku subsurfaces across any number of tabs.
//! - Unactivated background tabs carry only lightweight metadata (`TabEntry`).
//! - VOD/PGC ↔ VOD/PGC tab switches reuse the active `DetailPage`, `PlayerPage`,
//!   and `Player` in place via `switch_to_prepared` (`restream`).
//! - Any switch involving Live runs the full H8 release sequence before creating
//!   the new host.
//! - Owns an independent `adw::ToastOverlay` so main-window toasts never flip
//!   `Cover::Toast` or leave self-managed `Own` presentation.
//! - Keeps every ancestor above the video strictly `Overflow::Visible` (zero
//!   `GskClipNode` offload degradation).
//! - Zero GObject ↔ `Rc` reference cycles (`window` stored as `WeakRef`, all
//!   widget/signal/gesture callbacks hold `Weak<PlayerWindow>`).

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Instant;

use bili_api::pgc::{PgcId, PgcRef};
use gtk4::{gdk, glib, prelude::*};
use libadwaita as adw;

use crate::app_coordinator::{AppCoordinator, is_quit_shortcut_for_window};
use crate::app_window::reset_stale_focus_chain;
use crate::link_open::{LinkHooks, LinkRouter};
use crate::live::LiveSession;
use crate::mpris::{MprisService, Track};
use crate::pages::detail::{DetailOpen, DetailPage};
use crate::pages::live::{LiveOpen, LivePage};
use crate::pages::player::PlayerPage;
use crate::panels::PlayTarget;
use crate::play_queue::PlayQueue;
use crate::playback_mode::{Speed, SwitchDecision};
use crate::player_tabs::{
    BackgroundOutcome, CloseOutcome, OpenOutcome, ReplaceOutcome, TabId, TabKey, TabShortcut,
    TabSpec, TabStore, TabTarget,
};
use crate::runtime;
use crate::vod::{self, PreparedVod, ProgressMode, VodRequest};
use crate::widgets::vertical_tab_bar::{TabBarCallbacks, VerticalTabBar};

pub struct PlayerWindow {
    coordinator: Rc<AppCoordinator>,
    /// Weak ref to the top-level GTK window (owned by `adw::Application`) so
    /// the window's `close-request`/`destroy` handlers holding `Rc<PlayerWindow>`
    /// never form a GObject ↔ `Rc` reference cycle.
    window: glib::WeakRef<adw::ApplicationWindow>,
    toasts: adw::ToastOverlay,
    window_header: adw::HeaderBar,
    tab_bar: Rc<VerticalTabBar>,
    content_host: gtk4::Box,
    tabs: RefCell<TabStore>,
    /// Currently mounted playback host. `ActiveSlot::tab_id` is the canonical
    /// `loaded_tab_id`, strictly separated from `TabStore::active_id()` so
    /// rapid A → B → C clicks never misattribute A's snapshot to B.
    active: RefCell<Option<ActiveSlot>>,
    mpris: RefCell<Option<Rc<MprisService>>>,
    switch_seq: Cell<u64>,
    switch_worker: RefCell<Option<tokio::task::AbortHandle>>,
    link_router: OnceCell<Rc<LinkRouter>>,
    fullscreen_handler:
        RefCell<Option<(glib::WeakRef<adw::ApplicationWindow>, glib::SignalHandlerId)>>,
}

struct ActiveSlot {
    tab_id: TabId,
    host: SlotHost,
    page: Rc<PlayerPage>,
    player: Arc<player::Player>,
    root: adw::NavigationPage,
    title_binding: glib::Binding,
}

#[derive(Clone)]
enum SlotHost {
    Detail(Rc<DetailPage>),
    Live(Rc<LivePage>),
}

impl SlotHost {
    /// Host parts first, then its `PlayerPage` (both pages do this).
    fn teardown(&self) {
        match self {
            Self::Detail(detail) => detail.teardown(),
            Self::Live(live) => live.teardown(),
        }
    }

    fn set_sidebar_transition(&self, active: bool, sidebar_width: i32) {
        match self {
            Self::Detail(detail) => detail.set_sidebar_transition(active, sidebar_width),
            Self::Live(live) => live.set_sidebar_transition(active, sidebar_width),
        }
    }

    fn on_sidebar_width_step(&self, sidebar_width: i32) {
        match self {
            Self::Detail(detail) => detail.on_sidebar_width_step(sidebar_width),
            Self::Live(live) => live.on_sidebar_width_step(sidebar_width),
        }
    }
}

enum TabPrepared {
    Vod(Box<PreparedVod>),
    Live(Box<LiveSession>),
}

struct VodMount {
    prepared: PreparedVod,
    decision: SwitchDecision,
    queue: Option<PlayQueue>,
    speed: Option<Speed>,
    thread: Option<bili_api::ThreadAnchor>,
    present_window: bool,
}

impl PlayerWindow {
    pub fn new(coordinator: Rc<AppCoordinator>) -> Rc<Self> {
        crate::theme::install();
        let toasts = adw::ToastOverlay::new();
        let window_header = crate::widgets::page_chrome::player_header_bar();
        window_header.add_css_class(crate::theme::PLAYER_TABS_HEADER);
        window_header.set_show_back_button(false);

        let content_host = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .hexpand(true)
            .vexpand(true)
            .overflow(gtk4::Overflow::Visible)
            .css_classes([crate::theme::PLAYER_SURFACE])
            .build();
        let body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(0)
            .hexpand(true)
            .vexpand(true)
            .overflow(gtk4::Overflow::Visible)
            .build();
        let shell = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .hexpand(true)
            .vexpand(true)
            .overflow(gtk4::Overflow::Visible)
            .css_classes([crate::theme::SHELL_LEFT, crate::theme::PAGE_TOOLBAR])
            .build();

        // Deferred weak slot so `VerticalTabBar` callbacks hold only a
        // `Weak<PlayerWindow>` without forming an `Rc` cycle.
        let self_weak: Rc<RefCell<Weak<Self>>> = Rc::new(RefCell::new(Weak::new()));
        let settings = crate::appearance::load(&crate::appearance::settings_path());
        let tab_bar = VerticalTabBar::new(
            Rc::clone(coordinator.cover_cache()),
            settings.player_tabs_collapsed,
            settings.player_tabs_width,
            TabBarCallbacks {
                on_width_saved: Rc::new(|width| {
                    if let Err(e) = crate::appearance::save_player_tabs_width(
                        &crate::appearance::settings_path(),
                        width,
                    ) {
                        tracing::warn!(error = %e, "cannot save player_tabs_width");
                    }
                }),
                on_activate: {
                    let weak = Rc::clone(&self_weak);
                    Rc::new(move |id| {
                        if let Some(this) = weak.borrow().upgrade() {
                            this.activate_tab(id);
                        }
                    })
                },
                on_close: {
                    let weak = Rc::clone(&self_weak);
                    Rc::new(move |id| {
                        if let Some(this) = weak.borrow().upgrade() {
                            this.close_tab(id);
                        }
                    })
                },
                on_close_others: {
                    let weak = Rc::clone(&self_weak);
                    Rc::new(move |id| {
                        if let Some(this) = weak.borrow().upgrade() {
                            this.close_other_tabs(id);
                        }
                    })
                },
                on_close_below: {
                    let weak = Rc::clone(&self_weak);
                    Rc::new(move |id| {
                        if let Some(this) = weak.borrow().upgrade() {
                            this.close_tabs_below(id);
                        }
                    })
                },
                on_toggle_collapsed: {
                    let weak = Rc::clone(&self_weak);
                    Rc::new(move |collapsed| {
                        if let Some(this) = weak.borrow().upgrade() {
                            this.on_sidebar_collapsed_changed(collapsed);
                        }
                    })
                },
                on_transition_changed: {
                    let weak = Rc::clone(&self_weak);
                    Rc::new(move |active, width| {
                        if let Some(this) = weak.borrow().upgrade() {
                            this.on_sidebar_transition_changed(active, width);
                        }
                    })
                },
                on_width_step: {
                    let weak = Rc::clone(&self_weak);
                    Rc::new(move |width| {
                        if let Some(this) = weak.borrow().upgrade() {
                            this.on_sidebar_width_step(width);
                        }
                    })
                },
                on_focus_main: {
                    let coord = Rc::downgrade(&coordinator);
                    Rc::new(move || {
                        if let Some(coord) = coord.upgrade() {
                            coord.focus_main_window();
                        }
                    })
                },
            },
        );

        window_header.pack_start(tab_bar.collapse_button());

        body.append(tab_bar.widget());
        body.append(&content_host);
        shell.append(&window_header);
        shell.append(&body);
        toasts.set_child(Some(&shell));

        let window = adw::ApplicationWindow::builder()
            .application(coordinator.app())
            .title("bilinux")
            .default_width(1280)
            .default_height(720)
            .content(&toasts)
            .build();

        let this = Rc::new(Self {
            coordinator,
            window: window.downgrade(),
            toasts,
            window_header,
            tab_bar,
            content_host,
            tabs: RefCell::new(TabStore::new()),
            active: RefCell::new(None),
            mpris: RefCell::new(None),
            switch_seq: Cell::new(0),
            switch_worker: RefCell::new(None),
            link_router: OnceCell::new(),
            fullscreen_handler: RefCell::new(None),
        });
        *self_weak.borrow_mut() = Rc::downgrade(&this);

        // Fullscreen hides the full-width header bar, hides the vertical tab
        // bar synchronously without mutating the collapsed preference.
        {
            let weak = Rc::downgrade(&this);
            let fs_id = window.connect_notify_local(Some("fullscreened"), move |w, _| {
                // Mounted pages own expansion, including a fullscreen exit
                // directly into window-fill. Only handle empty windows here.
                if let Some(this) = weak.upgrade()
                    && this.active.borrow().is_none()
                {
                    this.apply_expanded_chrome(w.is_fullscreen());
                }
            });
            *this.fullscreen_handler.borrow_mut() = Some((window.downgrade(), fs_id));
        }

        // Capture phase 1: active ReplyText selection handles Ctrl+C / Escape
        // before child Capture/Bubble handlers (CommentsPanel, PlayerPage).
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

        // Capture phase 2: tab shortcuts (Ctrl+Tab / Ctrl+Shift+Tab / Ctrl+W /
        // Ctrl+B) intercepted before GTK focus traversal swallows Ctrl+Tab;
        // plain Space pauses/resumes playback unless an input or popover owns focus.
        let tab_keys = gtk4::EventControllerKey::new();
        tab_keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let weak = Rc::downgrade(&this);
            tab_keys.connect_key_pressed(move |_, key, _, mods| {
                let Some(this) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if this.handle_tab_shortcut(key, mods) == glib::Propagation::Stop {
                    return glib::Propagation::Stop;
                }
                let page = this.active.borrow().as_ref().map(|s| Rc::clone(&s.page));
                page.map_or(glib::Propagation::Proceed, |p| p.on_capture_key(key, mods))
            });
        }
        {
            let weak = Rc::downgrade(&this);
            tab_keys.connect_key_released(move |_, key, _, mods| {
                if let Some(this) = weak.upgrade() {
                    let page = this.active.borrow().as_ref().map(|s| Rc::clone(&s.page));
                    if let Some(page) = page {
                        page.on_key_released(key, mods);
                    }
                }
            });
        }
        window.add_controller(tab_keys);

        // Bubble phase: window-level quit shortcut + playback shortcut forwarding.
        let keys = gtk4::EventControllerKey::new();
        {
            let weak = Rc::downgrade(&this);
            keys.connect_key_pressed(move |ctrl, key, _, mods| {
                let Some(this) = weak.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                let is_quit = ctrl
                    .widget()
                    .and_downcast::<gtk4::Window>()
                    .is_some_and(|w| is_quit_shortcut_for_window(&w, key, mods));
                if is_quit {
                    this.coordinator.quit_all();
                    return glib::Propagation::Stop;
                }
                let page = this.active.borrow().as_ref().map(|s| Rc::clone(&s.page));
                match page {
                    Some(page) => page.on_key(key, mods),
                    None => glib::Propagation::Proceed,
                }
            });
        }
        window.add_controller(keys);
        reset_stale_focus_chain(window.upcast_ref());

        // Attach playback stats paint counter exclusively to this window.
        if this.coordinator.stats().enabled() {
            let stats = Arc::clone(this.coordinator.stats());
            window.connect_realize(move |w| stats.attach_paint_counter(w));
        }

        // Anchor controller lifetime to the top-level GTK window (zero Rc ↔
        // GObject cycles): releasing `hold` in `close-request` (with `destroy`
        // as fallback) runs H8 release before the widget tree disappears and
        // drops `PlayerWindow` immediately on close.
        let hold: Rc<RefCell<Option<Rc<Self>>>> = Rc::new(RefCell::new(Some(Rc::clone(&this))));
        {
            let hold = Rc::clone(&hold);
            window.connect_close_request(move |_| {
                if let Some(this) = hold.borrow_mut().take() {
                    crate::toasts::flush_undo_toasts_on(&this.toasts);
                    this.coordinator.on_window_close_request();
                    this.shutdown_window(true);
                }
                glib::Propagation::Proceed
            });
        }

        {
            window.connect_destroy(move |_| {
                if let Some(this) = hold.borrow_mut().take() {
                    this.shutdown_window(false);
                }
            });
        }

        this
    }

    fn shutdown_window(&self, unfullscreen: bool) {
        self.cancel_pending_switch();
        if let Some((win, id)) = self.fullscreen_handler.borrow_mut().take()
            && let Some(win) = win.upgrade()
        {
            win.disconnect(id);
        }
        self.release_active(unfullscreen);
        self.apply_expanded_chrome(false);
        self.tab_bar.teardown();
    }

    fn expansion_callback(self: &Rc<Self>) -> Rc<dyn Fn(bool)> {
        let weak = Rc::downgrade(self);
        Rc::new(move |expanded| {
            if let Some(this) = weak.upgrade() {
                // Releasing a tab in OS fullscreen must keep the shell hidden.
                this.apply_expanded_chrome(expanded || this.is_fullscreen());
            }
        })
    }

    fn apply_expanded_chrome(&self, expanded: bool) {
        self.window_header.set_visible(!expanded);
        self.tab_bar.set_fullscreen_hidden(expanded);
        if expanded {
            self.content_host
                .add_css_class(crate::theme::PLAYER_SURFACE_FULLSCREEN);
        } else {
            self.content_host
                .remove_css_class(crate::theme::PLAYER_SURFACE_FULLSCREEN);
        }
    }

    fn set_content_child(&self, child: Option<&impl IsA<gtk4::Widget>>) {
        while let Some(existing) = self.content_host.first_child() {
            self.content_host.remove(&existing);
        }
        if let Some(child) = child {
            self.content_host.append(child);
        }
    }

    fn handle_tab_shortcut(
        self: &Rc<Self>,
        key: gdk::Key,
        mods: gdk::ModifierType,
    ) -> glib::Propagation {
        let Some((shortcut, has_cmd_mod)) = crate::shortcuts::with(|s| {
            let shortcut = crate::player_tabs::match_player_tab_shortcut_with(s, key, mods)?;
            let action = match shortcut {
                TabShortcut::ToggleSidebar => crate::shortcuts::ShortcutAction::ToggleTabSidebar,
                TabShortcut::CloseActive => crate::shortcuts::ShortcutAction::CloseTab,
                TabShortcut::NextTab => crate::shortcuts::ShortcutAction::NextTab,
                TabShortcut::PrevTab => crate::shortcuts::ShortcutAction::PrevTab,
            };
            let has_cmd_mod = s.binding(action).is_some_and(|c| c.mods.has_command_mod());
            Some((shortcut, has_cmd_mod))
        }) else {
            return glib::Propagation::Proceed;
        };
        if !has_cmd_mod && (self.editable_focused() || self.popover_focused()) {
            return glib::Propagation::Proceed;
        }
        match shortcut {
            TabShortcut::ToggleSidebar => {
                if !self.window_header.is_visible() || self.editable_focused() {
                    return glib::Propagation::Proceed;
                }
                self.toggle_sidebar_collapsed();
                glib::Propagation::Stop
            }
            TabShortcut::CloseActive => {
                self.close_active_tab();
                glib::Propagation::Stop
            }
            TabShortcut::NextTab => {
                self.activate_next_tab();
                glib::Propagation::Stop
            }
            TabShortcut::PrevTab => {
                self.activate_prev_tab();
                glib::Propagation::Stop
            }
        }
    }

    fn is_fullscreen(&self) -> bool {
        self.window.upgrade().is_some_and(|w| w.is_fullscreen())
    }

    fn editable_focused(&self) -> bool {
        self.window
            .upgrade()
            .and_then(|w| gtk4::prelude::GtkWindowExt::focus(&w))
            .is_some_and(|focus| {
                focus.ancestor(gtk4::Editable::static_type()).is_some()
                    || focus.ancestor(gtk4::TextView::static_type()).is_some()
            })
    }

    fn popover_focused(&self) -> bool {
        self.window
            .upgrade()
            .and_then(|w| gtk4::prelude::GtkWindowExt::focus(&w))
            .is_some_and(|focus| focus.ancestor(gtk4::Popover::static_type()).is_some())
    }

    pub fn toggle_sidebar_collapsed(&self) {
        let next = !self.tab_bar.is_collapsed();
        self.tab_bar.set_collapsed(next);
        self.on_sidebar_collapsed_changed(next);
    }

    fn on_sidebar_collapsed_changed(&self, collapsed: bool) {
        if let Err(e) = crate::appearance::save_player_tabs_collapsed(
            &crate::appearance::settings_path(),
            collapsed,
        ) {
            tracing::warn!(error = %e, "cannot save player_tabs_collapsed");
        }
    }

    fn on_sidebar_transition_changed(&self, active: bool, sidebar_width: i32) {
        let host = self.active.borrow().as_ref().map(|s| s.host.clone());
        if let Some(host) = host {
            host.set_sidebar_transition(active, sidebar_width);
        }
    }

    fn on_sidebar_width_step(&self, sidebar_width: i32) {
        let host = self.active.borrow().as_ref().map(|s| s.host.clone());
        if let Some(host) = host {
            host.on_sidebar_width_step(sidebar_width);
        }
    }

    fn loaded_tab_id(&self) -> Option<TabId> {
        self.active.borrow().as_ref().map(|s| s.tab_id)
    }

    fn sync_bar(&self) {
        let tabs = self.tabs.borrow();
        self.tab_bar.sync_tabs(tabs.tabs(), tabs.active_id());
    }

    fn cancel_pending_switch(&self) {
        self.switch_seq.set(self.switch_seq.get().wrapping_add(1));
        if let Some(worker) = self.switch_worker.borrow_mut().take() {
            worker.abort();
        }
    }

    /// Capture local VOD/PGC state from the currently mounted host (`loaded_tab_id`)
    /// so returning later restores exact position, part/episode, pause state,
    /// queue, and speed. Live tabs never store snapshots.
    fn capture_loaded_snapshot(&self) {
        let detail = {
            let slot = self.active.borrow();
            match slot.as_ref() {
                Some(ActiveSlot {
                    tab_id,
                    host: SlotHost::Detail(detail),
                    ..
                }) => Some((*tab_id, Rc::clone(detail))),
                _ => None,
            }
        };
        if let Some((tab_id, detail)) = detail {
            detail.player_page().cancel_hold_speed();
            let snapshot = detail.capture_snapshot();
            self.tabs.borrow_mut().set_snapshot(tab_id, Some(snapshot));
        }
    }

    fn present_window(&self, always: bool) {
        if let Some(window) = self.window.upgrade()
            && (always || !window.is_visible())
        {
            window.present();
        }
    }

    fn rollback_failed_mount(&self, failed_id: TabId, created_new: bool) {
        let loaded = self.loaded_tab_id();
        {
            let mut store = self.tabs.borrow_mut();
            if created_new && loaded != Some(failed_id) {
                let _ = store.close(failed_id);
            }
            if let Some(loaded_id) = loaded
                && store.get(loaded_id).is_some()
            {
                store.force_set_active(loaded_id);
            }
        }
        self.sync_bar();
    }

    /// Foreground open of a prepared VOD/PGC stream from the main window:
    /// deduplicates against existing tabs, activates on hit, or appends and
    /// mounts on miss (reusing the active `DetailPage` / single `Player` when
    /// possible).
    pub fn open_vod(
        self: &Rc<Self>,
        mut prepared: PreparedVod,
        thread: Option<bili_api::ThreadAnchor>,
    ) -> anyhow::Result<()> {
        crate::open_timing::mark("prepared");
        prepared.session.playback_source()?;
        self.cancel_pending_switch();

        let spec = TabSpec::from_prepared_vod(&prepared);
        let outcome = self.tabs.borrow_mut().open_foreground(spec);
        self.sync_bar();

        match outcome {
            OpenOutcome::AlreadyActive(id) | OpenOutcome::ActivatedExisting { id, .. }
                if self.loaded_tab_id() == Some(id) && prepared.queue.is_none() =>
            {
                self.present_window(true);
                if let Some(anchor) = thread {
                    let detail = self.active.borrow().as_ref().and_then(|s| match &s.host {
                        SlotHost::Detail(d) => Some(Rc::clone(d)),
                        SlotHost::Live(_) => None,
                    });
                    if let Some(detail) = detail {
                        detail.open_anchor(anchor);
                    }
                }
                Ok(())
            }
            OpenOutcome::ActivatedExisting { id, .. } => {
                self.capture_loaded_snapshot();
                let has_snapshot = self.tabs.borrow().snapshot(id).is_some();
                if has_snapshot && thread.is_none() && prepared.queue.is_none() {
                    self.present_window(true);
                    self.activate_tab_load(id);
                    return Ok(());
                }
                self.tabs.borrow_mut().set_snapshot(id, None);
                let queue = prepared.queue.take();
                let res = self.mount_vod_for_tab(
                    id,
                    VodMount {
                        prepared,
                        decision: SwitchDecision::Resume,
                        queue,
                        speed: None,
                        thread,
                        present_window: true,
                    },
                );
                if res.is_err() {
                    self.rollback_failed_mount(id, false);
                }
                res
            }
            OpenOutcome::AlreadyActive(id) | OpenOutcome::CreatedAndActivated { id, .. } => {
                let created_new = matches!(outcome, OpenOutcome::CreatedAndActivated { .. });
                self.capture_loaded_snapshot();
                let queue = prepared.queue.take();
                let res = self.mount_vod_for_tab(
                    id,
                    VodMount {
                        prepared,
                        decision: SwitchDecision::Resume,
                        queue,
                        speed: None,
                        thread,
                        present_window: true,
                    },
                );
                if res.is_err() {
                    self.rollback_failed_mount(id, created_new);
                }
                res
            }
        }
    }

    /// Foreground open of a prepared live room from the main window:
    /// deduplicates by canonical long `room_id`.
    pub fn open_live(self: &Rc<Self>, session: LiveSession) -> anyhow::Result<()> {
        crate::open_timing::mark("prepared");
        self.cancel_pending_switch();

        let spec = TabSpec::from_live_room(session.room());
        let outcome = self.tabs.borrow_mut().open_foreground(spec);
        self.sync_bar();

        match outcome {
            OpenOutcome::AlreadyActive(id) | OpenOutcome::ActivatedExisting { id, .. }
                if self.loaded_tab_id() == Some(id) =>
            {
                self.present_window(true);
                Ok(())
            }
            OpenOutcome::AlreadyActive(id)
            | OpenOutcome::ActivatedExisting { id, .. }
            | OpenOutcome::CreatedAndActivated { id, .. } => {
                let created_new = matches!(outcome, OpenOutcome::CreatedAndActivated { .. });
                self.capture_loaded_snapshot();
                let res = self.mount_live_for_tab(id, session, true);
                if res.is_err() {
                    self.rollback_failed_mount(id, created_new);
                }
                res
            }
        }
    }

    /// Append a lightweight tab in the background without activating it,
    /// stealing focus, or creating any mpv/network/page resources.
    pub fn open_background(self: &Rc<Self>, spec: TabSpec) -> BackgroundOutcome {
        let out = self.tabs.borrow_mut().open_background(spec);
        self.sync_bar();
        out
    }

    /// Whether this window holds at least one tab.
    pub fn has_tabs(&self) -> bool {
        !self.tabs.borrow().tabs().is_empty()
    }

    /// Whether this window currently has an active tab selected.
    pub fn has_active_tab(&self) -> bool {
        self.tabs.borrow().active_id().is_some()
    }

    /// If `key` is already open in this window, activate it (preserving any
    /// local snapshot) and present the window; returns `false` if not present.
    pub fn try_activate_existing_tab(self: &Rc<Self>, key: &TabKey) -> bool {
        let Some(id) = self.tabs.borrow().find_by_key(key) else {
            return false;
        };
        if self.tabs.borrow().active_id() == Some(id) && self.loaded_tab_id() == Some(id) {
            self.present_window(true);
            return true;
        }
        self.activate_tab(id);
        self.present_window(true);
        true
    }

    /// Activate the first tab when no tab is active yet (e.g. clicking "查看"
    /// on a pending background-open toast), or present the window if already
    /// active.
    pub fn activate_first_tab_and_present(self: &Rc<Self>) {
        let first_id = {
            let store = self.tabs.borrow();
            if store.active_id().is_some() {
                None
            } else {
                store.tabs().first().map(|t| t.id)
            }
        };
        if let Some(id) = first_id {
            self.tabs.borrow_mut().force_set_active(id);
            self.sync_bar();
            self.present_window(true);
            self.activate_tab_load(id);
        } else if self.has_tabs() {
            self.present_window(true);
        }
    }

    /// Replace the currently active tab with a prepared VOD/PGC stream, or
    /// activate the existing tab if the content is already open elsewhere.
    pub fn replace_active_vod(
        self: &Rc<Self>,
        mut prepared: PreparedVod,
        thread: Option<bili_api::ThreadAnchor>,
    ) -> anyhow::Result<()> {
        crate::open_timing::mark("prepared");
        prepared.session.playback_source()?;
        self.cancel_pending_switch();

        let spec = TabSpec::from_prepared_vod(&prepared);
        let outcome = self.tabs.borrow_mut().replace_active(spec);
        self.sync_bar();

        match outcome {
            ReplaceOutcome::ActivatedExisting { id, .. } => {
                self.capture_loaded_snapshot();
                let has_snapshot = self.tabs.borrow().snapshot(id).is_some();
                if has_snapshot && thread.is_none() && prepared.queue.is_none() {
                    self.present_window(true);
                    self.activate_tab_load(id);
                    return Ok(());
                }
                self.tabs.borrow_mut().set_snapshot(id, None);
                let queue = prepared.queue.take();
                let res = self.mount_vod_for_tab(
                    id,
                    VodMount {
                        prepared,
                        decision: SwitchDecision::Resume,
                        queue,
                        speed: None,
                        thread,
                        present_window: true,
                    },
                );
                if res.is_err() {
                    self.rollback_failed_mount(id, false);
                }
                res
            }
            ReplaceOutcome::CreatedAndActivated { id } | ReplaceOutcome::ReplacedInPlace(id) => {
                let created_new = matches!(outcome, ReplaceOutcome::CreatedAndActivated { .. });
                let queue = prepared.queue.take();
                let res = self.mount_vod_for_tab(
                    id,
                    VodMount {
                        prepared,
                        decision: SwitchDecision::Resume,
                        queue,
                        speed: None,
                        thread,
                        present_window: true,
                    },
                );
                if res.is_err() {
                    self.rollback_failed_mount(id, created_new);
                }
                res
            }
        }
    }

    /// Replace the currently active tab with a prepared live room, or activate
    /// the existing tab if that room is already open elsewhere.
    pub fn replace_active_live(self: &Rc<Self>, session: LiveSession) -> anyhow::Result<()> {
        crate::open_timing::mark("prepared");
        self.cancel_pending_switch();

        let spec = TabSpec::from_live_room(session.room());
        let outcome = self.tabs.borrow_mut().replace_active(spec);
        self.sync_bar();

        match outcome {
            ReplaceOutcome::ActivatedExisting { id, .. } => {
                self.capture_loaded_snapshot();
                let res = self.mount_live_for_tab(id, session, true);
                if res.is_err() {
                    self.rollback_failed_mount(id, false);
                }
                res
            }
            ReplaceOutcome::CreatedAndActivated { id } | ReplaceOutcome::ReplacedInPlace(id) => {
                let created_new = matches!(outcome, ReplaceOutcome::CreatedAndActivated { .. });
                let res = self.mount_live_for_tab(id, session, true);
                if res.is_err() {
                    self.rollback_failed_mount(id, created_new);
                }
                res
            }
        }
    }

    /// Activate an existing tab by `TabId` (sidebar click, shortcut, or
    /// in-page deduplication).
    pub fn activate_tab(self: &Rc<Self>, id: TabId) {
        if self.tabs.borrow().index_of(id).is_none() {
            return;
        }
        if self.loaded_tab_id() == Some(id)
            && self.tabs.borrow().active_id() == Some(id)
            && self.switch_worker.borrow().is_none()
        {
            return;
        }
        self.capture_loaded_snapshot();
        self.tabs.borrow_mut().force_set_active(id);
        self.sync_bar();
        self.activate_tab_load(id);
    }

    pub fn activate_next_tab(self: &Rc<Self>) {
        self.capture_loaded_snapshot();
        let next = self.tabs.borrow_mut().activate_next();
        if let Some((_, next_id)) = next {
            self.sync_bar();
            self.activate_tab_load(next_id);
        }
    }

    pub fn activate_prev_tab(self: &Rc<Self>) {
        self.capture_loaded_snapshot();
        let next = self.tabs.borrow_mut().activate_prev();
        if let Some((_, next_id)) = next {
            self.sync_bar();
            self.activate_tab_load(next_id);
        }
    }

    pub fn close_active_tab(self: &Rc<Self>) {
        let active = self.tabs.borrow().active_id();
        if let Some(id) = active {
            self.close_tab(id);
        } else {
            self.close();
        }
    }

    /// If the currently mounted playback host belongs to a tab that has just
    /// been closed, silence/release it immediately so closed tabs never keep
    /// playing audio while the replacement tab prepares.
    fn stop_closed_loaded_host(&self) {
        let Some(loaded_id) = self.loaded_tab_id() else {
            return;
        };
        if self.tabs.borrow().get(loaded_id).is_some() {
            return;
        }
        self.mpris.take();
        let is_loaded_live = matches!(
            self.active.borrow().as_ref(),
            Some(ActiveSlot {
                host: SlotHost::Live(_),
                ..
            })
        );
        if is_loaded_live {
            self.release_active(false);
        } else {
            let page = self.active.borrow().as_ref().map(|s| Rc::clone(&s.page));
            if let Some(page) = page {
                page.ensure_paused();
            }
        }
    }

    pub fn close_tab(self: &Rc<Self>, id: TabId) {
        let outcome = self.tabs.borrow_mut().close(id);
        self.sync_bar();
        match outcome {
            CloseOutcome::NotFound => {}
            CloseOutcome::ClosedInactive => {
                self.stop_closed_loaded_host();
            }
            CloseOutcome::ClosedActiveSwitchedTo { next_id, .. } => {
                self.stop_closed_loaded_host();
                self.activate_tab_load(next_id);
            }
            CloseOutcome::ClosedLastTab { .. } => {
                self.cancel_pending_switch();
                self.close();
            }
        }
    }

    fn close_other_tabs(self: &Rc<Self>, keep_id: TabId) {
        let out = self.tabs.borrow_mut().close_others(keep_id);
        self.sync_bar();
        self.stop_closed_loaded_host();
        if out.switched_active.is_some() {
            self.activate_tab_load(keep_id);
        }
    }

    fn close_tabs_below(self: &Rc<Self>, anchor_id: TabId) {
        let out = self.tabs.borrow_mut().close_below(anchor_id);
        self.sync_bar();
        self.stop_closed_loaded_host();
        if out.switched_active.is_some() {
            self.activate_tab_load(anchor_id);
        }
    }

    fn activate_tab_load(self: &Rc<Self>, target_id: TabId) {
        self.cancel_pending_switch();
        let ticket_gen = self.switch_seq.get();

        // If the user rapidly clicked A → B → A while B was still loading,
        // A is already mounted and alive: cancelling B's worker is enough.
        if self.loaded_tab_id() == Some(target_id) {
            return;
        }

        let (target, snapshot) = {
            let store = self.tabs.borrow();
            let Some(entry) = store.get(target_id) else {
                return;
            };
            (entry.target.clone(), entry.snapshot.clone())
        };

        let client = self.coordinator.client().clone();
        let pref = vod::saved_preference();
        // `VodRequest::in_app` reads main-thread playback settings, so build it
        // here before hopping onto the tokio runtime.
        let aid_req = match &target {
            TabTarget::Archive { bvid, aid, .. } if bvid.is_empty() && *aid > 0 => {
                Some(VodRequest::in_app(format!("av{aid}")))
            }
            _ => None,
        };
        let worker = runtime::spawn(async move {
            match target {
                TabTarget::Archive { bvid, aid, cid } => {
                    let prepared = if let Some(req) = aid_req {
                        vod::prepare_on(client, &req).await?
                    } else if bvid.is_empty() {
                        anyhow::bail!("missing archive identifier (aid={aid})");
                    } else if let Some(snap) = snapshot {
                        let target_cid = snap.cid.or(cid);
                        let start_pos = snap.effective_start_pos();
                        vod::prepare_bvid_at(client, &bvid, target_cid, start_pos, pref, true)
                            .await?
                    } else {
                        vod::prepare_bvid(
                            client,
                            &bvid,
                            cid,
                            pref,
                            ProgressMode::switch(true, cid.is_some()),
                        )
                        .await?
                    };
                    Ok::<TabPrepared, anyhow::Error>(TabPrepared::Vod(Box::new(prepared)))
                }
                TabTarget::Pgc { season_id, ep_id } => {
                    let prepared = if let Some(snap) = snapshot {
                        let target_ep = snap.ep_id.or(ep_id);
                        let start_pos = snap.effective_start_pos();
                        vod::prepare_pgc_snapshot(client, season_id, target_ep, start_pos, pref)
                            .await?
                    } else {
                        let intent = PgcRef {
                            id: ep_id
                                .filter(|&e| e > 0)
                                .map_or(PgcId::Season(season_id), PgcId::Episode),
                            start: None,
                        };
                        vod::prepare_pgc_on(client, intent, pref).await?
                    };
                    Ok(TabPrepared::Vod(Box::new(prepared)))
                }
                TabTarget::Live { room_id } => {
                    let session =
                        crate::live::prepare(client, bili_api::LiveRoomRef { room_id }).await?;
                    Ok(TabPrepared::Live(Box::new(session)))
                }
            }
        });

        *self.switch_worker.borrow_mut() = Some(worker.abort_handle());
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = worker.await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.switch_seq.get() != ticket_gen || this.window.upgrade().is_none() {
                return;
            }
            this.switch_worker.borrow_mut().take();
            if this.tabs.borrow().get(target_id).is_none() {
                return;
            }
            match result {
                Ok(Ok(TabPrepared::Vod(prepared))) => {
                    // Refresh snapshot of the still-loaded previous tab so
                    // progress during async load is not lost.
                    if this.loaded_tab_id() != Some(target_id)
                        && this
                            .loaded_tab_id()
                            .is_some_and(|id| this.tabs.borrow().get(id).is_some())
                    {
                        this.capture_loaded_snapshot();
                    }
                    let snap = this.tabs.borrow().snapshot(target_id).cloned();
                    let spec = TabSpec::from_prepared_vod(&prepared);
                    let decision = if snap.as_ref().is_some_and(|s| s.paused) {
                        SwitchDecision::Pause
                    } else {
                        SwitchDecision::Resume
                    };
                    let queue = snap.as_ref().and_then(|s| s.queue.clone());
                    let speed = snap.as_ref().and_then(|s| s.speed);
                    if let Err(e) = this.mount_vod_for_tab(
                        target_id,
                        VodMount {
                            prepared: *prepared,
                            decision,
                            queue,
                            speed,
                            thread: None,
                            present_window: false,
                        },
                    ) {
                        this.on_tab_switch_failed(&format!("{e:#}"));
                    } else {
                        // Canonicalize aid-only / ep_id-only keys & targets and
                        // deduplicate against any existing tab with the same work.
                        this.tabs.borrow_mut().sync_content(
                            target_id,
                            spec.key,
                            spec.target,
                            spec.meta,
                        );
                        this.sync_bar();
                    }
                }
                Ok(Ok(TabPrepared::Live(session))) => {
                    if this.loaded_tab_id() != Some(target_id)
                        && this
                            .loaded_tab_id()
                            .is_some_and(|id| this.tabs.borrow().get(id).is_some())
                    {
                        this.capture_loaded_snapshot();
                    }
                    let spec = TabSpec::from_live_room(session.room());
                    {
                        let mut store = this.tabs.borrow_mut();
                        // Canonicalizes short room_id → long room_id and
                        // deduplicates if another tab already holds the room.
                        store.sync_content(target_id, spec.key, spec.target, spec.meta);
                    }
                    if let Err(e) = this.mount_live_for_tab(target_id, *session, false) {
                        this.on_tab_switch_failed(&format!("{e:#}"));
                    } else {
                        this.sync_bar();
                    }
                }
                Ok(Err(e)) => this.on_tab_switch_failed(&format!("{e:#}")),
                Err(e) if !e.is_cancelled() => this.on_tab_switch_failed(&format!("{e:#}")),
                Err(_) => {}
            }
        });
    }

    fn on_tab_switch_failed(&self, err: &str) {
        tracing::warn!(error = err, "tab switch failed");
        crate::toasts::show(&self.toasts, &format!("无法切换标签页：{err}"));
        if let Some(loaded_id) = self.loaded_tab_id() {
            let still_open = self.tabs.borrow().get(loaded_id).is_some();
            if still_open {
                self.tabs.borrow_mut().force_set_active(loaded_id);
            } else {
                // The previously loaded tab was already closed by the user.
                self.release_active(false);
            }
        }
        self.sync_bar();
    }

    /// Mount a prepared VOD/PGC stream for `tab_id`. Reuses the active
    /// `DetailPage` + `PlayerPage` + single `Player` when already hosting VOD;
    /// otherwise performs H8 release before building a fresh `DetailPage`.
    fn mount_vod_for_tab(self: &Rc<Self>, tab_id: TabId, mount: VodMount) -> anyhow::Result<()> {
        let VodMount {
            prepared,
            decision,
            queue,
            speed,
            thread,
            present_window,
        } = mount;
        let track = self.mpris.borrow().is_none().then(|| Track::vod(&prepared));
        let existing_detail = self.active.borrow().as_ref().and_then(|s| match &s.host {
            SlotHost::Detail(detail) => Some(Rc::clone(detail)),
            SlotHost::Live(_) => None,
        });

        if let Some(detail) = existing_detail {
            let ok = detail.switch_to_prepared(prepared, decision, queue, speed, thread);
            if !ok {
                anyhow::bail!("无法加载所选视频流");
            }
            if let Some(track) = track {
                self.attach_mpris(detail.player_page(), track);
            }
            // A reused VOD page must reset just like a freshly mounted host.
            if self.loaded_tab_id() != Some(tab_id) {
                detail.player_page().reset_window_fill();
            }
            if let Some(slot) = self.active.borrow_mut().as_mut() {
                slot.tab_id = tab_id;
            }
            self.present_window(present_window);
            return Ok(());
        }

        self.release_active(false);
        let window = self
            .window
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("player window already closed"))?;
        let player = crate::new_player(self.coordinator.args())?;
        let open_space = {
            let coord = Rc::downgrade(&self.coordinator);
            Rc::new(move |mid: i64, name: String| {
                if let Some(coord) = coord.upgrade() {
                    coord.open_space_in_main(mid, name);
                }
            })
        };
        let open_search = {
            let coord = Rc::downgrade(&self.coordinator);
            Rc::new(move |keyword: String| {
                if let Some(coord) = coord.upgrade() {
                    coord.open_search_in_main(keyword);
                }
            })
        };
        let on_subscription_changed = {
            let coord = Rc::downgrade(&self.coordinator);
            Rc::new(move |target, subscribed| {
                if let Some(coord) = coord.upgrade() {
                    coord.on_subscription_changed(target, subscribed);
                }
            })
        };
        let on_content_changed = {
            let weak = Rc::downgrade(self);
            Rc::new(move |content: &crate::vod::VodContent, cid: u64| {
                if let Some(this) = weak.upgrade()
                    && let Some(loaded_id) = this.loaded_tab_id()
                {
                    let spec = TabSpec::from_vod_content(content, cid);
                    this.tabs.borrow_mut().sync_content(
                        loaded_id,
                        spec.key,
                        spec.target,
                        spec.meta,
                    );
                    this.sync_bar();
                }
            })
        };
        let on_before_switch = {
            let weak = Rc::downgrade(self);
            Rc::new(move |target: &PlayTarget| -> bool {
                let Some(this) = weak.upgrade() else {
                    return false;
                };
                let key = match target {
                    PlayTarget::Cid(_) => None,
                    PlayTarget::Video { bvid, .. } => Some(TabKey::Archive {
                        bvid: bvid.clone(),
                        aid: 0,
                    }),
                    PlayTarget::Pgc { season_id, intent } => {
                        let sid = season_id.unwrap_or(match intent.id {
                            PgcId::Season(s) => s,
                            PgcId::Episode(_) => 0,
                        });
                        let eid = match intent.id {
                            PgcId::Episode(e) => e,
                            PgcId::Season(_) => 0,
                        };
                        (sid > 0 || eid > 0).then_some(TabKey::Pgc {
                            season_id: sid,
                            ep_id: eid,
                        })
                    }
                };
                let Some(key) = key else {
                    return false;
                };
                let existing = this.tabs.borrow().find_by_key(&key);
                if let Some(other_id) = existing
                    && Some(other_id) != this.loaded_tab_id()
                {
                    this.activate_tab(other_id);
                    return true;
                }
                false
            })
        };

        let player_tab_hooks =
            crate::tab_open::TabOpenHooks::for_player(&self.coordinator, &self.toasts);
        let open_tab_bg: Rc<dyn Fn(crate::player_tabs::TabSpec)> =
            Rc::new(move |spec| player_tab_hooks.open_background(spec));

        let track = track.unwrap_or_else(|| Track::vod(&prepared));
        let detail = DetailPage::new(DetailOpen {
            player: Arc::clone(&player),
            prepared,
            queue,
            args: self.coordinator.args().clone(),
            stats: Arc::clone(self.coordinator.stats()),
            cache: Rc::clone(self.coordinator.cover_cache()),
            layout: self.coordinator.layout().current().detail,
            store: Rc::clone(self.coordinator.layout()),
            autosave: self.coordinator.layout_source().allows_autosave(),
            toasts: self.toasts.clone(),
            open_space,
            open_search,
            router: self.link_router(),
            show_back: false,
            on_back: None,
            independent_window_controls: true,
            external_header: true,
            on_expanded: Some(self.expansion_callback()),
            on_focus_main: None,
            window: window.clone(),
            own_mid: self.coordinator.own_mid(),
            on_subscription_changed,
            pgc_follow: Rc::clone(self.coordinator.pgc_follow()),
            initial_paused: decision == SwitchDecision::Pause,
            initial_speed: speed,
            on_content_changed: Some(on_content_changed),
            on_before_switch: Some(on_before_switch),
            open_tab_bg: Some(open_tab_bg),
        });
        let nav_page = detail.nav_page().clone();
        let page = Rc::clone(detail.player_page());
        self.attach_mpris(&page, track);
        let title_binding = nav_page
            .bind_property("title", &window, "title")
            .sync_create()
            .build();
        let anchored = thread.map(|anchor| (Rc::clone(&detail), anchor));
        *self.active.borrow_mut() = Some(ActiveSlot {
            tab_id,
            host: SlotHost::Detail(Rc::clone(&detail)),
            page: Rc::clone(&page),
            player,
            root: nav_page.clone(),
            title_binding,
        });
        if self.tab_bar.is_transitioning() {
            detail.set_sidebar_transition(true, self.tab_bar.current_width_request());
        }
        self.set_content_child(Some(&nav_page));
        self.present_window(present_window);
        page.park_focus();
        crate::open_timing::mark("detail page pushed");
        if let Some((detail, anchor)) = anchored {
            detail.open_anchor(anchor);
        }
        Ok(())
    }

    /// Mount a prepared live room for `tab_id`, releasing any previous slot
    /// first via the H8 order.
    fn mount_live_for_tab(
        self: &Rc<Self>,
        tab_id: TabId,
        session: LiveSession,
        present_window: bool,
    ) -> anyhow::Result<()> {
        self.release_active(false);

        let window = self
            .window
            .upgrade()
            .ok_or_else(|| anyhow::anyhow!("player window already closed"))?;
        let player = crate::new_player(self.coordinator.args())?;
        let open_space: crate::panels::live_info::OpenSpace = {
            let coord = Rc::downgrade(&self.coordinator);
            Rc::new(move |mid: i64, name: String| {
                if let Some(coord) = coord.upgrade() {
                    coord.open_space_in_main(mid, name);
                }
            })
        };
        let on_title_changed = {
            let weak = Rc::downgrade(self);
            Rc::new(move |title: &str| {
                if let Some(this) = weak.upgrade()
                    && let Some(loaded_id) = this.loaded_tab_id()
                    && this
                        .tabs
                        .borrow_mut()
                        .update_title(loaded_id, title.to_owned())
                {
                    this.sync_bar();
                }
            })
        };
        let track = Track::live(&session);
        let live = LivePage::new(LiveOpen {
            player: Arc::clone(&player),
            session,
            args: self.coordinator.args().clone(),
            stats: Arc::clone(self.coordinator.stats()),
            show_back: false,
            on_back: None,
            persist_settings: true,
            independent_window_controls: true,
            external_header: true,
            on_expanded: Some(self.expansion_callback()),
            on_focus_main: None,
            window: window.clone(),
            toasts: self.toasts.clone(),
            cache: Rc::clone(self.coordinator.cover_cache()),
            open_space: Some(open_space),
            store: Rc::clone(self.coordinator.layout()),
            autosave: self.coordinator.layout_source().allows_autosave(),
            on_title_changed: Some(on_title_changed),
        });
        let nav_page = live.nav_page().clone();
        let page = Rc::clone(live.player_page());
        self.attach_mpris(&page, track);
        let title_binding = nav_page
            .bind_property("title", &window, "title")
            .sync_create()
            .build();
        *self.active.borrow_mut() = Some(ActiveSlot {
            tab_id,
            host: SlotHost::Live(Rc::clone(&live)),
            page: Rc::clone(&page),
            player,
            root: nav_page.clone(),
            title_binding,
        });
        if self.tab_bar.is_transitioning() {
            live.set_sidebar_transition(true, self.tab_bar.current_width_request());
        }
        self.set_content_child(Some(&nav_page));
        self.present_window(present_window);
        page.park_focus();
        crate::open_timing::mark("live page pushed");
        Ok(())
    }

    /// Shared rich-text link router for comments inside the player window:
    /// non-playback links route back to the main window (recreating it if
    /// needed); playback links replace the active tab in this player window
    /// (deduplicating against other open tabs); toasts stay local.
    fn link_router(self: &Rc<Self>) -> Rc<LinkRouter> {
        Rc::clone(self.link_router.get_or_init(|| {
            let coord_space = Rc::downgrade(&self.coordinator);
            let coord_search = Rc::downgrade(&self.coordinator);
            let coord_dyn = Rc::downgrade(&self.coordinator);
            let coord_art = Rc::downgrade(&self.coordinator);
            let win_vod = Rc::downgrade(self);
            let win_live = Rc::downgrade(self);
            let toast_win = Rc::downgrade(self);
            let window = self
                .window
                .upgrade()
                .expect("PlayerWindow GTK window alive while creating LinkRouter");
            LinkRouter::new(
                self.coordinator.client().clone(),
                &window,
                LinkHooks {
                    open_space: Rc::new(move |mid, name| {
                        if let Some(coord) = coord_space.upgrade() {
                            coord.open_space_in_main(mid, name);
                        }
                    }),
                    open_search: Rc::new(move |keyword| {
                        if let Some(coord) = coord_search.upgrade() {
                            coord.open_search_in_main(keyword);
                        }
                    }),
                    open_dynamic: Rc::new(move |dyn_id| {
                        if let Some(coord) = coord_dyn.upgrade() {
                            coord.open_dynamic_in_main(dyn_id);
                        }
                    }),
                    open_article: Rc::new(move |article| {
                        if let Some(coord) = coord_art.upgrade() {
                            coord.open_article_in_main(article);
                        }
                    }),
                    open_prepared: Rc::new(move |prepared| match win_vod.upgrade() {
                        Some(this) => this.replace_active_vod(prepared, None),
                        None => Ok(()),
                    }),
                    open_live: Rc::new(move |session| match win_live.upgrade() {
                        Some(this) => this.replace_active_live(session),
                        None => Ok(()),
                    }),
                    toast: Rc::new(move |message: &str| {
                        if let Some(this) = toast_win.upgrade() {
                            crate::toasts::show(&this.toasts, message);
                        }
                    }),
                },
            )
        }))
    }

    pub fn on_login_changed(&self) {
        if let Some(router) = self.link_router.get() {
            router.reset_for_identity();
        }
    }

    pub fn toggle_pause(&self) {
        let page = self.active.borrow().as_ref().map(|s| Rc::clone(&s.page));
        if let Some(page) = page {
            page.toggle_pause();
        }
    }

    pub fn has_active_player(&self) -> bool {
        self.active.borrow().is_some()
    }

    pub fn player_time_pos(&self) -> Option<f64> {
        let slot = self.active.borrow();
        let slot = slot.as_ref()?;
        slot.player.get::<f64>("time-pos").ok()
    }

    pub fn close(&self) {
        if let Some(window) = self.window.upgrade() {
            if window.is_visible() {
                window.close();
            } else {
                window.destroy();
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn present_for_test(&self) {
        if let Some(window) = self.window.upgrade() {
            window.present();
        }
    }

    fn attach_mpris(&self, page: &Rc<PlayerPage>, track: Track) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let coordinator = Rc::downgrade(&self.coordinator);
        self.mpris.replace(Some(MprisService::attach(
            &window,
            page,
            track,
            move || {
                if let Some(coordinator) = coordinator.upgrade() {
                    coordinator.quit_all();
                }
            },
        )));
    }

    fn release_active(&self, unfullscreen: bool) {
        self.mpris.take();
        let Some(slot) = self.active.borrow_mut().take() else {
            return;
        };
        self.release_slot(slot, unfullscreen);
    }

    /// H8 release order: exit fullscreen (on window close) → unbind title →
    /// teardown host (panels, layout, `PlayerPage`) → detach child so video /
    /// danmaku widgets unmap & unrealize synchronously (render thread stops,
    /// subsurfaces & render context freed) → drop page & widget references →
    /// drop the final `Arc<Player>` on the blocking pool after the next idle.
    fn release_slot(&self, slot: ActiveSlot, unfullscreen: bool) {
        if unfullscreen
            && let Some(window) = self.window.upgrade()
            && window.is_fullscreen()
        {
            window.unfullscreen();
        }
        let ActiveSlot {
            tab_id: _,
            host,
            page,
            player,
            root,
            title_binding,
        } = slot;
        title_binding.unbind();
        host.teardown();
        self.set_content_child(None::<&gtk4::Widget>);
        drop(host);
        drop(page);
        drop(root);
        glib::idle_add_local_once(move || {
            runtime::spawn_blocking(move || {
                let started = Instant::now();
                drop(player);
                tracing::info!(
                    ms = started.elapsed().as_secs_f64() * 1e3,
                    "mpv player released"
                );
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VideoPath;
    use crate::player_tabs::{TabMeta, TabTarget};
    use std::time::Duration;

    fn sample_spec(bvid: &str, aid: u64, title: &str) -> TabSpec {
        TabSpec {
            key: TabKey::Archive {
                bvid: bvid.to_owned(),
                aid,
            },
            target: TabTarget::Archive {
                bvid: bvid.to_owned(),
                aid,
                cid: None,
            },
            meta: TabMeta {
                title: title.to_owned(),
                subtitle: "UP".to_owned(),
                cover_url: String::new(),
                is_live: false,
            },
        }
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 1280x720x24' cargo test -p bilinux player_window_tabs -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn player_window_tabs_shortcuts_fullscreen_and_close_last_zero_cycles() {
        if crate::pages::settings::tests::isolate_widget_test(
            "player_window::tests::player_window_tabs_shortcuts_fullscreen_and_close_last_zero_cycles",
        ) {
            return;
        }
        adw::init().expect("display");
        let app = adw::Application::builder()
            .application_id("io.github._12331ms.Bilinux.PlayerTabsTest")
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

        // Sentinel window keeps the process-wide 3s exit watchdog disarmed.
        let sentinel = gtk4::Window::builder().application(&app).build();
        let coord = AppCoordinator::new(
            &app,
            Duration::from_secs(60),
            "no".to_owned(),
            VideoPath::Offload,
        )
        .expect("coordinator");

        let pw = PlayerWindow::new(Rc::clone(&coord));
        let weak_pw = Rc::downgrade(&pw);
        pw.present_for_test();
        pump();

        // Populate 2 background tabs without starting mpv; check Ctrl+B, Ctrl+Tab,
        // Ctrl+Shift+Tab (ISO_Left_Tab), fullscreen hide, and Ctrl+W closing last tab.
        let BackgroundOutcome::CreatedBackground(t1) =
            pw.open_background(sample_spec("BV1tab0001", 1, "Tab 1"))
        else {
            panic!("expected t1");
        };
        let BackgroundOutcome::CreatedBackground(t2) =
            pw.open_background(sample_spec("BV1tab0002", 2, "Tab 2"))
        else {
            panic!("expected t2");
        };
        pw.tabs.borrow_mut().force_set_active(t1);
        pw.sync_bar();
        assert_eq!(pw.tab_bar.test_row_count(), 2);

        // `content_host`, `body`, and `shell` must stay `Overflow::Visible`
        // (clipping stays strictly inside `VerticalTabBar::root`).
        let body = pw.content_host.parent().expect("body box");
        let shell = body.parent().expect("shell box");
        assert!(shell.has_css_class(crate::theme::SHELL_LEFT));
        assert!(shell.has_css_class(crate::theme::PAGE_TOOLBAR));
        assert_eq!(shell.overflow(), gtk4::Overflow::Visible);
        assert_eq!(body.overflow(), gtk4::Overflow::Visible);
        assert!(pw.content_host.has_css_class(crate::theme::PLAYER_SURFACE));
        assert_eq!(pw.content_host.overflow(), gtk4::Overflow::Visible);
        assert_eq!(pw.tab_bar.widget().overflow(), gtk4::Overflow::Hidden);
        assert!(pw.window_header.shows_start_title_buttons());
        assert!(pw.window_header.shows_end_title_buttons());
        assert!(!pw.window_header.shows_back_button());

        // Set a known window title and find the centered title label inside `window_header`.
        let win = pw.window.upgrade().expect("window alive");
        win.set_title(Some("测试播放窗口标题"));
        pump();
        fn find_label(w: &gtk4::Widget, needle: &str) -> Option<gtk4::Label> {
            if let Some(l) = w.downcast_ref::<gtk4::Label>()
                && l.label() == needle
            {
                return Some(l.clone());
            }
            let mut child = w.first_child();
            while let Some(c) = child {
                if let Some(found) = find_label(&c, needle) {
                    return Some(found);
                }
                child = c.next_sibling();
            }
            None
        }
        let title_label =
            find_label(pw.window_header.upcast_ref(), "测试播放窗口标题").expect("header title");
        let origin_in_shell = |w: &gtk4::Widget| {
            let pt = w
                .compute_point(&shell, &gtk4::graphene::Point::new(0.0, 0.0))
                .expect("point in shell");
            (pt.x(), pt.y())
        };

        // Full-width fused header controls & centered title stay anchored across
        // expanded (t = 1.0), mid-transition (t = 0.5), and collapsed (t = 0.0),
        // with matching 8 px corner margins on both collapse and home buttons.
        let collapse = pw.tab_bar.collapse_button();
        let collapse_icon = pw.tab_bar.test_collapse_icon();
        let home_icon = pw.tab_bar.test_home_icon();
        let exp_collapse_icon = origin_in_shell(collapse_icon.upcast_ref());
        let exp_home_icon = origin_in_shell(home_icon.upcast_ref());
        let exp_title = origin_in_shell(title_label.upcast_ref());
        assert!(collapse.is_ancestor(&pw.window_header));
        let header_bounds = pw.window_header.compute_bounds(&shell).unwrap();
        assert_eq!(header_bounds.width(), shell.width() as f32);
        let collapse_bounds = collapse.compute_bounds(&shell).expect("collapse bounds");
        let home_bounds = pw
            .tab_bar
            .test_home_btn()
            .compute_bounds(&shell)
            .expect("home bounds");
        assert_eq!(
            (
                collapse_bounds.x(),
                collapse_bounds.y(),
                collapse_bounds.height()
            ),
            (8.0, 8.0, 36.0)
        );
        assert_eq!(
            (
                home_bounds.x(),
                shell.height() as f32 - (home_bounds.y() + home_bounds.height()),
                home_bounds.height(),
            ),
            (8.0, 8.0, 36.0)
        );
        // `content_host` draws continuous 1 px top + 1 px left right-angle L-border.
        let surface_bounds = pw
            .content_host
            .compute_bounds(&shell)
            .expect("surface bounds");
        assert_eq!(pw.content_host.width() as f32, surface_bounds.width() - 1.0);
        assert_eq!(
            pw.content_host.height() as f32,
            surface_bounds.height() - 1.0
        );

        for t in [0.5, 0.0, 1.0] {
            pw.tab_bar.test_apply_progress(t);
            pump();
            assert_eq!(
                origin_in_shell(collapse_icon.upcast_ref()),
                exp_collapse_icon,
                "collapse icon moved at t={t}"
            );
            assert_eq!(
                origin_in_shell(home_icon.upcast_ref()),
                exp_home_icon,
                "home icon moved at t={t}"
            );
            assert_eq!(
                origin_in_shell(title_label.upcast_ref()),
                exp_title,
                "header title moved at t={t}"
            );
            let bar_w = pw
                .tab_bar
                .widget()
                .compute_bounds(&shell)
                .expect("bar bounds")
                .width();
            let cb = collapse.compute_bounds(&shell).expect("collapse bounds");
            let hb = pw
                .tab_bar
                .test_home_btn()
                .compute_bounds(pw.tab_bar.widget())
                .expect("home bounds");
            assert!(
                cb.x() == 8.0 && cb.y() == 8.0 && cb.x() + cb.width() <= bar_w - 8.0 + 0.5,
                "collapse button {cb:?} must stay aligned inside tab bar ({bar_w}) at t={t}"
            );
            assert!(
                hb.x() == 8.0 && hb.x() + hb.width() <= bar_w + 0.5,
                "home button {hb:?} must stay inside tab bar ({bar_w}) at t={t}"
            );
        }

        // Long titles ellipsize cleanly without inflating minimum window width.
        let long_title = "超长视频标题测试".repeat(30);
        win.set_title(Some(&long_title));
        pump();
        let (min_header_w, _, _, _) = pw.window_header.measure(gtk4::Orientation::Horizontal, -1);
        assert!(
            min_header_w < 400,
            "long title inflated full-width player header min width: {min_header_w}"
        );

        pw.tab_bar.test_drag(60.0);
        pump();
        assert_eq!(pw.tab_bar.current_width_request(), 332);
        assert_eq!(
            crate::appearance::load(&crate::appearance::settings_path()).player_tabs_width,
            332
        );
        // Ctrl+B keeps the resized width across a reversal.
        assert!(!pw.tab_bar.is_collapsed());
        assert_eq!(
            pw.handle_tab_shortcut(gdk::Key::b, gdk::ModifierType::CONTROL_MASK),
            glib::Propagation::Stop
        );
        assert!(pw.tab_bar.is_collapsed());
        assert!(crate::appearance::load(&crate::appearance::settings_path()).player_tabs_collapsed);
        pump();
        assert_eq!(
            pw.handle_tab_shortcut(gdk::Key::B, gdk::ModifierType::CONTROL_MASK),
            glib::Propagation::Stop
        );
        assert!(!pw.tab_bar.is_collapsed());
        assert!(
            !crate::appearance::load(&crate::appearance::settings_path()).player_tabs_collapsed
        );
        // Let the reversal transition settle before continuing.
        for _ in 0..10 {
            pump();
            if !pw.tab_bar.is_transitioning() {
                break;
            }
        }
        assert!(!pw.tab_bar.is_transitioning());

        assert_eq!(pw.tab_bar.current_width_request(), 332);
        // Ctrl+Tab cycles forward t1 -> t2; Ctrl+Shift+ISO_Left_Tab cycles back t2 -> t1.
        assert_eq!(
            pw.handle_tab_shortcut(gdk::Key::Tab, gdk::ModifierType::CONTROL_MASK),
            glib::Propagation::Stop
        );
        assert_eq!(pw.tabs.borrow().active_id(), Some(t2));
        assert_eq!(
            pw.handle_tab_shortcut(
                gdk::Key::ISO_Left_Tab,
                gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK
            ),
            glib::Propagation::Stop
        );
        assert_eq!(pw.tabs.borrow().active_id(), Some(t1));
        pw.cancel_pending_switch();

        // Fullscreen hides full-width header + sidebar and clears 1 px L-border synchronously.
        pw.apply_expanded_chrome(true);
        assert!(!pw.window_header.is_visible());
        assert!(!pw.tab_bar.widget().is_visible());
        assert!(!pw.tab_bar.test_home_btn().is_visible());
        assert!(
            pw.content_host
                .has_css_class(crate::theme::PLAYER_SURFACE_FULLSCREEN)
        );
        assert_eq!(pw.content_host.overflow(), gtk4::Overflow::Visible);
        pump();
        let fs_bounds = pw.content_host.compute_bounds(&shell).expect("fs bounds");
        assert_eq!(fs_bounds.x(), 0.0);
        assert_eq!(fs_bounds.y(), 0.0);
        assert_eq!(pw.content_host.width() as f32, fs_bounds.width());
        assert_eq!(pw.content_host.height() as f32, fs_bounds.height());

        pw.apply_expanded_chrome(false);
        assert!(pw.window_header.is_visible());
        assert!(pw.tab_bar.widget().is_visible());
        assert!(
            !pw.content_host
                .has_css_class(crate::theme::PLAYER_SURFACE_FULLSCREEN)
        );
        assert_eq!(pw.content_host.overflow(), gtk4::Overflow::Visible);
        pump();
        let restored_bounds = pw
            .content_host
            .compute_bounds(&shell)
            .expect("restored bounds");
        assert_eq!(
            pw.content_host.width() as f32,
            restored_bounds.width() - 1.0
        );
        assert_eq!(
            pw.content_host.height() as f32,
            restored_bounds.height() - 1.0
        );

        // Ctrl+W closes active tab t1 -> switches to t2; second Ctrl+W closes last tab
        // and closes PlayerWindow with zero Rc cycles.
        assert_eq!(
            pw.handle_tab_shortcut(gdk::Key::w, gdk::ModifierType::CONTROL_MASK),
            glib::Propagation::Stop
        );
        assert_eq!(pw.tabs.borrow().len(), 1);
        assert_eq!(pw.tabs.borrow().active_id(), Some(t2));
        pw.cancel_pending_switch();

        assert_eq!(
            pw.handle_tab_shortcut(gdk::Key::w, gdk::ModifierType::CONTROL_MASK),
            glib::Propagation::Stop
        );
        drop(pw);
        pump();
        assert!(
            weak_pw.upgrade().is_none(),
            "closing the last tab must close and drop PlayerWindow with zero Rc cycles"
        );

        drop(coord);
        sentinel.destroy();
        pump();
    }
}
