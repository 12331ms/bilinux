//! Process-wide application coordinator shared by the browsing window
//! ([`crate::app_window::AppWindow`]) and the independent playback window
//! ([`crate::player_window::PlayerWindow`]).
//!
//! Ownership rule (zero `Rc` cycles):
//! - Both windows hold a strong `Rc<AppCoordinator>`.
//! - Each window anchors itself on its own `adw::ApplicationWindow::destroy`
//!   signal.
//! - `AppCoordinator` holds ONLY `Weak` references to windows, so closing
//!   either window drops it immediately while the other stays alive.
//! - When the last window closes, `AppCoordinator` drops and removes its
//!   app-level Unix signal sources.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use bili_api::{ArticleRef, Client, ClientConfig, ThreadAnchor};
use gtk4::{gdk, gio, glib, prelude::*};
use libadwaita as adw;

use crate::app_window::AppWindow;
use crate::appearance::AppearanceState;
use crate::cover_cache::CoverCache;
use crate::dyn_interact::DynStateStore;
use crate::layout_config::{self, LayoutStore, LoadSource};
use crate::live::LiveSession;
use crate::msg_alert::MsgBadge;
use crate::msg_model::MsgTab;
use crate::pages::account::{self, IdentitySwitchKind, LoginState};
use crate::pgc_follow::PgcFollowStore;
use crate::player_tabs::{BackgroundOutcome, TabKey, TabSpec};
use crate::player_window::PlayerWindow;
use crate::runtime;
use crate::stats::Stats;
use crate::subscribe_button::SubTarget;
use crate::vod::{self, PreparedVod};
use crate::{Args, VideoPath};

/// Result of appending a lightweight tab in the background via
/// [`AppCoordinator::open_tab_background`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundOpenOutcome {
    /// Appended directly to an already-open `PlayerWindow` tab bar.
    CreatedInPlayer,
    /// Queued in `AppCoordinator` because no `PlayerWindow` is currently open
    /// (zero hidden GTK windows created).
    CreatedPending,
    /// Content already exists in the open `PlayerWindow` or pending queue.
    AlreadyExists,
}

/// Deduplicate and enqueue a background tab into a pending list when no
/// `PlayerWindow` is open.
fn enqueue_pending_tab(queue: &mut Vec<TabSpec>, spec: TabSpec) -> BackgroundOpenOutcome {
    if let Some(existing) = queue.iter_mut().find(|t| t.key == spec.key) {
        existing.key.merge_from(&spec.key);
        existing.meta.merge_from(&spec.meta);
        return BackgroundOpenOutcome::AlreadyExists;
    }
    queue.push(spec);
    BackgroundOpenOutcome::CreatedPending
}

pub struct AppCoordinator {
    app: adw::Application,
    client: Client,
    args: Args,
    stats: Arc<Stats>,
    qr_ttl: Duration,
    layout: Rc<LayoutStore>,
    layout_source: LoadSource,
    layout_toast_shown: Cell<bool>,
    boot_toast: Cell<Option<&'static str>>,
    cover_cache: Rc<CoverCache>,
    dyn_store: Rc<DynStateStore>,
    pgc_follow: Rc<PgcFollowStore>,
    msg_badge: Rc<MsgBadge>,
    login: RefCell<LoginState>,
    boot_nav: RefCell<Option<bili_api::NavInfo>>,
    session_booted: Cell<bool>,
    session_settled: Cell<bool>,
    main_window: RefCell<Weak<AppWindow>>,
    player_window: RefCell<Weak<PlayerWindow>>,
    /// Lightweight background tabs queued while no `PlayerWindow` is open,
    /// drained in order as soon as a `PlayerWindow` is created or "查看" is
    /// clicked. Never allocates an invisible GTK window.
    pending_background_tabs: RefCell<Vec<TabSpec>>,
    quitting: Cell<bool>,
    signals: RefCell<Vec<glib::SourceId>>,
}

impl AppCoordinator {
    /// Construct the process-wide coordinator, install bundled icons/theme,
    /// load `layout.json`, and register app-level Unix signals once.
    ///
    /// Returns `None` only when `bili_api::Client` cannot be constructed.
    pub fn new(
        app: &adw::Application,
        qr_ttl: Duration,
        hwdec: String,
        video_path: VideoPath,
    ) -> Option<Rc<Self>> {
        let client = match Client::new(ClientConfig {
            qr_ttl,
            ..ClientConfig::default()
        }) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(error = %e, "cannot create bili-api client");
                return None;
            }
        };

        crate::icons::install();
        // Before theme::install() and any window: first frame uses saved scheme & palette.
        crate::theme::apply_saved_appearance();
        crate::theme::install();

        let (layout_store, layout_source) = LayoutStore::load();
        let layout = Rc::new(layout_store);
        let stats = Arc::new(Stats::from_env());
        let cover_cache = CoverCache::new(client.clone());
        let dyn_store = DynStateStore::new();
        let pgc_follow = PgcFollowStore::new();
        let args = Args {
            hwdec,
            video_path,
            looping: false,
            uri: None,
            dm_file: None,
        };

        let this = Rc::new(Self {
            app: app.clone(),
            msg_badge: MsgBadge::new(client.clone(), AppearanceState::get().msg_rail_badge()),
            client,
            args,
            stats,
            qr_ttl,
            layout,
            layout_source,
            layout_toast_shown: Cell::new(false),
            boot_toast: Cell::new(None),
            cover_cache,
            dyn_store,
            pgc_follow,
            login: RefCell::new(LoginState::LoggedOut),
            boot_nav: RefCell::new(None),
            session_booted: Cell::new(false),
            session_settled: Cell::new(false),
            main_window: RefCell::new(Weak::new()),
            player_window: RefCell::new(Weak::new()),
            pending_background_tabs: RefCell::new(Vec::new()),
            quitting: Cell::new(false),
            signals: RefCell::new(Vec::new()),
        });

        this.register_messages();
        this.register_unix_signals();
        Some(this)
    }

    pub fn msg_badge(&self) -> &Rc<MsgBadge> {
        &self.msg_badge
    }

    fn register_messages(self: &Rc<Self>) {
        let appearance = AppearanceState::get();
        self.msg_badge
            .bind_application(&self.app, appearance.msg_desktop_notify());
        let badge = Rc::downgrade(&self.msg_badge);
        appearance.connect_msg_rail_badge_while(&self.app, move |_, on| {
            if let Some(badge) = badge.upgrade() {
                badge.set_enabled(on);
            }
        });
        let badge = Rc::downgrade(&self.msg_badge);
        appearance.connect_msg_desktop_notify_while(&self.app, move |_, on| {
            if let Some(badge) = badge.upgrade() {
                badge.set_desktop_notify(on);
            }
        });

        let action = gio::SimpleAction::new("open-messages", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        action.connect_activate(move |_, target| {
            if let Some(this) = weak.upgrade()
                && this.is_logged_in()
                && let Some(key) = target.and_then(glib::Variant::str)
                && let Some(tab) = MsgTab::ALL.into_iter().find(|tab| tab.key() == key)
            {
                this.ensure_main_window().open_messages(tab);
            }
        });
        self.app.add_action(&action);
    }

    fn register_unix_signals(self: &Rc<Self>) {
        // SIGUSR1 toggles pause on the active player window (acceptance scripts);
        // keeps working even after the main browsing window is closed.
        {
            let weak = Rc::downgrade(self);
            self.signals
                .borrow_mut()
                .push(glib_unix::unix_signal_add_local(libc::SIGUSR1, move || {
                    if let Some(coord) = weak.upgrade() {
                        coord.toggle_pause();
                    }
                    glib::ControlFlow::Continue
                }));
        }

        // SIGTERM / SIGINT gracefully close every open window in order.
        for signal in [libc::SIGTERM, libc::SIGINT] {
            let weak = Rc::downgrade(self);
            self.signals
                .borrow_mut()
                .push(glib_unix::unix_signal_add_local(signal, move || {
                    tracing::info!(signal, "termination signal; closing windows");
                    if let Some(coord) = weak.upgrade() {
                        coord.quit_all();
                    }
                    glib::ControlFlow::Continue
                }));
        }

        // Debug-only: re-read layout.json into memory (no write) so the
        // rail can be rearranged without the editor.
        if std::env::var("BILINUX_LAYOUT_RELOAD").as_deref() == Ok("1") {
            let weak = Rc::downgrade(self);
            self.signals
                .borrow_mut()
                .push(glib_unix::unix_signal_add_local(libc::SIGUSR2, move || {
                    if let Some(coord) = weak.upgrade() {
                        let loaded = layout_config::load(&layout_config::layout_path());
                        coord.layout.replace_in_memory(loaded.config);
                    }
                    glib::ControlFlow::Continue
                }));
        }
    }

    pub fn app(&self) -> &adw::Application {
        &self.app
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn args(&self) -> &Args {
        &self.args
    }

    /// Playback-window stats instance (isolated from `AppWindow`'s frame clock).
    pub fn stats(&self) -> &Arc<Stats> {
        &self.stats
    }

    pub fn qr_ttl(&self) -> Duration {
        self.qr_ttl
    }

    pub fn layout(&self) -> &Rc<LayoutStore> {
        &self.layout
    }

    pub fn layout_source(&self) -> LoadSource {
        self.layout_source
    }

    /// Returns the one-shot startup toast message for `layout_source` (if any),
    /// ensuring recreating the main window does not repeat it.
    pub fn take_layout_toast_message(&self) -> Option<&'static str> {
        if self.layout_toast_shown.replace(true) {
            return None;
        }
        match self.layout_source {
            LoadSource::Invalid => Some("布局配置有误，已使用默认值"),
            LoadSource::Repaired => Some("已自动修正"),
            LoadSource::TooNew => Some("布局配置来自更新版本，暂用默认值"),
            LoadSource::Default | LoadSource::File => None,
        }
    }

    /// One-shot startup session restore failure message (cleared once shown).
    pub fn take_boot_toast_message(&self) -> Option<&'static str> {
        self.boot_toast.take()
    }

    pub fn cover_cache(&self) -> &Rc<CoverCache> {
        &self.cover_cache
    }

    pub fn dyn_store(&self) -> &Rc<DynStateStore> {
        &self.dyn_store
    }

    pub fn pgc_follow(&self) -> &Rc<PgcFollowStore> {
        &self.pgc_follow
    }

    pub fn login_state(&self) -> LoginState {
        self.login.borrow().clone()
    }

    pub fn is_logged_in(&self) -> bool {
        matches!(*self.login.borrow(), LoginState::LoggedIn { .. })
    }

    /// Logged-in mid, or 0 when logged out.
    pub fn own_mid(&self) -> i64 {
        match &*self.login.borrow() {
            LoginState::LoggedIn { mid, .. } => *mid,
            LoginState::LoggedOut => 0,
        }
    }

    /// Cached `NavInfo` from startup bootstrap when still logged in as that user.
    pub fn cached_nav(&self) -> Option<bili_api::NavInfo> {
        let mid = self.own_mid();
        if mid <= 0 {
            return None;
        }
        self.boot_nav
            .borrow()
            .as_ref()
            .filter(|nav| nav.is_login && nav.mid == mid)
            .cloned()
    }

    /// Whether startup session bootstrap has settled (or the account page has
    /// already reported a state), so a recreated main window should load the
    /// home feed immediately instead of waiting for `on_boot_login`.
    pub fn is_session_settled(&self) -> bool {
        self.session_settled.get()
    }

    /// Restore the stored session from the keyring once per process so the
    /// initial feed is personalized and `vod::prepare_on` can proceed.
    pub fn boot_session(self: &Rc<Self>) {
        if self.session_booted.replace(true) {
            return;
        }
        let client = self.client.clone();
        let coord = Rc::downgrade(self);
        let switches = crate::guest_mode::switches();
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { account::bootstrap(client, switches).await }).await;
            // In-app opens wait for this (`vod::prepare_on`), whatever the
            // outcome.
            vod::shell_session_settled();
            let Some(coord) = coord.upgrade() else {
                return;
            };
            // An account page boot can finish first, even for the same
            // identity. Never let a late startup error sign that user out.
            if coord.session_settled.replace(true) || crate::guest_mode::switches() != switches {
                tracing::info!("account page: startup boot result superseded");
                return;
            }
            let state = match result {
                Ok(Ok(account::Boot::LoggedIn(nav))) => {
                    *coord.boot_nav.borrow_mut() = Some(nav.clone());
                    LoginState::LoggedIn {
                        uname: nav.uname,
                        mid: nav.mid,
                        face: nav.face,
                    }
                }
                Ok(Ok(account::Boot::Guest | account::Boot::NeedQr)) => {
                    *coord.boot_nav.borrow_mut() = None;
                    LoginState::LoggedOut
                }
                Ok(Err(err)) => {
                    *coord.boot_nav.borrow_mut() = None;
                    tracing::warn!(kind = ?err.kind, detail = %err.detail, "startup session restore failed");
                    let msg = match err.kind {
                        account::AccountErrorKind::Keyring => {
                            "无法访问系统密钥环，已以未登录状态浏览（可在「我的」重试）"
                        }
                        account::AccountErrorKind::Network => {
                            "恢复登录态失败（网络异常），暂以未登录状态浏览"
                        }
                        account::AccountErrorKind::Other => "恢复登录态失败，暂以未登录状态浏览",
                    };
                    coord.boot_toast.set(Some(msg));
                    LoginState::LoggedOut
                }
                Err(_) => {
                    *coord.boot_nav.borrow_mut() = None;
                    tracing::warn!("startup session restore task failed");
                    coord
                        .boot_toast
                        .set(Some("恢复登录态失败，暂以未登录状态浏览"));
                    LoginState::LoggedOut
                }
            };
            coord.on_boot_state(state);
        });
    }

    fn on_boot_state(&self, state: LoginState) {
        *self.login.borrow_mut() = state.clone();
        self.apply_shared_login(&state);
        let main = self.main_window.borrow().upgrade();
        if let Some(main) = main {
            main.on_boot_login(&state);
        }
        let player = self.player_window.borrow().upgrade();
        if let Some(player) = player {
            player.on_login_changed();
        }
    }

    /// Account-page login/logout transition (deduplicated).
    pub fn on_account_state(&self, state: LoginState) {
        if self.session_settled.replace(true) && *self.login.borrow() == state {
            return;
        }
        let logout = matches!(state, LoginState::LoggedOut);
        if logout {
            *self.boot_nav.borrow_mut() = None;
        }
        *self.login.borrow_mut() = state.clone();
        self.apply_shared_login(&state);
        let main = self.main_window.borrow().upgrade();
        if let Some(main) = main {
            main.on_account_login(&state, logout);
        }
        let player = self.player_window.borrow().upgrade();
        if let Some(player) = player {
            player.on_login_changed();
        }
    }

    fn apply_shared_login(&self, state: &LoginState) {
        let (logged_in, mid) = match state {
            LoginState::LoggedIn { mid, .. } => (true, *mid),
            LoginState::LoggedOut => (false, 0),
        };
        self.pgc_follow.reset_identity(logged_in, mid);
        self.msg_badge.set_logged_in(logged_in);
    }

    /// Identity switch (account, logout or guest mode): discard uncommitted
    /// undo toasts, close any open playback window so old-account sessions
    /// cannot linger, and reset the browsing window's stacks.
    pub fn on_identity_switch(&self, kind: IdentitySwitchKind) {
        crate::toasts::discard_undo_toasts();
        *self.boot_nav.borrow_mut() = None;
        self.dyn_store.reset_for_identity();
        self.pgc_follow.reset_identity(false, 0);
        self.msg_badge.set_logged_in(false);
        self.pending_background_tabs.borrow_mut().clear();
        self.close_player_window();
        let main = self.main_window.borrow().upgrade();
        if let Some(main) = main {
            main.on_identity_switch(kind);
        }
    }

    /// Raise the existing main browsing window, or rebuild it on demand if the
    /// user closed it while the playback window stayed open.
    pub fn ensure_main_window(self: &Rc<Self>) -> Rc<AppWindow> {
        if let Some(main) = self.main_window.borrow().upgrade() {
            main.present_window();
            return main;
        }
        let main = AppWindow::new_on(Rc::clone(self));
        *self.main_window.borrow_mut() = Rc::downgrade(&main);
        main.present_window();
        main
    }

    /// Raise / recreate the main browsing window (top-bar "返回主窗口" button).
    pub fn focus_main_window(self: &Rc<Self>) {
        let _ = self.ensure_main_window();
    }

    fn ensure_player_window(self: &Rc<Self>) -> Rc<PlayerWindow> {
        if let Some(player) = self.player_window.borrow().upgrade() {
            return player;
        }
        let player = PlayerWindow::new(Rc::clone(self));
        *self.player_window.borrow_mut() = Rc::downgrade(&player);
        player
    }

    fn drain_pending_into(&self, pw: &Rc<PlayerWindow>) {
        let pending: Vec<TabSpec> = self
            .pending_background_tabs
            .borrow_mut()
            .drain(..)
            .collect();
        for spec in pending {
            let _ = pw.open_background(spec);
        }
    }

    /// Open a prepared VOD/PGC stream in the reusable independent player window.
    pub fn open_vod(
        self: &Rc<Self>,
        prepared: PreparedVod,
        thread: Option<ThreadAnchor>,
    ) -> anyhow::Result<()> {
        let pw = self.ensure_player_window();
        self.drain_pending_into(&pw);
        let res = pw.open_vod(prepared, thread);
        if res.is_err() && !pw.has_active_player() {
            pw.close();
        }
        res
    }

    /// Open a prepared live room in the reusable independent player window.
    pub fn open_live(self: &Rc<Self>, session: LiveSession) -> anyhow::Result<()> {
        let pw = self.ensure_player_window();
        self.drain_pending_into(&pw);
        let res = pw.open_live(session);
        if res.is_err() && !pw.has_active_player() {
            pw.close();
        }
        res
    }

    /// Whether an independent player window is currently open with an active tab.
    pub fn has_active_player_tab(&self) -> bool {
        self.player_window
            .borrow()
            .upgrade()
            .is_some_and(|pw| pw.has_active_tab())
    }

    /// If `key` already exists in the open `PlayerWindow`, activate that tab
    /// (preserving its local snapshot) and present the window; returns `false`
    /// if the player window is closed or does not contain `key`.
    pub fn try_activate_existing_tab(&self, key: &TabKey) -> bool {
        let player = self.player_window.borrow().upgrade();
        player.is_some_and(|pw| pw.try_activate_existing_tab(key))
    }

    /// Append a lightweight tab in the background without activating it,
    /// creating playback resources, stealing focus, or spawning a hidden
    /// `PlayerWindow` when none is open yet.
    pub fn open_tab_background(&self, spec: TabSpec) -> BackgroundOpenOutcome {
        let player = self.player_window.borrow().upgrade();
        if let Some(pw) = player
            && pw.has_tabs()
        {
            return match pw.open_background(spec) {
                BackgroundOutcome::CreatedBackground(_) => BackgroundOpenOutcome::CreatedInPlayer,
                BackgroundOutcome::AlreadyExists(_) => BackgroundOpenOutcome::AlreadyExists,
            };
        }
        enqueue_pending_tab(&mut self.pending_background_tabs.borrow_mut(), spec)
    }

    /// Open the player window and activate the first queued background tab
    /// (invoked by the "查看" action button on the main-window background-open
    /// toast).
    pub fn open_pending_background_tabs(self: &Rc<Self>) {
        let player = self.player_window.borrow().upgrade();
        if let Some(pw) = player
            && pw.has_tabs()
        {
            self.drain_pending_into(&pw);
            pw.activate_first_tab_and_present();
            return;
        }
        if self.pending_background_tabs.borrow().is_empty() {
            return;
        }
        let pw = self.ensure_player_window();
        self.drain_pending_into(&pw);
        pw.activate_first_tab_and_present();
    }

    /// Replace the player window's active tab with a prepared VOD/PGC stream
    /// (or activate an existing tab if already open elsewhere).
    pub fn replace_active_vod(
        self: &Rc<Self>,
        prepared: PreparedVod,
        thread: Option<ThreadAnchor>,
    ) -> anyhow::Result<()> {
        let pw = self.ensure_player_window();
        self.drain_pending_into(&pw);
        let res = pw.replace_active_vod(prepared, thread);
        if res.is_err() && !pw.has_active_player() {
            pw.close();
        }
        res
    }

    /// Replace the player window's active tab with a prepared live room (or
    /// activate an existing tab if already open elsewhere).
    pub fn replace_active_live(self: &Rc<Self>, session: LiveSession) -> anyhow::Result<()> {
        let pw = self.ensure_player_window();
        self.drain_pending_into(&pw);
        let res = pw.replace_active_live(session);
        if res.is_err() && !pw.has_active_player() {
            pw.close();
        }
        res
    }

    /// Cross-window navigation from `PlayerWindow` → `AppWindow`.
    /// Non-search pages open in `AppWindow`'s dedicated external browse stack
    /// so they never push onto Home / Dynamics / Search / Messages / Mine.
    pub fn open_space_in_main(self: &Rc<Self>, mid: i64, name: String) {
        let main = self.ensure_main_window();
        main.open_external_space(mid, name);
    }

    pub fn open_search_in_main(self: &Rc<Self>, keyword: String) {
        let main = self.ensure_main_window();
        main.open_search(keyword);
    }

    pub fn open_dynamic_in_main(self: &Rc<Self>, dyn_id: String) {
        let main = self.ensure_main_window();
        main.open_external_dynamic(dyn_id);
    }

    pub fn open_article_in_main(self: &Rc<Self>, article: ArticleRef) {
        let main = self.ensure_main_window();
        main.open_external_article(article);
    }

    pub fn on_subscription_changed(&self, target: SubTarget, subscribed: bool) {
        let main = self.main_window.borrow().upgrade();
        if let Some(main) = main {
            main.on_subscription_changed(target, subscribed);
        }
    }

    pub fn toggle_pause(&self) {
        let player = self.player_window.borrow().upgrade();
        if let Some(player) = player {
            player.toggle_pause();
        }
    }

    pub fn has_active_player(&self) -> bool {
        self.player_window
            .borrow()
            .upgrade()
            .is_some_and(|pw| pw.has_active_player())
    }

    pub fn player_time_pos(&self) -> Option<f64> {
        self.player_window
            .borrow()
            .upgrade()
            .and_then(|pw| pw.player_time_pos())
    }

    pub fn close_player_window(&self) {
        let player = self.player_window.borrow().upgrade();
        if let Some(player) = player {
            player.close();
        }
    }

    /// Called from every window's `close-request` handler.
    ///
    /// Closing one window while the other remains open does NOT start the exit
    /// watchdog or flush undo toasts; only closing the last remaining window
    /// (or an explicit `quit_all`) arms shutdown.
    pub fn on_window_close_request(&self) {
        let remaining = self.app.windows().len();
        if self.quitting.get() || remaining <= 1 {
            crate::window::start_exit_watchdog();
            crate::toasts::flush_undo_toasts();
        }
    }

    /// Gracefully close every open window (`Ctrl+Q`, `SIGTERM`, `SIGINT`).
    pub fn quit_all(&self) {
        self.quitting.set(true);
        self.pending_background_tabs.borrow_mut().clear();
        crate::window::start_exit_watchdog();
        crate::toasts::flush_undo_toasts();
        let windows: Vec<gtk4::Window> = self.app.windows();
        for w in windows {
            w.close();
        }
    }

    #[cfg(test)]
    pub(crate) fn pending_background_keys(&self) -> Vec<TabKey> {
        self.pending_background_tabs
            .borrow()
            .iter()
            .map(|spec| spec.key.clone())
            .collect()
    }
}

impl Drop for AppCoordinator {
    fn drop(&mut self) {
        self.msg_badge.shutdown();
        self.app.remove_action("open-messages");
        for id in self.signals.borrow_mut().drain(..) {
            id.remove();
        }
    }
}

/// Match the configured quit shortcut (default `Ctrl+Q`), ignoring lock
/// modifiers such as CapsLock/NumLock.
#[cfg(test)]
pub fn is_quit_shortcut(key: gdk::Key, mods: gdk::ModifierType) -> bool {
    crate::shortcuts::with(|s| s.matches(crate::shortcuts::ShortcutAction::QuitApp, key, mods))
}

/// Window-aware quit shortcut check: if the user rebound quit to a chord
/// without a command modifier (`Ctrl`/`Alt`/`Super`), yield while a text input
/// (`Editable` or `TextView`) holds focus.
pub fn is_quit_shortcut_for_window(
    window: &impl IsA<gtk4::Window>,
    key: gdk::Key,
    mods: gdk::ModifierType,
) -> bool {
    let Some(chord) =
        crate::shortcuts::with(|s| s.binding(crate::shortcuts::ShortcutAction::QuitApp))
    else {
        return false;
    };
    if crate::shortcuts::KeyChord::normalize(key, mods) != Some(chord) {
        return false;
    }
    if !chord.mods.has_command_mod() {
        let in_input = gtk4::prelude::GtkWindowExt::focus(window).is_some_and(|focus| {
            focus.ancestor(gtk4::Editable::static_type()).is_some()
                || focus.ancestor(gtk4::TextView::static_type()).is_some()
        });
        if in_input {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_q_quit_shortcut_matches_cleanly() {
        assert!(is_quit_shortcut(
            gdk::Key::q,
            gdk::ModifierType::CONTROL_MASK
        ));
        assert!(is_quit_shortcut(
            gdk::Key::Q,
            gdk::ModifierType::CONTROL_MASK
        ));
        // Lock mask (e.g. CapsLock) does not break Ctrl+Q.
        assert!(is_quit_shortcut(
            gdk::Key::Q,
            gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::LOCK_MASK
        ));
        // Plain `q` (like shortcut) or extra modifiers do not trigger quit.
        assert!(!is_quit_shortcut(gdk::Key::q, gdk::ModifierType::empty()));
        assert!(!is_quit_shortcut(
            gdk::Key::q,
            gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK
        ));
        assert!(!is_quit_shortcut(
            gdk::Key::q,
            gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::ALT_MASK
        ));
        assert!(!is_quit_shortcut(
            gdk::Key::w,
            gdk::ModifierType::CONTROL_MASK
        ));
    }

    #[test]
    fn pending_background_queue_dedups_merges_and_preserves_order() {
        use crate::player_tabs::{TabMeta, TabTarget};

        let mut queue = Vec::new();
        let mk_archive = |bvid: &str, aid: u64, title: &str| TabSpec {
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
                subtitle: String::new(),
                cover_url: String::new(),
                is_live: false,
            },
        };
        let mk_pgc = |season_id: u64, ep_id: u64, title: &str| TabSpec {
            key: TabKey::Pgc { season_id, ep_id },
            target: TabTarget::Pgc {
                season_id,
                ep_id: (ep_id > 0).then_some(ep_id),
            },
            meta: TabMeta {
                title: title.to_owned(),
                subtitle: String::new(),
                cover_url: String::new(),
                is_live: false,
            },
        };

        assert_eq!(
            enqueue_pending_tab(&mut queue, mk_archive("BV1first", 0, "First")),
            BackgroundOpenOutcome::CreatedPending
        );
        assert_eq!(
            enqueue_pending_tab(&mut queue, mk_pgc(0, 9001, "Ep 9001")),
            BackgroundOpenOutcome::CreatedPending
        );
        // Duplicate by bvid merges aid and updated title.
        assert_eq!(
            enqueue_pending_tab(&mut queue, mk_archive("BV1first", 42, "First Updated")),
            BackgroundOpenOutcome::AlreadyExists
        );
        // Duplicate PGC by ep_id merges season_id.
        assert_eq!(
            enqueue_pending_tab(&mut queue, mk_pgc(700, 9001, "Season 700")),
            BackgroundOpenOutcome::AlreadyExists
        );
        assert_eq!(queue.len(), 2);
        assert_eq!(queue[0].meta.title, "First Updated");
        assert_eq!(
            queue[0].key,
            TabKey::Archive {
                bvid: String::new(),
                aid: 42
            }
        );
        assert_eq!(
            queue[1].key,
            TabKey::Pgc {
                season_id: 700,
                ep_id: 0
            }
        );
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 1280x720x24' cargo test -p bilinux coordinator_window_lifecycle -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn coordinator_window_lifecycle_zero_cycles_widget_checks() {
        adw::init().expect("display");
        let app = adw::Application::builder()
            .application_id("io.github._12331ms.Bilinux.LifecycleTest")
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

        // Keep an extra sentinel window registered on `app` so closing the test
        // windows never arms the process-wide 3s exit watchdog.
        let sentinel = gtk4::Window::builder().application(&app).build();

        let coord = AppCoordinator::new(
            &app,
            Duration::from_secs(60),
            "no".to_owned(),
            VideoPath::Offload,
        )
        .expect("coordinator");
        let weak_coord = Rc::downgrade(&coord);

        // 1. Closing `AppWindow` while `PlayerWindow` is open must drop
        // `AppWindow` immediately (zero Rc cycles).
        let main1 = coord.ensure_main_window();
        let weak_main1 = Rc::downgrade(&main1);
        let player1 = coord.ensure_player_window();
        player1.present_for_test();
        let weak_player1 = Rc::downgrade(&player1);
        pump();

        main1.close_for_test();
        drop(main1);
        pump();
        assert!(
            weak_main1.upgrade().is_none(),
            "AppWindow must drop immediately when closed while PlayerWindow stays alive"
        );
        assert!(
            weak_player1.upgrade().is_some(),
            "PlayerWindow must remain alive after AppWindow closes"
        );

        // Trigger a layout notify to ensure dead AppWindow/Home subscribers
        // are pruned rather than lingering on `LayoutStore`.
        let cfg = coord.layout().current();
        coord.layout().replace_in_memory(cfg);

        // 2. Recreating `AppWindow` on demand works cleanly and drops again on close.
        let main2 = coord.ensure_main_window();
        let weak_main2 = Rc::downgrade(&main2);
        pump();
        assert!(weak_main2.upgrade().is_some());
        main2.close_for_test();
        drop(main2);
        pump();
        assert!(
            weak_main2.upgrade().is_none(),
            "recreated AppWindow must also drop cleanly on close"
        );

        // 3. Closing a presented `PlayerWindow` drops it immediately too.
        player1.close();
        drop(player1);
        pump();
        assert!(
            weak_player1.upgrade().is_none(),
            "presented PlayerWindow must drop immediately on close"
        );

        // 3b. Closing an unpresented `PlayerWindow` (e.g. `new_player` failure
        // before first `present()`) must also destroy and drop it cleanly.
        let player2 = coord.ensure_player_window();
        let weak_player2 = Rc::downgrade(&player2);
        player2.close();
        drop(player2);
        pump();
        assert!(
            weak_player2.upgrade().is_none(),
            "unpresented PlayerWindow must drop cleanly on close"
        );

        // 3c. Background-opening while no PlayerWindow exists queues pending
        // tabs without creating a hidden window, deduplicates, and clears on
        // identity switch.
        let windows_before = app.windows().len();
        let bg_spec = TabSpec {
            key: TabKey::Archive {
                bvid: "BV1pending01".into(),
                aid: 101,
            },
            target: crate::player_tabs::TabTarget::Archive {
                bvid: "BV1pending01".into(),
                aid: 101,
                cid: None,
            },
            meta: crate::player_tabs::TabMeta {
                title: "Pending 1".into(),
                subtitle: "UP".into(),
                cover_url: String::new(),
                is_live: false,
            },
        };
        assert_eq!(
            coord.open_tab_background(bg_spec.clone()),
            BackgroundOpenOutcome::CreatedPending
        );
        assert_eq!(
            coord.open_tab_background(bg_spec),
            BackgroundOpenOutcome::AlreadyExists
        );
        assert_eq!(
            app.windows().len(),
            windows_before,
            "background open without PlayerWindow must not spawn a hidden window"
        );
        assert!(!coord.has_active_player_tab());
        assert_eq!(coord.pending_background_tabs.borrow().len(), 1);
        coord.on_identity_switch(IdentitySwitchKind::Logout);
        assert!(
            coord.pending_background_tabs.borrow().is_empty(),
            "identity switch must clear pending background tabs"
        );

        // A login -> login switch must also tear down the active window and
        // invalidate account-specific state, even though both users are in.
        let login = |mid| LoginState::LoggedIn {
            uname: "Fixture".to_owned(),
            mid,
            face: String::new(),
        };
        coord.on_account_state(login(1000));
        coord.pgc_follow().seed_status(42, Some(true));
        let old = coord.ensure_player_window();
        old.present_for_test();
        let weak_old = Rc::downgrade(&old);
        drop(old);
        coord.on_identity_switch(IdentitySwitchKind::Account);
        coord.on_account_state(login(2000));
        pump();
        assert!(weak_old.upgrade().is_none());
        assert_eq!(coord.login_state(), login(2000));
        assert!(coord.pgc_follow().logged_in());
        assert!(coord.pgc_follow().state_of(42).is_none());

        // 4. Dropping the last coordinator reference releases `AppCoordinator`.
        drop(coord);
        pump();
        assert!(
            weak_coord.upgrade().is_none(),
            "AppCoordinator must drop once all windows are gone"
        );

        sentinel.destroy();
        pump();
    }
}
