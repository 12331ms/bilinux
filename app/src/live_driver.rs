//! Main-thread driver for a live stream on a `PlayerPage`: loads the
//! selected stream, follows stream ends (next CDN candidate, then bounded
//! re-fetch with backoff), quality switches, and manual retry.
//!
//! A stalled cache (`paused-for-cache`) shows as buffering; if it lasts
//! [`STALL_TIMEOUT`] the stream counts as broken (a black-holed connection
//! never ends the file by itself). The watchdog is a one-shot glib timeout
//! that only decides state, never draws. A loaded stream that does not
//! reach `FileLoaded` within [`LOAD_TIMEOUT`] counts as broken the same way,
//! and a re-fetch is bounded by [`FETCH_TIMEOUT`].
//!
//! `gio::NetworkMonitor` (event-driven, no polling): a retry that is due
//! while the system has no network waits in [`LiveState::WaitingNetwork`]
//! without spending budget; the network coming back re-fetches at once.
//!
//! Network work runs on the tokio runtime; results come back to the main
//! thread and are dropped when a newer fetch started (generation) or the
//! page is gone (`alive`, weak reference). Nothing here drives frames.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bili_api::LivePlay;
use gtk4::{gio, glib, prelude::*};
use player::Player;

use crate::controls::Controls;
use crate::live::{
    Applied, FETCH_TIMEOUT, LOAD_TIMEOUT, LiveRetry, LiveSession, LiveState, NetworkAction,
    STALL_TIMEOUT, StallExpiry, file_loaded_transition, network_change, stall_expiry,
    stall_transition,
};
use crate::quality_menu::{MenuOption, QualityMenu};
use crate::runtime;

type StateListener = Rc<dyn Fn(LiveState)>;

#[derive(Debug, Clone, Copy)]
enum Fetch {
    /// After a stream break (backoff delay applies).
    Reconnect,
    /// Manual retry.
    Retry,
    /// User-selected quality `qn`.
    Switch { qn: u32 },
}

pub struct LiveDriver {
    player: Arc<Player>,
    session: RefCell<LiveSession>,
    controls: Rc<Controls>,
    menu: RefCell<Option<Rc<QualityMenu>>>,
    state: Cell<LiveState>,
    /// The current entry is playing (its `FileLoaded` came, no `EndFile`
    /// yet). Decides whether a failed switch can keep the old stream.
    playing: Cell<bool>,
    /// `max_qn` the loaded stream was fetched with; restored when a switch
    /// fails and the old stream keeps playing.
    loaded_max_qn: Cell<Option<u32>>,
    on_state: RefCell<Option<StateListener>>,
    /// Last `paused-for-cache` value reported by mpv.
    stalled: Cell<bool>,
    /// Stall watchdog (one-shot); removed on every cancel path.
    stall_timer: RefCell<Option<glib::SourceId>>,
    /// Load watchdog (one-shot, [`LOAD_TIMEOUT`]) for the current entry.
    load_timer: RefCell<Option<glib::SourceId>>,
    network: gio::NetworkMonitor,
    /// Availability last seen (signal or retry check): `network-changed`
    /// only acts on a transition, see [`network_change`].
    network_available: Cell<bool>,
    /// `network-changed` handler; disconnected in teardown.
    network_handler: RefCell<Option<glib::SignalHandlerId>>,
    /// The fetch task in flight; aborted when superseded or on teardown.
    inflight: RefCell<Option<tokio::task::AbortHandle>>,
    alive: Cell<bool>,
}

impl LiveDriver {
    pub fn new(player: Arc<Player>, session: LiveSession, controls: Rc<Controls>) -> Rc<Self> {
        let state = session.initial_state();
        let network = gio::NetworkMonitor::default();
        let network_available = network.is_network_available();
        let this = Rc::new(Self {
            player,
            session: RefCell::new(session),
            controls,
            menu: RefCell::new(None),
            state: Cell::new(state),
            playing: Cell::new(false),
            loaded_max_qn: Cell::new(None),
            on_state: RefCell::new(None),
            stalled: Cell::new(false),
            stall_timer: RefCell::new(None),
            load_timer: RefCell::new(None),
            network,
            network_available: Cell::new(network_available),
            network_handler: RefCell::new(None),
            inflight: RefCell::new(None),
            alive: Cell::new(true),
        });
        let (options, selected) = {
            let s = this.session.borrow();
            (s.quality_options(), s.qn())
        };
        // The menu lives in the control bar (part of the page tree): its
        // callback must not keep the driver alive.
        let weak = Rc::downgrade(&this);
        let on_select: Rc<dyn Fn(u32)> = Rc::new(move |qn| {
            if let Some(this) = weak.upgrade() {
                this.select_quality(qn);
            }
        });
        let options = options
            .into_iter()
            .map(|(id, label)| MenuOption::enabled(id, label))
            .collect();
        let menu = this.controls.add_quality_menu(options, selected, on_select);
        *this.menu.borrow_mut() = Some(menu);
        // The monitor is process-wide: capture weakly, disconnect in
        // teardown.
        let weak = Rc::downgrade(&this);
        let id = this.network.connect_network_changed(move |_, available| {
            if let Some(this) = weak.upgrade() {
                this.on_network_changed(available);
            }
        });
        *this.network_handler.borrow_mut() = Some(id);
        this
    }

    pub fn set_on_state(&self, f: StateListener) {
        *self.on_state.borrow_mut() = Some(f);
    }

    /// Load the current stream (from the video widget's `connect_realize`).
    /// Nothing to load while the room is offline.
    pub fn start(self: &Rc<Self>) {
        if !self.alive.get() {
            return;
        }
        self.load();
    }

    /// `EndFile` (EOF / error / other) of `playlist_entry_id`.
    pub fn on_end_file(self: &Rc<Self>, playlist_entry_id: i64) {
        if !self.alive.get() || !self.session.borrow().is_current_entry(playlist_entry_id) {
            return;
        }
        self.cancel_stall_timer();
        self.cancel_load_timer();
        self.playing.set(false);
        // A switch / re-fetch in flight loads a new stream anyway (a failed
        // switch sees `playing == false` and reconnects). While waiting for
        // the network, the network coming back restarts.
        if self.inflight.borrow().is_some() || self.state.get() == LiveState::WaitingNetwork {
            return;
        }
        if self.wait_if_offline() {
            return;
        }
        let retry = self.session.borrow_mut().on_stream_end(Instant::now());
        tracing::info!(?retry, "live stream ended");
        self.follow(retry);
    }

    /// Identified readiness for an alive driver whose state still accepts it.
    pub fn loaded_is_current(&self, event_entry: Option<i64>) -> bool {
        self.alive.get()
            && file_loaded_transition(
                self.state.get(),
                self.stalled.get(),
                self.session.borrow().loaded_is_current(event_entry),
                self.inflight.borrow().is_some(),
            )
            .is_some()
    }

    pub fn on_file_loaded(self: &Rc<Self>, current: bool) {
        if !self.alive.get() {
            return;
        }
        let state = file_loaded_transition(
            self.state.get(),
            self.stalled.get(),
            current,
            self.inflight.borrow().is_some(),
        );
        let Some(state) = state else {
            return;
        };
        self.cancel_stall_timer();
        self.cancel_load_timer();
        self.playing.set(true);
        self.session.borrow_mut().mark_playing(Instant::now());
        // A switch still in flight keeps its label until its stream loads.
        if matches!(state, LiveState::Switching(_)) {
            return;
        }
        self.set_state(state);
        // Loading/reconnecting may have cached CacheStall(true) before
        // this FileLoaded. The load watchdog is now gone, so the stall
        // watchdog must take over even without another cache event.
        if state == LiveState::Buffering {
            self.arm_stall_timer();
        }
    }

    /// Manual retry (final failure or offline): fresh budget, re-fetch now.
    pub fn retry(self: &Rc<Self>) {
        if !self.alive.get() {
            return;
        }
        self.cancel_stall_timer();
        self.session.borrow_mut().reset_retries();
        self.set_state(LiveState::Loading);
        self.fetch(Duration::ZERO, Fetch::Retry);
    }

    /// mpv entered (`true`) or left (`false`) `paused-for-cache`. Only the
    /// playing entry can stall (the event carries no entry id; during
    /// loading / switching / reconnecting the state is not `Playing`).
    pub fn on_cache_stall(self: &Rc<Self>, stalled: bool) {
        if !self.alive.get() {
            return;
        }
        self.stalled.set(stalled);
        tracing::debug!(stalled, state = ?self.state.get(), "live cache stall");
        self.apply_stall();
    }

    /// Enter / leave buffering for the current stall value. The guard on
    /// `playing` keeps a stall of a replaced entry from reaching the state.
    fn apply_stall(self: &Rc<Self>) {
        let stalled = self.stalled.get() && self.playing.get();
        match stall_transition(self.state.get(), stalled) {
            Some(LiveState::Buffering) => {
                self.set_state(LiveState::Buffering);
                self.arm_stall_timer();
            }
            Some(state) => {
                self.cancel_stall_timer();
                self.set_state(state);
            }
            None => {}
        }
    }

    fn arm_stall_timer(self: &Rc<Self>) {
        self.cancel_stall_timer();
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(STALL_TIMEOUT, move || {
            if let Some(this) = weak.upgrade() {
                // The source is gone once this runs: forget, don't remove.
                this.stall_timer.borrow_mut().take();
                this.on_stall_timeout();
            }
        });
        *self.stall_timer.borrow_mut() = Some(id);
    }

    fn cancel_stall_timer(&self) {
        let id = self.stall_timer.borrow_mut().take();
        if let Some(id) = id {
            id.remove();
        }
    }

    fn on_stall_timeout(self: &Rc<Self>) {
        if !self.alive.get() {
            return;
        }
        match stall_expiry(self.state.get(), self.controls.is_paused()) {
            StallExpiry::Ignore => {}
            StallExpiry::Rearm => {
                tracing::debug!("live stall watchdog: paused by user, re-armed");
                self.arm_stall_timer();
            }
            StallExpiry::Break => {
                tracing::info!(timeout_s = STALL_TIMEOUT.as_secs(), "live stream stalled");
                self.break_stream();
            }
        }
    }

    /// The current entry hangs (stall or load watchdog): same path as a
    /// stream end, but mpv still holds the connection.
    fn break_stream(self: &Rc<Self>) {
        self.playing.set(false);
        if self.wait_if_offline() {
            return;
        }
        let retry = self.session.borrow_mut().on_stream_end(Instant::now());
        tracing::info!(?retry, "live stream broken");
        // Like a real stream end, nothing keeps playing: a later recovery
        // of the hung connection must not play under a reconnecting /
        // failed state. `NextUrl` replaces it anyway.
        if retry != LiveRetry::NextUrl {
            self.stop();
        }
        self.follow(retry);
    }

    fn arm_load_timer(self: &Rc<Self>) {
        self.cancel_load_timer();
        let weak = Rc::downgrade(self);
        let id = glib::timeout_add_local_once(LOAD_TIMEOUT, move || {
            if let Some(this) = weak.upgrade() {
                // The source is gone once this runs: forget, don't remove.
                this.load_timer.borrow_mut().take();
                this.on_load_timeout();
            }
        });
        *self.load_timer.borrow_mut() = Some(id);
    }

    fn cancel_load_timer(&self) {
        let id = self.load_timer.borrow_mut().take();
        if let Some(id) = id {
            id.remove();
        }
    }

    /// The current entry did not reach `FileLoaded` in time (every path
    /// that loads, ends or replaces it cancels the timer).
    fn on_load_timeout(self: &Rc<Self>) {
        if !self.alive.get() || self.playing.get() {
            return;
        }
        tracing::info!(
            timeout_s = LOAD_TIMEOUT.as_secs(),
            "live stream load timed out"
        );
        self.break_stream();
    }

    fn on_network_changed(self: &Rc<Self>, available: bool) {
        if !self.alive.get() {
            return;
        }
        let state = self.state.get();
        let was_available = self.network_available.replace(available);
        let action = network_change(state, was_available, available);
        // The signal repeats on every route change: only log what acts.
        if action.is_some() || was_available != available {
            tracing::info!(
                network_available = available,
                ?state,
                ?action,
                "live network changed"
            );
        }
        match action {
            Some(NetworkAction::Wait) => self.wait_network(),
            Some(NetworkAction::Refetch) => {
                self.session.borrow_mut().reset_retries();
                self.set_state(LiveState::Reconnecting(0));
                self.fetch(Duration::ZERO, Fetch::Reconnect);
            }
            None => {}
        }
    }

    /// A retry is due: if the system has no network, wait for it instead
    /// (no budget spent). Returns whether it waits.
    fn wait_if_offline(&self) -> bool {
        if self.network.is_network_available() {
            return false;
        }
        // Seen offline: the next "available" is a transition.
        self.network_available.set(false);
        self.wait_network();
        true
    }

    /// Stop everything in flight (fetch, load, watchdogs) and wait for
    /// `network-changed`.
    fn wait_network(&self) {
        self.cancel_stall_timer();
        self.cancel_load_timer();
        let inflight = self.inflight.borrow_mut().take();
        if let Some(handle) = inflight {
            handle.abort();
        }
        // A result that raced the abort is stale.
        self.session.borrow_mut().cancel_fetch();
        self.playing.set(false);
        self.stop();
        self.set_state(LiveState::WaitingNetwork);
    }

    /// `stop` the current entry (its `EndFile` is `Stop`: ignored).
    fn stop(&self) {
        if let Err(e) = self.player.command("stop", &[]) {
            tracing::debug!(error = %e, "stop");
        }
    }

    fn select_quality(self: &Rc<Self>, qn: u32) {
        if !self.alive.get() {
            return;
        }
        self.cancel_stall_timer();
        self.session.borrow_mut().reset_retries();
        self.set_state(LiveState::Switching(qn));
        self.fetch(Duration::ZERO, Fetch::Switch { qn });
    }

    fn follow(self: &Rc<Self>, retry: LiveRetry) {
        match retry {
            LiveRetry::NextUrl => {
                self.set_state(LiveState::Reconnecting(0));
                self.load();
            }
            LiveRetry::Refresh { delay, attempt } => {
                self.set_state(LiveState::Reconnecting(attempt));
                self.fetch(delay, Fetch::Reconnect);
            }
            LiveRetry::GiveUp => {
                tracing::warn!("live reconnect budget used up");
                self.set_state(LiveState::Failed);
            }
        }
    }

    fn load(self: &Rc<Self>) {
        let src = self.session.borrow().stream_source();
        let Some(src) = src else {
            return;
        };
        self.cancel_stall_timer();
        self.cancel_load_timer();
        self.playing.set(false);
        match self.player.load_stream(&src) {
            Ok(id) => {
                self.session.borrow_mut().note_load(id);
                self.arm_load_timer();
            }
            Err(e) => {
                tracing::warn!(error = %e, "cannot load live stream");
                self.set_state(LiveState::Failed);
            }
        }
    }

    fn fetch(self: &Rc<Self>, delay: Duration, kind: Fetch) {
        let (client, room_id, max_qn, generation) = {
            let mut s = self.session.borrow_mut();
            let generation = match kind {
                Fetch::Switch { qn } => s.begin_switch(qn),
                Fetch::Reconnect | Fetch::Retry => s.begin_fetch(),
            };
            (s.client(), s.room().room_id, s.max_qn(), generation)
        };
        // A new fetch supersedes a pending load (it replaces the entry).
        self.cancel_load_timer();
        let previous = self.inflight.borrow_mut().take();
        if let Some(previous) = previous {
            previous.abort();
        }
        let handle = runtime::spawn(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            // The backoff delay is not part of the bound.
            tokio::time::timeout(FETCH_TIMEOUT, client.live_stream(room_id, max_qn)).await
        });
        *self.inflight.borrow_mut() = Some(handle.abort_handle());
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = handle.await;
            if let Some(this) = this.upgrade() {
                this.on_fetched(generation, kind, result);
            }
        });
    }

    fn on_fetched(
        self: &Rc<Self>,
        generation: u64,
        kind: Fetch,
        result: Result<
            Result<bili_api::Result<LivePlay>, tokio::time::error::Elapsed>,
            tokio::task::JoinError,
        >,
    ) {
        if !self.alive.get() || !self.session.borrow().is_current(generation) {
            tracing::debug!("stale live fetch dropped");
            return;
        }
        self.inflight.borrow_mut().take();
        let play = match result {
            Ok(Ok(Ok(play))) => play,
            Ok(Ok(Err(e))) => {
                tracing::warn!(error = %e, "live stream fetch failed");
                self.fetch_failed(kind);
                return;
            }
            Ok(Err(_)) => {
                tracing::warn!(
                    timeout_s = FETCH_TIMEOUT.as_secs(),
                    "live stream fetch timed out"
                );
                self.fetch_failed(kind);
                return;
            }
            Err(e) if e.is_cancelled() => return,
            Err(e) => {
                tracing::warn!(error = %e, "live stream fetch join failed");
                self.fetch_failed(kind);
                return;
            }
        };
        let applied = self
            .session
            .borrow_mut()
            .apply(generation, play, Instant::now());
        match applied {
            Applied::Stale => {}
            Applied::Load => {
                self.loaded_max_qn.set(self.session.borrow().max_qn());
                self.sync_menu();
                {
                    let s = self.session.borrow();
                    tracing::info!(qn = ?s.qn(), max_qn = ?s.max_qn(), ?kind, "live stream refetched");
                }
                // State stays Switching / Reconnecting / Loading until the
                // new file's `FileLoaded`.
                self.load();
            }
            Applied::Offline(status) => {
                tracing::info!(?status, "live room no longer live");
                self.sync_menu();
                self.stop();
                self.playing.set(false);
                self.set_state(LiveState::Offline(status));
            }
        }
    }

    fn fetch_failed(self: &Rc<Self>, kind: Fetch) {
        match kind {
            // The old stream still plays: keep it and the old selection.
            Fetch::Switch { .. } if self.playing.get() => {
                self.session
                    .borrow_mut()
                    .restore_max_qn(self.loaded_max_qn.get());
                self.sync_menu();
                self.set_state(LiveState::Playing);
                // The old stream may have stalled while the switch ran.
                self.apply_stall();
            }
            _ => {
                if self.wait_if_offline() {
                    return;
                }
                let retry = self.session.borrow_mut().on_fetch_failed();
                self.follow(retry);
            }
        }
    }

    fn sync_menu(&self) {
        let (options, selected) = {
            let s = self.session.borrow();
            (s.quality_options(), s.qn())
        };
        let menu = self.menu.borrow().clone();
        if let Some(menu) = menu {
            menu.set_options(
                options
                    .into_iter()
                    .map(|(id, label)| MenuOption::enabled(id, label))
                    .collect(),
                selected,
            );
        }
    }

    fn set_state(&self, state: LiveState) {
        self.state.set(state);
        let text = self.session.borrow().status_text(state);
        tracing::info!(?state, "live state");
        self.controls.set_quality(text);
        // Bind before calling: the listener may call back into the page.
        let listener = self.on_state.borrow().clone();
        if let Some(listener) = listener {
            listener(state);
        }
    }

    pub fn teardown(&self) {
        self.alive.set(false);
        self.cancel_stall_timer();
        self.cancel_load_timer();
        let handler = self.network_handler.borrow_mut().take();
        if let Some(id) = handler {
            self.network.disconnect(id);
        }
        let inflight = self.inflight.borrow_mut().take();
        if let Some(handle) = inflight {
            handle.abort();
        }
        *self.on_state.borrow_mut() = None;
        *self.menu.borrow_mut() = None;
    }
}
