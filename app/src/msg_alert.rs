//! Shared unread checks for the rail, message tabs and desktop notifications.
//! Foreground checks are throttled. Only a logged-in session with desktop
//! notifications enabled has a background timeout, even without a main window.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use bili_api::{Client, MsgCounts};
use gtk4::{gio, glib, prelude::*};
use libadwaita as adw;

use crate::app_window::AppWindow;
use crate::dyn_alert::BADGE_INTERVAL;
use crate::layout_config::NavId;
use crate::msg_model::{MsgTab, MsgUnread};
use crate::runtime;
use crate::widgets::rail::Rail;

const NOTIFICATION_ID: &str = "bilinux-messages";
const POLL_INTERVAL: Duration = Duration::from_secs(180);

/// Raw counts, independent of local seen flags. A failed endpoint leaves
/// its own baseline untouched, including on the very first check.
#[derive(Default)]
struct Baseline([Option<u32>; 5]);

#[derive(Debug, PartialEq)]
struct Arrival {
    target: MsgTab,
    body: String,
}

impl Baseline {
    fn observe(
        &mut self,
        msg: Option<MsgCounts>,
        whisper: Option<u32>,
        focused: Option<MsgTab>,
    ) -> Option<Arrival> {
        let mut target = None;
        let mut parts = Vec::new();
        for tab in MsgTab::ALL {
            let (count, label) = match tab {
                MsgTab::Reply => (msg.map(|m| m.reply), "条新回复"),
                MsgTab::At => (msg.map(|m| m.at), "条新提及"),
                MsgTab::Like => (msg.map(|m| m.like), "个新赞"),
                MsgTab::SysMsg => (msg.map(|m| m.sys_msg), "条新系统通知"),
                MsgTab::Whisper => (whisper, "条新私信"),
            };
            let Some(count) = count else { continue };
            let Some(previous) = self.0[tab.index()].replace(count) else {
                continue;
            };
            if count > previous && Some(tab) != focused {
                target.get_or_insert(tab);
                parts.push(format!("{} {label}", count - previous));
            }
        }
        target.map(|target| Arrival {
            target,
            body: parts.join("、"),
        })
    }
}

type Listener = Rc<dyn Fn(&MsgUnread)>;

/// Run once after the frame presenting a tab or a conversation. The caller
/// rechecks visibility and identity because navigation can change mid-frame.
/// Observing an already scheduled paint never starts a frame loop.
pub(crate) fn after_message_paint(
    widget: &impl gtk4::prelude::IsA<gtk4::Widget>,
    f: impl Fn() + 'static,
) {
    let Some(clock) = widget.frame_clock() else {
        return;
    };
    let handler = Rc::new(Cell::new(None));
    let once = handler.clone();
    handler.set(Some(clock.connect_after_paint(move |clock| {
        if let Some(id) = once.take() {
            clock.disconnect(id);
            f();
        }
    })));
}

/// What asks for an unread check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckTrigger {
    /// Became logged in (start-up, login, account switch).
    Login,
    /// The window became active.
    WindowActive,
    /// The rail badge or desktop notifications were turned on.
    SwitchOn,
    /// 消息 became visible on the rail again.
    NavShown,
    /// Entered the messages destination.
    EnterDestination,
    /// The notification timeout expired.
    Periodic,
}

/// Whether an unread check may be sent now: logged in, never checked or
/// last checked at least the trigger interval ago, and — for login and
/// window activation — 消息 visible on the rail. The badge setting is not
/// an input: it only hides the rail badge (see [`rail_count`]).
pub fn should_check(
    trigger: CheckTrigger,
    logged_in: bool,
    nav_visible: bool,
    last: Option<Instant>,
    now: Instant,
) -> bool {
    let needs_rail = matches!(trigger, CheckTrigger::Login | CheckTrigger::WindowActive);
    let interval = if trigger == CheckTrigger::Periodic {
        POLL_INTERVAL
    } else {
        BADGE_INTERVAL
    };
    logged_in
        && (nav_visible || !needs_rail)
        && last.is_none_or(|t| now.saturating_duration_since(t) >= interval)
}

/// The count pushed to the rail badge: the unread total, or 0 (hidden)
/// while the setting is off.
pub fn rail_count(enabled: bool, total: u32) -> u32 {
    if enabled { total } else { 0 }
}

/// Rail "消息" badge plus the per-tab counts the messages page shows.
/// Owned by the coordinator. Closing the main window only detaches its UI.
pub struct MsgBadge {
    client: Client,
    app: glib::WeakRef<adw::Application>,
    window: RefCell<Weak<AppWindow>>,
    rail: glib::WeakRef<Rail>,
    desktop_notify: Cell<bool>,
    baseline: RefCell<Baseline>,
    poll: RefCell<Option<glib::SourceId>>,
    in_flight: RefCell<Option<tokio::task::AbortHandle>>,
    enabled: Cell<bool>,
    logged_in: Cell<bool>,
    /// 消息 is on the rail (not hidden in the layout).
    nav_visible: Cell<bool>,
    on_messages: Cell<bool>,
    /// The tab already marked seen (only while on the destination).
    visible_tab: Cell<Option<MsgTab>>,
    unread: Cell<MsgUnread>,
    last_check: Cell<Option<Instant>>,
    /// Invalidates in-flight checks (logout, guest).
    generation: Cell<u64>,
    /// Last total pushed to the rail.
    shown: Cell<u32>,
    listeners: RefCell<Vec<Listener>>,
}

impl MsgBadge {
    pub fn new(client: Client, enabled: bool) -> Rc<Self> {
        Rc::new(Self {
            client,
            app: glib::WeakRef::new(),
            window: RefCell::default(),
            rail: glib::WeakRef::new(),
            desktop_notify: Cell::new(false),
            baseline: RefCell::default(),
            poll: RefCell::default(),
            in_flight: RefCell::default(),
            enabled: Cell::new(enabled),
            logged_in: Cell::new(false),
            nav_visible: Cell::new(false),
            on_messages: Cell::new(false),
            visible_tab: Cell::new(None),
            unread: Cell::new(MsgUnread::default()),
            last_check: Cell::new(None),
            generation: Cell::new(0),
            shown: Cell::new(0),
            listeners: RefCell::new(Vec::new()),
        })
    }

    pub fn bind_application(&self, app: &adw::Application, notify: bool) {
        self.app.set(Some(app));
        self.desktop_notify.set(notify);
    }

    pub fn attach_window(self: &Rc<Self>, window: &Rc<AppWindow>, rail: &Rail, visible: bool) {
        self.window.replace(Rc::downgrade(window));
        self.rail.set(Some(rail));
        self.shown.set(0);
        self.push_rail();
        self.set_nav_visible(visible);
    }

    pub fn detach_window(self: &Rc<Self>) {
        self.set_on_messages(false);
        self.window.take();
        self.rail.set(None);
        self.listeners.borrow_mut().clear();
    }

    pub fn set_logged_in(self: &Rc<Self>, logged_in: bool) {
        self.logged_in.set(logged_in);
        self.cancel_check();
        self.baseline.take();
        self.withdraw();
        let mut unread = self.unread.get();
        unread.clear();
        self.update(unread);
        if logged_in {
            self.maybe_check(CheckTrigger::Login);
        }
    }

    pub fn set_desktop_notify(self: &Rc<Self>, enabled: bool) {
        if self.desktop_notify.replace(enabled) == enabled {
            return;
        }
        self.baseline.take();
        if enabled {
            self.cancel_check();
            self.maybe_check(CheckTrigger::SwitchOn);
        } else {
            self.stop_poll();
            self.withdraw();
        }
    }

    pub fn shutdown(&self) {
        self.cancel_check();
        self.withdraw();
    }

    fn stop_poll(&self) {
        if let Some(id) = self.poll.take() {
            id.remove();
        }
    }

    // Restart the delay after foreground checks so a nearby timeout never
    // repeats the request. The source does not keep the coordinator alive.
    fn schedule_poll(self: &Rc<Self>) {
        self.stop_poll();
        if !self.desktop_notify.get() || !self.logged_in.get() {
            return;
        }
        let weak = Rc::downgrade(self);
        self.poll.replace(Some(glib::timeout_add_local_once(
            POLL_INTERVAL,
            move || {
                if let Some(this) = weak.upgrade() {
                    this.poll.take();
                    this.maybe_check(CheckTrigger::Periodic);
                    // An unusually slow request can still be in flight.
                    if this.poll.borrow().is_none() {
                        this.schedule_poll();
                    }
                }
            },
        )));
    }

    fn withdraw(&self) {
        if let Some(app) = self.app.upgrade()
            && app.is_registered()
        {
            app.withdraw_notification(NOTIFICATION_ID);
        }
    }

    /// The settings switch: only shows / hides the rail badge. Turning it
    /// on shows the current counts and checks at once.
    pub fn set_enabled(self: &Rc<Self>, enabled: bool) {
        if self.enabled.replace(enabled) == enabled {
            return;
        }
        self.push_rail();
        if enabled && self.in_flight.borrow().is_none() {
            self.last_check.set(None);
            self.maybe_check(CheckTrigger::SwitchOn);
        }
    }

    /// Whether 消息 is on the rail (layout `nav` visibility). Becoming
    /// visible again checks when the throttle allows (a login while hidden
    /// left `last` unset, so that one checks at once).
    pub fn set_nav_visible(self: &Rc<Self>, visible: bool) {
        if self.nav_visible.replace(visible) == visible {
            return;
        }
        if visible {
            self.maybe_check(CheckTrigger::NavShown);
        }
    }

    /// The window became active: check when the throttle allows.
    pub fn window_activated(self: &Rc<Self>) {
        self.maybe_check(CheckTrigger::WindowActive);
    }

    /// The shell switched destination. Entering 消息 checks when the last
    /// check is at least `BADGE_INTERVAL` old; leaving forgets the tab.
    pub fn set_on_messages(self: &Rc<Self>, on: bool) {
        if self.on_messages.replace(on) == on {
            return;
        }
        if on {
            self.maybe_check(CheckTrigger::EnterDestination);
        } else {
            self.leave_tab();
        }
    }

    /// A check arriving between tabs must not hide new counts for the old tab.
    pub fn leave_tab(&self) {
        self.visible_tab.set(None);
    }

    /// Snapshot the unread count before locally marking this tab as seen.
    /// For [`MsgTab::Whisper`], `mark_seen` is a no-op so `whisper_chat` stays
    /// intact until individual sessions are acknowledged.
    pub fn enter_tab(&self, tab: MsgTab) -> u32 {
        self.visible_tab.set(Some(tab));
        let mut unread = self.unread.get();
        let snapshot = unread.count(tab);
        unread.mark_seen(tab);
        self.update(unread);
        snapshot
    }

    /// Deduct a single acknowledged whisper session's normal chat `unread_count`
    /// (never `biz_msg_unread_count`) after `whisper_ack` succeeds.
    pub fn consume_whisper_unread(&self, delta: u32) {
        if delta == 0 {
            return;
        }
        let mut unread = self.unread.get();
        unread.consume_whisper(delta);
        self.update(unread);
    }

    pub fn restore_whisper_unread(&self, delta: u32) {
        if delta == 0 {
            return;
        }
        let mut unread = self.unread.get();
        unread.apply_whisper(unread.count(MsgTab::Whisper).saturating_add(delta));
        self.update(unread);
    }

    /// Current per-tab counts (`count`, `total`, `default_tab`).
    pub fn unread(&self) -> MsgUnread {
        self.unread.get()
    }

    /// Call `f` whenever the counts change. Capture the page weakly.
    pub fn connect_changed(&self, f: Rc<dyn Fn(&MsgUnread)>) {
        self.listeners.borrow_mut().push(f);
    }

    fn cancel_check(&self) {
        self.stop_poll();
        self.generation.set(self.generation.get().wrapping_add(1));
        self.last_check.set(None);
        if let Some(request) = self.in_flight.take() {
            request.abort();
        }
    }

    fn update(&self, unread: MsgUnread) {
        let previous = self.unread.replace(unread);
        if previous == unread {
            return;
        }
        // An inactive window may still locally mask the notified tab.
        // Its raw count can drop to zero while both shown totals are zero.
        if unread.total() == 0 && self.desktop_notify.get() && self.logged_in.get() {
            self.withdraw();
        }
        self.push_rail();
        // Clone out: a listener may connect another one.
        let listeners: Vec<Listener> = self.listeners.borrow().clone();
        for f in listeners {
            f(&unread);
        }
    }

    /// Push the rail badge count when it changed.
    fn push_rail(&self) {
        let n = rail_count(self.enabled.get(), self.unread.get().total());
        if self.shown.replace(n) != n
            && let Some(rail) = self.rail.upgrade()
        {
            rail.set_badge(NavId::Messages, n);
        }
    }

    #[cfg(test)]
    pub(crate) fn seed_counts(&self, counts: MsgCounts) {
        self.apply_results(Some(counts), None);
    }

    #[cfg(test)]
    pub(crate) fn seed_whisper(&self, count: u32) {
        self.apply_results(None, Some(count));
    }

    fn apply_results(&self, msg: Option<MsgCounts>, whisper: Option<u32>) {
        if msg.is_none() && whisper.is_none() {
            return;
        }
        let visible = if self.on_messages.get() {
            self.visible_tab.get()
        } else {
            None
        };
        let mut unread = self.unread.get();
        if let Some(counts) = msg {
            unread.apply_check(counts, visible);
        }
        if let Some(chat) = whisper {
            unread.apply_whisper(chat);
        }
        self.update(unread);

        if self.desktop_notify.get() && self.logged_in.get() {
            let focused = self
                .window
                .borrow()
                .upgrade()
                .and_then(|window| window.focused_message_tab());
            let arrival = self.baseline.borrow_mut().observe(msg, whisper, focused);
            if let Some(arrival) = arrival
                && let Some(app) = self.app.upgrade()
            {
                let notification = gio::Notification::new("收到新消息");
                notification.set_body(Some(&arrival.body));
                notification.set_default_action_and_target_value(
                    "app.open-messages",
                    Some(&arrival.target.key().to_variant()),
                );
                app.send_notification(Some(NOTIFICATION_ID), &notification);
            }
        }
    }

    fn maybe_check(self: &Rc<Self>, trigger: CheckTrigger) {
        let now = Instant::now();
        if self.in_flight.borrow().is_some()
            || (trigger == CheckTrigger::Periodic && !self.desktop_notify.get())
            || !should_check(
                trigger,
                self.logged_in.get(),
                self.nav_visible.get()
                    || (trigger == CheckTrigger::Login && self.desktop_notify.get()),
                self.last_check.get(),
                now,
            )
        {
            return;
        }
        // Failures count too: focus flapping must not re-request.
        self.last_check.set(Some(now));
        self.schedule_poll();
        let generation = self.generation.get();
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        let request =
            runtime::spawn(
                async move { tokio::join!(client.msg_unread(), client.whisper_unread()) },
            );
        self.in_flight.replace(Some(request.abort_handle()));
        glib::spawn_future_local(async move {
            let result = request.await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.generation.get() != generation || !this.logged_in.get() {
                return;
            }
            this.in_flight.take();
            match result {
                Ok((msg_res, whisper_res)) => {
                    let msg = match msg_res {
                        Ok(counts) => Some(counts),
                        Err(e) => {
                            tracing::debug!(error = %e, "message unread counts failed");
                            None
                        }
                    };
                    let whisper = match whisper_res {
                        Ok(w) => Some(w.chat_unread()),
                        Err(e) => {
                            tracing::debug!(error = %e, "whisper unread counts failed");
                            None
                        }
                    };
                    this.apply_results(msg, whisper);
                }
                Err(e) => tracing::debug!(error = %e, "message unread counts join failed"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const ALL: [CheckTrigger; 6] = [
        CheckTrigger::Login,
        CheckTrigger::WindowActive,
        CheckTrigger::SwitchOn,
        CheckTrigger::NavShown,
        CheckTrigger::EnterDestination,
        CheckTrigger::Periodic,
    ];

    fn test_badge() -> Rc<MsgBadge> {
        let client = Client::new(bili_api::ClientConfig {
            api_base: "http://127.0.0.1:1".into(),
            vc_api_base: "http://127.0.0.1:1".into(),
            persist_session: false,
            ..Default::default()
        })
        .unwrap();
        MsgBadge::new(client, false)
    }

    #[test]
    fn first_success_per_endpoint_is_silent_and_failures_keep_baselines() {
        let mut baseline = Baseline::default();
        let feed = MsgCounts {
            reply: 10,
            ..Default::default()
        };
        assert_eq!(baseline.observe(None, None, None), None);
        assert_eq!(baseline.observe(Some(feed), None, None), None);
        assert_eq!(baseline.observe(None, Some(15), None), None);
        assert_eq!(baseline.observe(Some(feed), Some(15), None), None);
        assert_eq!(baseline.observe(None, Some(2), None), None);
        assert_eq!(
            baseline.observe(None, Some(3), None),
            Some(Arrival {
                target: MsgTab::Whisper,
                body: "1 条新私信".into()
            })
        );
        let more = MsgCounts { reply: 11, ..feed };
        assert_eq!(
            baseline.observe(Some(more), None, None).unwrap().body,
            "1 条新回复"
        );
    }

    #[test]
    fn summary_uses_positive_deltas_even_when_total_decreases() {
        let mut baseline = Baseline::default();
        let before = MsgCounts {
            reply: 1,
            at: 12,
            like: 3,
            sys_msg: 4,
        };
        let after = MsgCounts {
            reply: 2,
            at: 0,
            like: 3,
            sys_msg: 4,
        };
        assert_eq!(baseline.observe(Some(before), Some(6), None), None);
        assert_eq!(
            baseline.observe(Some(after), Some(8), None),
            Some(Arrival {
                target: MsgTab::Reply,
                body: "1 条新回复、2 条新私信".into()
            })
        );
        let more = MsgCounts {
            at: 1,
            like: 5,
            sys_msg: 7,
            ..after
        };
        assert_eq!(
            baseline.observe(Some(more), Some(0), None),
            Some(Arrival {
                target: MsgTab::At,
                body: "1 条新提及、2 个新赞、3 条新系统通知".into()
            })
        );
    }

    #[test]
    fn focused_tab_is_excluded_but_still_advances_baseline() {
        let mut baseline = Baseline::default();
        baseline.observe(Some(MsgCounts::default()), Some(0), None);
        let feed = MsgCounts {
            reply: 3,
            ..Default::default()
        };
        assert_eq!(
            baseline.observe(Some(feed), Some(2), Some(MsgTab::Reply)),
            Some(Arrival {
                target: MsgTab::Whisper,
                body: "2 条新私信".into()
            })
        );
        assert_eq!(
            baseline.observe(Some(feed), Some(4), Some(MsgTab::Whisper)),
            None
        );
        assert_eq!(baseline.observe(Some(feed), Some(4), None), None);
        assert_eq!(
            baseline.observe(Some(feed), Some(5), None).unwrap().body,
            "1 条新私信"
        );
    }

    #[test]
    fn periodic_check_ignores_hidden_rail_but_respects_its_own_interval() {
        let now = Instant::now();
        let last = Some(now - POLL_INTERVAL);
        assert!(should_check(CheckTrigger::Periodic, true, false, last, now));
        assert!(!should_check(
            CheckTrigger::WindowActive,
            true,
            true,
            last,
            now
        ));
        assert!(!should_check(
            CheckTrigger::Periodic,
            true,
            false,
            Some(now),
            now
        ));
    }

    #[test]
    fn notification_timer_and_baseline_follow_session_not_window() {
        let ctx = glib::MainContext::new();
        ctx.with_thread_default(|| {
            let badge = test_badge();
            let armed = || badge.poll.borrow().is_some();
            badge.set_logged_in(true);
            badge.maybe_check(CheckTrigger::Periodic);
            assert!(badge.in_flight.borrow().is_none());
            assert!(!armed());
            badge.set_logged_in(false);
            badge.set_desktop_notify(true);
            assert!(!armed());
            badge.set_logged_in(true);
            assert!(armed(), "hidden rail must not block the initial check");
            let first = Instant::now() - BADGE_INTERVAL;
            badge.last_check.set(Some(first));
            badge.maybe_check(CheckTrigger::Periodic);
            assert_eq!(
                badge.last_check.get(),
                Some(first),
                "no overlapping request"
            );
            badge.seed_whisper(7);
            badge.detach_window();
            assert!(armed());
            assert_eq!(badge.baseline.borrow().0[MsgTab::Whisper.index()], Some(7));
            badge.set_desktop_notify(false);
            assert!(!armed());
            assert_eq!(badge.unread().total(), 7);
            assert_eq!(badge.baseline.borrow().0, [None; 5]);
            badge.set_desktop_notify(true);
            assert!(armed());
            assert_eq!(
                badge.baseline.borrow_mut().observe(None, Some(15), None),
                None
            );
            badge.set_logged_in(false);
            assert!(!armed());
            assert_eq!(badge.unread().total(), 0);
            assert_eq!(badge.baseline.borrow().0, [None; 5]);
            badge.set_logged_in(true);
            assert!(armed());
            badge.shutdown();
            assert!(!armed());
            assert!(badge.in_flight.borrow().is_none());
        })
        .unwrap();
    }

    #[test]
    fn identical_counts_do_not_wake_listeners() {
        let badge = test_badge();
        let calls = Rc::new(Cell::new(0));
        let count = calls.clone();
        badge.connect_changed(Rc::new(move |_| count.set(count.get() + 1)));
        badge.seed_whisper(2);
        badge.seed_whisper(2);
        badge.apply_results(None, None);
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn enter_tab_returns_unread_snapshot_once() {
        let badge = test_badge();
        badge.apply_results(
            Some(MsgCounts {
                reply: 3,
                at: 1,
                like: 5,
                sys_msg: 4,
            }),
            Some(6),
        );
        assert_eq!(badge.unread().total(), 19);
        assert_eq!(badge.enter_tab(MsgTab::Like), 5);
        assert_eq!(badge.enter_tab(MsgTab::Like), 0);
        assert_eq!(badge.unread().count(MsgTab::Reply), 3);
        assert_eq!(badge.unread().count(MsgTab::SysMsg), 4);
        assert_eq!(badge.enter_tab(MsgTab::SysMsg), 4);
        assert_eq!(badge.enter_tab(MsgTab::SysMsg), 0);
        assert_eq!(badge.enter_tab(MsgTab::Reply), 3);
        // Entering Whisper must not clear its unread count.
        assert_eq!(badge.enter_tab(MsgTab::Whisper), 6);
        assert_eq!(badge.unread().count(MsgTab::Whisper), 6);
        assert_eq!(badge.unread().total(), 7);
        // Session ack deducts exact chat unread delta and notifies listeners.
        let calls = Rc::new(Cell::new(0u32));
        let calls_ref = Rc::clone(&calls);
        badge.connect_changed(Rc::new(move |_| {
            calls_ref.set(calls_ref.get() + 1);
        }));
        badge.consume_whisper_unread(0);
        assert_eq!(calls.get(), 0, "zero delta does not notify");
        badge.consume_whisper_unread(4);
        assert_eq!(calls.get(), 1);
        assert_eq!(badge.unread().count(MsgTab::Whisper), 2);
        assert_eq!(badge.unread().total(), 3);
        badge.restore_whisper_unread(4);
        assert_eq!(badge.unread().count(MsgTab::Whisper), 6);
        assert_eq!(badge.unread().total(), 7);
        badge.restore_whisper_unread(0);
        assert_eq!(calls.get(), 2);
        badge.consume_whisper_unread(10);
        assert_eq!(badge.unread().count(MsgTab::Whisper), 0);
        assert_eq!(badge.unread().total(), 1);
    }

    #[test]
    fn partial_check_failure_preserves_other_side() {
        let badge = test_badge();
        badge.apply_results(
            Some(MsgCounts {
                reply: 2,
                at: 0,
                like: 1,
                sys_msg: 0,
            }),
            Some(5),
        );
        assert_eq!(badge.unread().total(), 8);

        // Whisper failed -> msgfeed updates without wiping whisper_chat.
        badge.apply_results(
            Some(MsgCounts {
                reply: 4,
                at: 1,
                like: 0,
                sys_msg: 0,
            }),
            None,
        );
        assert_eq!(badge.unread().count(MsgTab::Reply), 4);
        assert_eq!(badge.unread().count(MsgTab::Whisper), 5);
        assert_eq!(badge.unread().total(), 10);

        // Msgfeed failed -> whisper updates without wiping msgfeed counts or seen.
        badge.enter_tab(MsgTab::Reply);
        badge.apply_results(None, Some(3));
        assert_eq!(badge.unread().count(MsgTab::Reply), 0);
        assert_eq!(badge.unread().count(MsgTab::At), 1);
        assert_eq!(badge.unread().count(MsgTab::Whisper), 3);
        assert_eq!(badge.unread().total(), 4);

        // Both failed -> no-op.
        badge.apply_results(None, None);
        assert_eq!(badge.unread().total(), 4);
    }

    #[test]
    fn checks_once_per_interval_and_only_logged_in() {
        let now = Instant::now();
        let recent = Some(now - Duration::from_secs(60));
        let old = Some(now - BADGE_INTERVAL);
        for t in ALL {
            assert!(should_check(t, true, true, None, now), "{t:?}");
            assert!(should_check(t, true, true, old, now), "{t:?}");
            assert!(!should_check(t, true, true, recent, now), "{t:?}");
            assert!(!should_check(t, false, true, None, now), "{t:?}");
        }
    }

    #[test]
    fn hidden_nav_blocks_login_and_activation_only() {
        let now = Instant::now();
        assert!(!should_check(CheckTrigger::Login, true, false, None, now));
        assert!(!should_check(
            CheckTrigger::WindowActive,
            true,
            false,
            None,
            now
        ));
        assert!(should_check(
            CheckTrigger::EnterDestination,
            true,
            false,
            None,
            now
        ));
        assert!(should_check(CheckTrigger::SwitchOn, true, false, None, now));
        assert!(should_check(CheckTrigger::NavShown, true, true, None, now));
    }

    #[test]
    fn switch_off_hides_the_badge_but_keeps_counts() {
        assert_eq!(rail_count(false, 7), 0);
        assert_eq!(rail_count(true, 7), 7);
        assert_eq!(rail_count(true, 0), 0);
    }
}
