//! Live room page: the `layout.json` live tree around the embedded
//! `PlayerPage` (room info, streamer card, chat list; see
//! Live room page). Video cell fit / fullscreen / ratio
//! write-back come from the shared [`VideoLayoutHost`].
//!
//! Its only timer is the 30 s room refresh, which runs whether or not the
//! room panel is in the layout and only updates labels.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bili_api::{Client, LiveRoom, LiveRoomRef};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::Args;
use crate::cover_cache::CoverCache;
use crate::layout_build::{self, Built, PanelFactory};
use crate::layout_config::{LayoutStore, PanelId, TreeSlot};
use crate::live::{self, LiveSession, LiveState};
use crate::pages::player::{LiveBind, PageOptions, PageSource, PlayerPage};
use crate::panels::live_chat::LiveChatPanel;
use crate::panels::live_info::{LiveInfoPanel, OpenSpace, StreamerOpen};
use crate::runtime;
use crate::stats::Stats;
use crate::video_layout::{self, FitFamily, VideoLayoutHost, VideoLayoutOpen};

/// Title / online count refresh period.
const ROOM_REFRESH: Duration = Duration::from_secs(30);

pub type OnLiveTitleChanged = Rc<dyn Fn(&str)>;

pub struct LiveOpen {
    pub player: Arc<player::Player>,
    pub session: LiveSession,
    pub args: Args,
    pub stats: Arc<Stats>,
    /// CLI window & standalone `PlayerWindow`: no back button.
    pub show_back: bool,
    pub on_back: Option<Box<dyn Fn()>>,
    /// Persist aspect / fit settings (`true` for in-app live rooms, `false` for
    /// CLI measurement windows).
    pub persist_settings: bool,
    /// Keep header-bar window controls permanently enabled without binding to
    /// the main window's `ShellChromeState` (`RailSide::Top`).
    pub independent_window_controls: bool,
    /// When `true`, the outer host (`PlayerWindow`) owns the full-width
    /// `HeaderBar` and `PLAYER_SURFACE`, so `LivePage` wraps the layout root
    /// directly in `adw::NavigationPage` with zero inner header or surface.
    pub external_header: bool,
    /// Optional host expansion callback run synchronously before
    /// `VideoLayoutHost` arms `set_on_next_allocate` (used with `external_header`).
    pub on_expanded: Option<Rc<dyn Fn(bool)>>,
    /// Optional "return to main window" button on the header bar start
    /// (ignored when `external_header == true`).
    pub on_focus_main: Option<Rc<dyn Fn()>>,
    /// Expansion hides the video's siblings (weakly held).
    pub window: adw::ApplicationWindow,
    pub toasts: adw::ToastOverlay,
    pub cache: Rc<CoverCache>,
    /// Streamer avatar click; `None` in the CLI window (no space page).
    pub open_space: Option<OpenSpace>,
    /// Tree snapshot at construction and drag-end write-back target.
    pub store: Rc<LayoutStore>,
    /// False when `layout.json` came from a newer version (TooNew).
    pub autosave: bool,
    /// Optional host hook fired when the 30 s room refresh observes a new title.
    pub on_title_changed: Option<OnLiveTitleChanged>,
}

/// Live panels the tree asked for; at most one of each (normalize keeps
/// panel ids unique).
#[derive(Default)]
struct LivePanels {
    info: Option<Rc<LiveInfoPanel>>,
    chat: Option<Rc<LiveChatPanel>>,
}

struct LiveFactory<'a> {
    player_widget: gtk4::Widget,
    room: &'a LiveRoom,
    now_unix: i64,
    /// Super Chat avatars in the chat panel's strip.
    cache: Rc<CoverCache>,
    streamer: RefCell<Option<StreamerOpen>>,
    panels: RefCell<LivePanels>,
}

impl PanelFactory for LiveFactory<'_> {
    fn create(&self, id: PanelId) -> gtk4::Widget {
        let mut panels = self.panels.borrow_mut();
        match id {
            PanelId::Video => self.player_widget.clone(),
            PanelId::LiveInfo => {
                let Some(streamer) = self.streamer.borrow_mut().take() else {
                    return hidden_panel();
                };
                let panel = LiveInfoPanel::new(self.room, self.now_unix, streamer);
                let widget = panel.widget();
                panels.info = Some(panel);
                widget
            }
            PanelId::LiveChat => {
                let panel = LiveChatPanel::with_covers(Some(Rc::clone(&self.cache)));
                let widget = panel.widget();
                panels.chat = Some(panel);
                widget
            }
            // normalize and edits keep VOD panels out of the live tree; a
            // hidden child lets the split's sibling fill the space.
            PanelId::Intro | PanelId::Parts | PanelId::Comments | PanelId::Related => {
                tracing::warn!(panel = id.id(), "detail panel in the live tree, hiding it");
                hidden_panel()
            }
        }
    }
}

fn hidden_panel() -> gtk4::Widget {
    let empty = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    empty.set_visible(false);
    empty.upcast()
}

/// Playing, offline, failed and waiting for the network last; loading,
/// buffering, reconnecting and switching are passed through on the way.
fn is_lasting(state: LiveState) -> bool {
    matches!(
        state,
        LiveState::Playing | LiveState::Offline(_) | LiveState::Failed | LiveState::WaitingNetwork
    )
}

/// What the toast fallback (no room panel in the layout) shows when the
/// lasting state goes from `prev` to `next` (see [`is_lasting`]; the
/// driver never enters `Playing` straight from a lasting state, so the
/// transient ones in between are skipped by the caller). `Failed` is the
/// persistent retry toast, handled apart.
fn fallback_toast(prev: LiveState, next: LiveState, opened_offline: bool) -> Option<String> {
    if prev == next {
        return None;
    }
    match next {
        LiveState::Offline(_) | LiveState::WaitingNetwork => {
            Some(live::header_state_text(next, opened_offline))
        }
        // Going live, or back after a failure / network outage. Plain
        // reconnects stay quiet (the OSD status line shows them).
        LiveState::Playing
            if matches!(
                prev,
                LiveState::Offline(_) | LiveState::Failed | LiveState::WaitingNetwork
            ) =>
        {
            Some(live::header_state_text(next, opened_offline))
        }
        _ => None,
    }
}

/// One fallback step: the lasting state after `next` and the toast for it.
/// A transient `next` says nothing and keeps the lasting state it left, so
/// the next lasting one is compared with that.
fn fallback_step(
    lasting: LiveState,
    next: LiveState,
    opened_offline: bool,
) -> (LiveState, Option<String>) {
    if !is_lasting(next) {
        return (lasting, None);
    }
    (next, fallback_toast(lasting, next, opened_offline))
}

fn now_unix() -> i64 {
    glib::real_time() / 1_000_000
}

pub struct LivePage {
    nav_page: adw::NavigationPage,
    player_page: Rc<PlayerPage>,
    layout: Rc<VideoLayoutHost>,
    info_panel: Option<Rc<LiveInfoPanel>>,
    chat: Option<Rc<LiveChatPanel>>,
    toasts: adw::ToastOverlay,
    /// Toast fallback: the persistent 「重试」 toast while `Failed`.
    fail_toast: RefCell<Option<adw::Toast>>,
    last_state: Cell<LiveState>,
    /// Toast fallback: the last lasting state (or the initial one), which
    /// the next lasting state is compared with.
    lasting_state: Cell<LiveState>,
    client: Client,
    room_id: u64,
    title: RefCell<String>,
    /// The room was not live when the page opened (「未开播」, not 「已下播」).
    opened_offline: bool,
    refresh_source: RefCell<Option<glib::SourceId>>,
    audience_task: RefCell<Option<glib::JoinHandle<()>>>,
    refresh_inflight: RefCell<Option<tokio::task::AbortHandle>>,
    /// The one Super Chat snapshot request (chat panel in the tree only).
    sc_snapshot: RefCell<Option<tokio::task::AbortHandle>>,
    on_title_changed: RefCell<Option<OnLiveTitleChanged>>,
    sidebar_transition: Cell<bool>,
    torn_down: Cell<bool>,
}

impl LivePage {
    pub fn new(open: LiveOpen) -> Rc<Self> {
        let LiveOpen {
            player,
            session,
            args,
            stats,
            show_back,
            on_back,
            persist_settings,
            independent_window_controls,
            external_header,
            on_expanded,
            on_focus_main,
            window,
            toasts,
            cache,
            open_space,
            store,
            autosave,
            on_title_changed,
        } = open;
        let room = session.room().clone();
        let client = session.client();
        let initial = session.initial_state();
        let opened_offline = matches!(initial, LiveState::Offline(_));

        let player_page = PlayerPage::new(
            player,
            &args,
            &stats,
            PageSource::Live(LiveBind { session }),
            PageOptions {
                show_back,
                has_external_header: true,
                title: room.title.clone(),
                on_back,
                owner_row: None,
                toasts: Some(toasts.clone()),
            },
        );
        let initial_aspect = if persist_settings {
            crate::playback_mode::settings().aspect
        } else {
            crate::playback_mode::VideoAspectMode::Auto
        };
        player_page.add_aspect_menu(initial_aspect, persist_settings);

        let tree = store.current().live;
        let toast_sink: crate::follow_button::FollowToast = {
            let toasts = toasts.clone();
            Rc::new(move |message: &str| crate::toasts::show(&toasts, message))
        };
        let factory = LiveFactory {
            player_widget: player_page.widget().clone(),
            room: &room,
            now_unix: now_unix(),
            cache: Rc::clone(&cache),
            streamer: RefCell::new(Some(StreamerOpen {
                client: client.clone(),
                cache,
                uid: room.uid,
                uname: room.uname.clone(),
                toast: toast_sink,
                open_space,
            })),
            panels: RefCell::new(LivePanels::default()),
        };
        let Built {
            root,
            video_path,
            tab_pages: _,
            paneds,
        } = layout_build::build(&tree.root, &factory, None);
        let LivePanels {
            info: info_panel,
            chat,
        } = factory.panels.into_inner();
        // One live tree, always the landscape family: fit needs a handle
        // on both axes of the video cell, or a lock would crop.
        let fit_available = video_layout::fit_available(FitFamily::Landscape, &tree.root);
        tracing::debug!(
            info = info_panel.is_some(),
            chat = chat.is_some(),
            fit = fit_available,
            "live page tree built"
        );

        let (nav_page, on_expanded_cb) = if external_header {
            let nav_page = adw::NavigationPage::with_tag(&root, &room.title, "live");
            let expanded_cb: Option<Box<dyn Fn(bool)>> =
                on_expanded.map(|cb| Box::new(move |expanded| cb(expanded)) as _);
            (nav_page, expanded_cb)
        } else {
            let header = if independent_window_controls {
                crate::widgets::page_chrome::player_header_bar()
            } else {
                crate::widgets::page_chrome::header_bar()
            };
            header.set_show_back_button(show_back);
            if let Some(on_focus_main) = on_focus_main {
                let btn = crate::widgets::page_chrome::focus_main_button(on_focus_main);
                header.pack_start(&btn);
            }
            let chrome = crate::widgets::page_chrome::player_toolbar(&header, &root);
            let nav_page = adw::NavigationPage::with_tag(&chrome.toolbar, &room.title, "live");
            let chrome_expanded = chrome.expansion_callback();
            let expanded_cb: Box<dyn Fn(bool)> = match on_expanded {
                Some(host_cb) => Box::new(move |expanded| {
                    chrome_expanded(expanded);
                    host_cb(expanded);
                }),
                None => chrome_expanded,
            };
            (nav_page, Some(expanded_cb))
        };
        let layout = VideoLayoutHost::new(VideoLayoutOpen {
            player_page: Rc::clone(&player_page),
            layout_root: tree.root,
            paneds,
            video_path,
            // One live tree; a portrait stream fits within the landscape
            // lock's limits (letterboxes beyond them).
            family: FitFamily::Landscape,
            fit_available,
            autosave,
            persist_fit: persist_settings,
            initial_fit_user_off: None,
            save_ratios: Box::new(
                move |ratios| match store.save_ratios(TreeSlot::Live, ratios) {
                    Ok(true) => tracing::debug!(?ratios, "live ratios saved"),
                    Ok(false) => {}
                    Err(e) => tracing::warn!("saving live ratios failed: {e}"),
                },
            ),
            // No API picture size: the first fit waits for mpv's DAR.
            fallback_dar: Box::new(|| None),
            toast: {
                let toasts = toasts.clone();
                Box::new(move |message| crate::toasts::show(&toasts, message))
            },
            on_expanded: on_expanded_cb,
            on_picture_dar: None,
        });

        let page = Rc::new(Self {
            nav_page,
            player_page,
            layout,
            info_panel,
            chat,
            toasts,
            fail_toast: RefCell::new(None),
            last_state: Cell::new(initial),
            lasting_state: Cell::new(initial),
            client,
            room_id: room.room_id,
            title: RefCell::new(room.title.clone()),
            opened_offline,
            refresh_source: RefCell::new(None),
            audience_task: RefCell::new(None),
            refresh_inflight: RefCell::new(None),
            sc_snapshot: RefCell::new(None),
            on_title_changed: RefCell::new(on_title_changed),
            sidebar_transition: Cell::new(false),
            torn_down: Cell::new(false),
        });

        // No API DAR to arm with: only the toggle goes on; mpv's DAR does
        // the first fit and restream / quality changes refit only on a
        // ≥ 1 % DAR change (no `clear_fit` within one live session). The
        // host ignores this when `fit_available` is false: the toggle
        // stays off and the picture letterboxes.
        page.layout.arm(None);
        page.layout.connect_expansion(window);

        if let Some(panel) = &page.info_panel {
            panel.set_state(initial, opened_offline);
            let weak = Rc::downgrade(&page);
            panel.connect_retry(move || {
                if let Some(page) = weak.upgrade() {
                    page.player_page.live_retry();
                }
            });
        } else {
            page.fallback_state(None, initial);
        }
        {
            // Once per page (the 30 s refresh never rebuilds it); the room
            // id is the long one from `live_room`.
            let toasts = page.toasts.clone();
            page.player_page.add_live_danmaku_sender(
                page.client.clone(),
                page.room_id,
                Rc::new(move |message: &str| crate::toasts::show(&toasts, message)),
            );
        }
        if page.info_panel.is_some()
            && let Some(mut audience) = page.player_page.live_audience()
        {
            let weak = Rc::downgrade(&page);
            let task = glib::spawn_future_local(async move {
                loop {
                    let snapshot = *audience.borrow_and_update();
                    {
                        let Some(page) = weak.upgrade() else { break };
                        if page.torn_down.get() {
                            break;
                        }
                        if let Some(panel) = &page.info_panel {
                            panel.set_audience(snapshot);
                        }
                    }
                    if audience.changed().await.is_err() {
                        break;
                    }
                }
            });
            *page.audience_task.borrow_mut() = Some(task);
        }
        if let Some(chat) = &page.chat {
            let weak = Rc::downgrade(chat);
            let chat_sink: crate::danmaku_layer::LiveChatSink = Rc::new(move |events| {
                if let Some(chat) = weak.upgrade() {
                    chat.push(events);
                }
            });
            let weak = Rc::downgrade(chat);
            let sc_sink: crate::danmaku_layer::LiveScSink = Rc::new(move |events| {
                if let Some(chat) = weak.upgrade() {
                    chat.push_sc(events);
                }
            });
            page.player_page
                .set_live_chat_sink(Some((chat_sink, sc_sink)));
            page.load_sc_snapshot();
        }
        {
            let weak = Rc::downgrade(&page);
            page.player_page.set_on_live_state(Rc::new(move |state| {
                if let Some(page) = weak.upgrade() {
                    page.on_state(state);
                }
            }));
        }
        {
            // Park focus on the player root whenever this page becomes active
            // (initial push or returning from a pushed space page) so playback
            // shortcuts work immediately without clicking the video first.
            let weak = Rc::downgrade(&page);
            page.nav_page.connect_shown(move |_| {
                if let Some(page) = weak.upgrade()
                    && !page.torn_down.get()
                {
                    page.player_page.park_focus();
                }
            });
        }
        {
            // Removed in teardown, so the weak capture is enough.
            let weak = Rc::downgrade(&page);
            let id = glib::timeout_add_local(ROOM_REFRESH, move || {
                match weak.upgrade() {
                    Some(page) => page.refresh_room(),
                    None => return glib::ControlFlow::Break,
                }
                glib::ControlFlow::Continue
            });
            *page.refresh_source.borrow_mut() = Some(id);
        }
        page
    }

    pub fn nav_page(&self) -> &adw::NavigationPage {
        &self.nav_page
    }

    pub fn player_page(&self) -> &Rc<PlayerPage> {
        &self.player_page
    }

    /// Defer video buffer reallocations and anchor the horizontal sibling
    /// width while `PlayerWindow`'s vertical tab bar animates; releasing
    /// synchronizes buffer size once and runs one final grid-snapped refit pass.
    pub fn set_sidebar_transition(&self, active: bool, sidebar_width: i32) {
        if self.torn_down.get() {
            self.sidebar_transition.set(false);
            return;
        }
        self.sidebar_transition.set(active);
        self.player_page.set_video_resize_deferred(active);
        self.layout.set_sidebar_transition(active, sidebar_width);
    }

    pub fn on_sidebar_width_step(&self, sidebar_width: i32) {
        if self.torn_down.get() {
            return;
        }
        self.layout.on_sidebar_width_step(sidebar_width);
    }

    fn on_state(self: &Rc<Self>, state: LiveState) {
        if self.torn_down.get() {
            return;
        }
        let prev = self.last_state.replace(state);
        match &self.info_panel {
            Some(panel) => panel.set_state(state, self.opened_offline),
            None => self.fallback_state(Some(prev), state),
        }
    }

    /// No room panel: state changes become toasts. `prev = None` is the
    /// page's initial state.
    fn fallback_state(self: &Rc<Self>, prev: Option<LiveState>, state: LiveState) {
        if state == LiveState::Failed {
            if prev != Some(LiveState::Failed) {
                self.dismiss_fail_toast();
                let weak = Rc::downgrade(self);
                let toast = crate::toasts::show_persistent_with_button(
                    &self.toasts,
                    &live::header_state_text(state, self.opened_offline),
                    "重试",
                    move || {
                        if let Some(page) = weak.upgrade() {
                            page.player_page.live_retry();
                        }
                    },
                );
                tracing::debug!(state = ?state, "live fallback toast shown (persistent)");
                *self.fail_toast.borrow_mut() = Some(toast);
            }
            self.lasting_state.set(state);
            return;
        }
        self.dismiss_fail_toast();
        let text = match prev {
            Some(_) => {
                let (lasting, text) =
                    fallback_step(self.lasting_state.get(), state, self.opened_offline);
                self.lasting_state.set(lasting);
                text
            }
            // Opened offline / round: say so once.
            None => matches!(state, LiveState::Offline(_))
                .then(|| live::header_state_text(state, self.opened_offline)),
        };
        if let Some(text) = text {
            tracing::debug!(state = ?state, "live fallback toast shown");
            crate::toasts::show(&self.toasts, &text);
        }
    }

    fn dismiss_fail_toast(&self) {
        // Bind first: `dismiss` emits `dismissed` synchronously.
        let toast = self.fail_toast.borrow_mut().take();
        if let Some(toast) = toast {
            toast.dismiss();
        }
    }

    /// Super Chats already on show when the room opened, once (the 30 s
    /// refresh does not reload them). Failures are only logged.
    fn load_sc_snapshot(self: &Rc<Self>) {
        let client = self.client.clone();
        let room_id = self.room_id;
        let handle = runtime::spawn(async move { client.live_super_chats(room_id).await });
        *self.sc_snapshot.borrow_mut() = Some(handle.abort_handle());
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = handle.await;
            let Some(page) = weak.upgrade() else {
                return;
            };
            page.sc_snapshot.borrow_mut().take();
            if page.torn_down.get() {
                return;
            }
            match result {
                Ok(Ok(items)) => {
                    if let Some(chat) = &page.chat {
                        chat.add_snapshot(&items);
                    }
                }
                Ok(Err(e)) => {
                    tracing::debug!(room_id, error = %e, "live super chat snapshot failed")
                }
                Err(e) if e.is_cancelled() => {}
                Err(e) => tracing::debug!(error = %e, "live super chat snapshot join failed"),
            }
        });
    }

    /// Re-read title and online count. Skipped while the page is not on
    /// screen or a refresh is still running.
    fn refresh_room(self: &Rc<Self>) {
        if self.torn_down.get()
            || !self.nav_page.is_mapped()
            || self.refresh_inflight.borrow().is_some()
        {
            return;
        }
        let client = self.client.clone();
        let room = LiveRoomRef {
            room_id: self.room_id,
        };
        let handle = runtime::spawn(async move { client.live_room(&room).await });
        *self.refresh_inflight.borrow_mut() = Some(handle.abort_handle());
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = handle.await;
            let Some(page) = weak.upgrade() else {
                return;
            };
            page.refresh_inflight.borrow_mut().take();
            match result {
                Ok(Ok(room)) => page.apply_room(&room),
                Ok(Err(e)) => tracing::debug!(error = %e, "live room refresh failed"),
                Err(e) if e.is_cancelled() => {}
                Err(e) => tracing::debug!(error = %e, "live room refresh join failed"),
            }
        });
    }

    fn apply_room(&self, room: &LiveRoom) {
        if self.torn_down.get() {
            return;
        }
        // Same text → no setter call (no relayout / redraw).
        if *self.title.borrow() != room.title {
            *self.title.borrow_mut() = room.title.clone();
            self.nav_page.set_title(&room.title);
            self.player_page.live_title(&room.title);
            if let Some(cb) = self.on_title_changed.borrow().clone() {
                cb(&room.title);
            }
        }
        if let Some(panel) = &self.info_panel {
            panel.apply_room(room, now_unix());
        }
    }

    /// Page parts first (timer, refresh request, toast, panels), then the
    /// layout host, then the player page. Idempotent.
    pub fn teardown(&self) {
        if self.torn_down.replace(true) {
            return;
        }
        if self.sidebar_transition.replace(false) {
            self.player_page.set_video_resize_deferred(false);
        }
        if let Some(id) = self.refresh_source.borrow_mut().take() {
            id.remove();
        }
        if let Some(handle) = self.refresh_inflight.borrow_mut().take() {
            handle.abort();
        }
        if let Some(handle) = self.sc_snapshot.borrow_mut().take() {
            handle.abort();
        }
        self.dismiss_fail_toast();
        self.player_page.set_live_chat_sink(None);
        if let Some(task) = self.audience_task.borrow_mut().take() {
            task.abort();
        }
        if let Some(chat) = &self.chat {
            chat.teardown();
        }
        if let Some(info) = &self.info_panel {
            info.teardown();
        }
        *self.on_title_changed.borrow_mut() = None;
        self.layout.teardown();
        self.player_page.teardown();
    }
}

#[cfg(test)]
mod tests {
    use super::{fallback_step, fallback_toast};
    use crate::live::LiveState;
    use bili_api::LiveStatus;

    #[test]
    fn fallback_toasts_only_lasting_changes() {
        let offline = LiveState::Offline(LiveStatus::Offline);
        assert_eq!(
            fallback_toast(LiveState::Playing, offline, false).as_deref(),
            Some("已下播")
        );
        assert_eq!(
            fallback_toast(offline, LiveState::Playing, true).as_deref(),
            Some("直播中")
        );
        assert_eq!(
            fallback_toast(LiveState::Failed, LiveState::Playing, false).as_deref(),
            Some("直播中")
        );
        assert!(fallback_toast(LiveState::Playing, LiveState::WaitingNetwork, false).is_some());
        // Transient states and plain start-up stay quiet.
        for (prev, next) in [
            (LiveState::Loading, LiveState::Playing),
            (LiveState::Buffering, LiveState::Playing),
            (LiveState::Playing, LiveState::Buffering),
            (LiveState::Playing, LiveState::Reconnecting(0)),
            (LiveState::Reconnecting(2), LiveState::Playing),
            (LiveState::Playing, LiveState::Switching(10000)),
            (LiveState::Switching(10000), LiveState::Playing),
            (offline, offline),
        ] {
            assert_eq!(
                fallback_toast(prev, next, false),
                None,
                "{prev:?} → {next:?}"
            );
        }
    }

    /// The driver's real paths: `Playing` is always entered through a
    /// transient state, which must not hide the lasting one before it.
    #[test]
    fn fallback_steps_skip_transient_states() {
        let run = |from: LiveState, path: &[LiveState]| -> Vec<Option<String>> {
            let mut lasting = from;
            path.iter()
                .map(|next| {
                    let (l, text) = fallback_step(lasting, *next, false);
                    lasting = l;
                    text
                })
                .collect()
        };
        let live = Some("直播中".to_owned());
        // Start-up and a plain reconnect stay quiet.
        assert_eq!(
            run(
                LiveState::Loading,
                &[
                    LiveState::Playing,
                    LiveState::Reconnecting(1),
                    LiveState::Buffering,
                    LiveState::Playing,
                ]
            ),
            vec![None, None, None, None]
        );
        // Failed → manual retry → playing; failed again in between is the
        // retry toast's business (no text here).
        assert_eq!(
            run(
                LiveState::Playing,
                &[
                    LiveState::Reconnecting(4),
                    LiveState::Failed,
                    LiveState::Loading,
                    LiveState::Failed,
                    LiveState::Loading,
                    LiveState::Playing,
                ]
            ),
            vec![None, None, None, None, None, live.clone()]
        );
        // Network outage: said once, also when the wait repeats.
        let steps = run(
            LiveState::Playing,
            &[
                LiveState::Reconnecting(1),
                LiveState::WaitingNetwork,
                LiveState::Reconnecting(0),
                LiveState::WaitingNetwork,
                LiveState::Reconnecting(0),
                LiveState::Playing,
            ],
        );
        assert!(steps[1].is_some());
        assert_eq!(steps[2..5], [None, None, None]);
        assert_eq!(steps[5], live);
        // Went offline during a reconnect, then live again after a retry.
        let offline = LiveState::Offline(LiveStatus::Offline);
        let steps = run(
            LiveState::Playing,
            &[
                LiveState::Reconnecting(0),
                offline,
                LiveState::Loading,
                LiveState::Playing,
            ],
        );
        assert_eq!(steps[1].as_deref(), Some("已下播"));
        assert_eq!(steps[3], live);
    }

    /// The on-screen run of 2026-11-21 (no room panel, network pulled
    /// during playback), state for state as the driver logged it.
    #[test]
    fn fallback_network_outage_from_the_log() {
        let path = [
            LiveState::Playing,
            LiveState::Buffering,
            LiveState::Reconnecting(0),
            LiveState::Reconnecting(1),
            LiveState::Reconnecting(2),
            LiveState::Reconnecting(3),
            LiveState::WaitingNetwork,
            LiveState::Reconnecting(0),
            LiveState::Playing,
        ];
        let mut lasting = LiveState::Loading;
        let steps: Vec<Option<String>> = path
            .iter()
            .map(|next| {
                let (l, text) = fallback_step(lasting, *next, false);
                lasting = l;
                text
            })
            .collect();
        assert_eq!(
            steps,
            vec![
                None,
                None,
                None,
                None,
                None,
                None,
                Some("网络已断开，等待恢复".to_owned()),
                None,
                Some("直播中".to_owned()),
            ]
        );
        assert_eq!(lasting, LiveState::Playing);
    }

    #[test]
    #[ignore = "Xvfb only, offline live fixture and temporary XDG_CONFIG_HOME; no keyring or account"]
    fn player_focus_live_page_widget_checks() {
        use super::*;
        use crate::vod::playback::tests::LocalMock;
        use gtk4::gdk;
        use std::time::Instant;

        if crate::pages::settings::tests::isolate_widget_test(
            "pages::live::tests::player_focus_live_page_widget_checks",
        ) {
            return;
        }
        gtk4::init().expect("Xvfb display");
        adw::init().expect("adw");
        crate::pin_c_numeric_locale();
        let profile = crate::config::config_dir();
        let dm_settings = crate::danmaku_settings::settings_path();
        std::fs::create_dir_all(dm_settings.parent().expect("settings dir")).expect("temp dir");
        std::fs::write(&dm_settings, r#"{"enabled":false}"#).expect("disable danmaku");

        let server = LocalMock::new(vec![]);
        let client = server.client();
        let session = LiveSession::test_offline(client.clone());
        let player = player::Player::new(&player::PlayerOptions {
            hwdec: "no".into(),
            extra: vec![
                ("vo".into(), "null".into()),
                ("ao".into(), "null".into()),
                ("config".into(), "no".into()),
                ("load-scripts".into(), "no".into()),
            ],
            ..Default::default()
        })
        .expect("headless player");
        let player_weak = Arc::downgrade(&player);

        let window = adw::ApplicationWindow::builder()
            .default_width(1280)
            .default_height(720)
            .build();
        crate::app_window::reset_stale_focus_chain(window.upcast_ref());
        let toasts = adw::ToastOverlay::new();
        let nav = adw::NavigationView::new();
        nav.set_animate_transitions(false);

        let search_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let search_entry = crate::widgets::search_entry::new("搜索关键词，回车");
        search_box.append(&search_entry);
        let root_page = adw::NavigationPage::with_tag(&search_box, "Search", "search");
        nav.add(&root_page);
        toasts.set_child(Some(&nav));
        window.set_content(Some(&toasts));
        window.present();

        let pump = |until: &dyn Fn() -> bool| {
            let context = glib::MainContext::default();
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                while context.pending() {
                    context.iteration(false);
                }
                if until() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(until(), "bounded live focus probe");
        };
        let settle = |ms: u64| {
            let context = glib::MainContext::default();
            let until = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < until {
                while context.pending() {
                    context.iteration(false);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        pump(&|| search_entry.is_mapped());
        assert!(search_entry.grab_focus());

        let config = crate::layout_config::LayoutConfig::default();
        let store = Rc::new(LayoutStore::new(profile.join("live-focus.json"), config));
        let page = LivePage::new(LiveOpen {
            player: Arc::clone(&player),
            session,
            args: Args {
                hwdec: "no".into(),
                video_path: crate::VideoPath::GlArea,
                looping: false,
                uri: None,
                dm_file: None,
            },
            stats: Arc::new(Stats::default()),
            show_back: true,
            on_back: Some(Box::new(|| {})),
            persist_settings: true,
            independent_window_controls: false,
            external_header: false,
            on_expanded: None,
            on_focus_main: None,
            window: window.clone(),
            toasts: toasts.clone(),
            cache: CoverCache::new(client),
            open_space: None,
            store,
            autosave: false,
            on_title_changed: None,
        });

        // Push LivePage from focused SearchEntry -> focus parks on PlayerPage::overlay.
        nav.push(page.nav_page());
        page.player_page().park_focus();
        let player_root = page.player_page().widget().clone();
        pump(&|| player_root.is_mapped() && player_root.width() > 0);
        settle(80);
        assert_eq!(
            gtk4::prelude::GtkWindowExt::focus(&window),
            Some(player_root.clone()),
            "pushing LivePage must park focus on PlayerPage::overlay"
        );
        assert_eq!(
            page.player_page()
                .on_key(gdk::Key::f, gdk::ModifierType::empty()),
            glib::Propagation::Stop
        );
        if window.is_fullscreen() {
            window.unfullscreen();
            settle(40);
        }

        // Return from an overlay page -> connect_shown restores focus to PlayerPage::overlay.
        let overlay_btn = gtk4::Button::with_label("Space Follow");
        let overlay_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        overlay_box.append(&overlay_btn);
        let overlay_page = adw::NavigationPage::with_tag(&overlay_box, "Space", "space");
        nav.push(&overlay_page);
        pump(&|| overlay_btn.is_mapped());
        assert!(overlay_btn.grab_focus());
        nav.pop();
        pump(&|| nav.visible_page().as_ref() == Some(page.nav_page()) && player_root.is_mapped());
        settle(80);
        assert_eq!(
            gtk4::prelude::GtkWindowExt::focus(&window),
            Some(player_root.clone()),
            "returning from overlay page to LivePage must park focus on PlayerPage::overlay"
        );

        let page_weak = Rc::downgrade(&page);
        let player_page_weak = Rc::downgrade(page.player_page());
        drop(player_root);
        nav.pop();
        page.teardown();
        assert!(
            page.audience_task.borrow().is_none(),
            "teardown detaches the audience subscription"
        );
        drop(page);
        drop(player);
        pump(&|| {
            page_weak.upgrade().is_none()
                && player_page_weak.upgrade().is_none()
                && player_weak.upgrade().is_none()
        });
        assert!(page_weak.upgrade().is_none(), "LivePage leaked");
        assert!(player_page_weak.upgrade().is_none(), "PlayerPage leaked");
        assert!(player_weak.upgrade().is_none(), "Player Arc leaked");
        window.destroy();
    }
}
