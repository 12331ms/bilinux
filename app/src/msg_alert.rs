//! Rail "消息" unread badge ([`MsgBadge`]): the five message-center unread
//! counts (reply, @, like, system notifications, D3 whisper chat unread),
//! summed over all tabs.
//!
//! Same timing as the dynamics badge (`dyn_alert`): no timer. Checked on
//! becoming logged in, when the window becomes active (at most once per
//! [`BADGE_INTERVAL`]), when its setting is turned on, when 消息 becomes
//! visible on the rail again, and on entering the messages destination
//! when the last check is that old ([`should_check`]). Each check runs
//! `msg_unread` and `whisper_unread` concurrently; a failure on one side
//! logs at debug and leaves the other side intact.
//!
//! The setting only gates the rail badge: the counts are still checked
//! with it off, because the messages page's tab labels and default tab
//! use them. While 消息 is hidden from the rail, login and activation do
//! not check. Logout and guest mode bump the generation and clear the
//! counts. Widgets are only touched when the shown count changes; failures
//! are logged at debug, never toasted.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use bili_api::{Client, MsgCounts};
use gtk4::glib;

use crate::dyn_alert::BADGE_INTERVAL;
use crate::layout_config::NavId;
use crate::msg_model::{MsgTab, MsgUnread};
use crate::runtime;
use crate::widgets::rail::Rail;

type Listener = Rc<dyn Fn(&MsgUnread)>;

/// Run once after the frame presenting a tab or a conversation. The caller
/// rechecks visibility and identity because navigation can change mid-frame.
/// Observing an already scheduled paint never starts a frame loop.
pub(crate) fn after_message_paint(
    widget: &impl gtk4::prelude::IsA<gtk4::Widget>,
    f: impl Fn() + 'static,
) {
    use gtk4::prelude::*;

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
    /// The rail badge setting was turned on.
    SwitchOn,
    /// 消息 became visible on the rail again.
    NavShown,
    /// Entered the messages destination.
    EnterDestination,
}

/// Whether an unread check may be sent now: logged in, never checked or
/// last checked at least [`BADGE_INTERVAL`] ago, and — for login and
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
    logged_in
        && (nav_visible || !needs_rail)
        && last.is_none_or(|t| now.saturating_duration_since(t) >= BADGE_INTERVAL)
}

/// The count pushed to the rail badge: the unread total, or 0 (hidden)
/// while the setting is off.
pub fn rail_count(enabled: bool, total: u32) -> u32 {
    if enabled { total } else { 0 }
}

/// Rail "消息" badge plus the per-tab counts the messages page shows.
/// Owned by the shell; the rail is held weakly.
pub struct MsgBadge {
    client: Client,
    rail: glib::WeakRef<Rail>,
    enabled: Cell<bool>,
    logged_in: Cell<bool>,
    /// 消息 is on the rail (not hidden in the layout).
    nav_visible: Cell<bool>,
    on_messages: Cell<bool>,
    /// The tab on screen (only while on the destination).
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
    pub fn new(client: Client, rail: &Rail, enabled: bool, nav_visible: bool) -> Rc<Self> {
        let weak = glib::WeakRef::new();
        weak.set(Some(rail));
        Rc::new(Self {
            client,
            rail: weak,
            enabled: Cell::new(enabled),
            logged_in: Cell::new(false),
            nav_visible: Cell::new(nav_visible),
            on_messages: Cell::new(false),
            visible_tab: Cell::new(None),
            unread: Cell::new(MsgUnread::default()),
            last_check: Cell::new(None),
            generation: Cell::new(0),
            shown: Cell::new(0),
            listeners: RefCell::new(Vec::new()),
        })
    }

    /// Login state from the shell. Becoming logged in (start-up, login,
    /// another account) checks at once; logging out / guest mode hides.
    pub fn set_logged_in(self: &Rc<Self>, logged_in: bool) {
        self.logged_in.set(logged_in);
        if logged_in {
            self.last_check.set(None);
            self.maybe_check(CheckTrigger::Login);
        } else {
            self.reset();
        }
    }

    /// The settings switch: only shows / hides the rail badge. Turning it
    /// on shows the current counts and checks at once.
    pub fn set_enabled(self: &Rc<Self>, enabled: bool) {
        if self.enabled.replace(enabled) == enabled {
            return;
        }
        self.push_rail();
        if enabled {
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
            self.visible_tab.set(None);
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

    fn reset(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        let mut unread = self.unread.get();
        unread.clear();
        self.update(unread);
    }

    fn update(&self, unread: MsgUnread) {
        if self.unread.replace(unread) == unread {
            return;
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
    }

    fn maybe_check(self: &Rc<Self>, trigger: CheckTrigger) {
        let now = Instant::now();
        if !should_check(
            trigger,
            self.logged_in.get(),
            self.nav_visible.get(),
            self.last_check.get(),
            now,
        ) {
            return;
        }
        // Failures count too: focus flapping must not re-request.
        self.last_check.set(Some(now));
        self.generation.set(self.generation.get().wrapping_add(1));
        let generation = self.generation.get();
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move {
                tokio::join!(client.msg_unread(), client.whisper_unread())
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.generation.get() != generation || !this.logged_in.get() {
                return;
            }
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

    const ALL: [CheckTrigger; 5] = [
        CheckTrigger::Login,
        CheckTrigger::WindowActive,
        CheckTrigger::SwitchOn,
        CheckTrigger::NavShown,
        CheckTrigger::EnterDestination,
    ];

    fn test_badge() -> MsgBadge {
        let client = Client::new(bili_api::ClientConfig {
            persist_session: false,
            ..Default::default()
        })
        .unwrap();
        MsgBadge {
            client,
            rail: glib::WeakRef::new(),
            enabled: Cell::new(false),
            logged_in: Cell::new(false),
            nav_visible: Cell::new(false),
            on_messages: Cell::new(false),
            visible_tab: Cell::new(None),
            unread: Cell::new(MsgUnread::default()),
            last_check: Cell::new(None),
            generation: Cell::new(0),
            shown: Cell::new(0),
            listeners: RefCell::new(Vec::new()),
        }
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
