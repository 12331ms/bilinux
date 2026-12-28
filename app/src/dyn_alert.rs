//! New-dynamics alerts: the rail "动态" unread badge ([`DynBadge`]) and the
//! timing / text rules shared with the dynamics destination's in-page check
//! (`pages/dyn_home.rs`).
//!
//! Neither alert has a periodic timer. The badge is checked only on login,
//! when the window becomes active (at most once per [`BADGE_INTERVAL`]),
//! and when its setting is turned on; the page check is one re-armed
//! one-shot timeout every [`PAGE_INTERVAL`] while the destination is on
//! screen in an active window. Checks only touch widgets when the shown
//! count / visibility changes. Failures are logged at debug, never toasted.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use bili_api::Client;
use gtk4::glib;

use crate::layout_config::NavId;
use crate::runtime;
use crate::widgets::rail::Rail;

/// Minimum gap between two rail badge checks.
pub const BADGE_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// Gap between two in-page checks.
pub const PAGE_INTERVAL: Duration = Duration::from_secs(30);

/// Whether a badge check may be sent now: switched on, logged in, not on
/// the dynamics destination (entering it clears the count), and never
/// checked or last checked at least [`BADGE_INTERVAL`] ago.
pub fn badge_should_check(
    enabled: bool,
    logged_in: bool,
    on_dynamics: bool,
    last: Option<Instant>,
    now: Instant,
) -> bool {
    enabled
        && logged_in
        && !on_dynamics
        && last.is_none_or(|t| now.saturating_duration_since(t) >= BADGE_INTERVAL)
}

/// Whether the in-page check may be armed: destination on screen with a
/// session, window active, switched on, not filtering by UP, the list has
/// a baseline, and no announced count is waiting.
pub fn page_should_arm(
    shown: bool,
    window_active: bool,
    enabled: bool,
    filtering_up: bool,
    has_baseline: bool,
    pending: u32,
) -> bool {
    shown && window_active && enabled && !filtering_up && has_baseline && pending == 0
}

/// Delay before the next in-page check: 0 when never checked or the last
/// check is at least [`PAGE_INTERVAL`] old, otherwise the remainder.
pub fn page_check_delay(last: Option<Instant>, now: Instant) -> Duration {
    match last {
        None => Duration::ZERO,
        Some(t) => PAGE_INTERVAL.saturating_sub(now.saturating_duration_since(t)),
    }
}

/// Rail badge text: `None` hides it; above 99 is `99+`.
pub fn badge_text(n: u32) -> Option<String> {
    match n {
        0 => None,
        1..=99 => Some(n.to_string()),
        _ => Some("99+".to_owned()),
    }
}

/// In-page banner text. The server caps the count at 99, so 99 reads `99+`.
pub fn banner_text(n: u32) -> String {
    if n >= 99 {
        "有 99+ 条新动态".to_owned()
    } else {
        format!("有 {n} 条新动态")
    }
}

/// Rail "动态" unread badge. Owned by the shell; the rail is held weakly.
pub struct DynBadge {
    client: Client,
    rail: glib::WeakRef<Rail>,
    enabled: Cell<bool>,
    logged_in: Cell<bool>,
    on_dynamics: Cell<bool>,
    last_check: Cell<Option<Instant>>,
    /// Invalidates in-flight checks (logout, switch off). Entering 动态
    /// needs no bump: a landing result reads `on_dynamics`.
    generation: Cell<u64>,
}

impl DynBadge {
    pub fn new(client: Client, rail: &Rail, enabled: bool) -> Rc<Self> {
        let weak = glib::WeakRef::new();
        weak.set(Some(rail));
        Rc::new(Self {
            client,
            rail: weak,
            enabled: Cell::new(enabled),
            logged_in: Cell::new(false),
            on_dynamics: Cell::new(false),
            last_check: Cell::new(None),
            generation: Cell::new(0),
        })
    }

    /// Login state from the shell. Becoming logged in (start-up, login,
    /// another account) checks at once; logging out / guest mode hides.
    pub fn set_logged_in(self: &Rc<Self>, logged_in: bool) {
        self.logged_in.set(logged_in);
        if logged_in {
            self.last_check.set(None);
            self.maybe_check();
        } else {
            self.invalidate();
            self.show(0);
        }
    }

    /// The settings switch. Turning it on checks at once.
    pub fn set_enabled(self: &Rc<Self>, enabled: bool) {
        if self.enabled.replace(enabled) == enabled {
            return;
        }
        if enabled {
            self.last_check.set(None);
            self.maybe_check();
        } else {
            self.invalidate();
            self.show(0);
        }
    }

    /// The window became active: check when the throttle allows.
    pub fn window_activated(self: &Rc<Self>) {
        self.maybe_check();
    }

    /// The shell switched destination. Entering 动态 clears the count.
    pub fn set_on_dynamics(&self, on: bool) {
        self.on_dynamics.set(on);
        if on {
            self.show(0);
        }
    }

    fn invalidate(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
    }

    fn show(&self, n: u32) {
        if let Some(rail) = self.rail.upgrade() {
            rail.set_badge(NavId::Dynamics, n);
        }
    }

    fn maybe_check(self: &Rc<Self>) {
        let now = Instant::now();
        if !badge_should_check(
            self.enabled.get(),
            self.logged_in.get(),
            self.on_dynamics.get(),
            self.last_check.get(),
            now,
        ) {
            return;
        }
        // Failures count too: focus flapping must not re-request.
        self.last_check.set(Some(now));
        self.invalidate();
        let generation = self.generation.get();
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = runtime::spawn(async move { client.dyn_unread_count().await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.generation.get() != generation || !this.enabled.get() || !this.logged_in.get() {
                return;
            }
            match result {
                Ok(Ok(n)) => this.show(if this.on_dynamics.get() { 0 } else { n }),
                Ok(Err(e)) => tracing::debug!(error = %e, "dynamics unread count failed"),
                Err(e) => tracing::debug!(error = %e, "dynamics unread count join failed"),
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_checks_once_per_five_minutes() {
        let t0 = Instant::now();
        assert!(badge_should_check(true, true, false, None, t0));
        let later = |s| t0 + Duration::from_secs(s);
        assert!(!badge_should_check(true, true, false, Some(t0), later(60)));
        assert!(!badge_should_check(true, true, false, Some(t0), later(299)));
        assert!(badge_should_check(true, true, false, Some(t0), later(300)));
        assert!(badge_should_check(true, true, false, Some(t0), later(3600)));
    }

    #[test]
    fn badge_skips_when_off_logged_out_or_on_dynamics() {
        let now = Instant::now();
        assert!(!badge_should_check(false, true, false, None, now), "off");
        assert!(
            !badge_should_check(true, false, false, None, now),
            "logged out"
        );
        assert!(!badge_should_check(true, true, true, None, now), "on 动态");
    }

    #[test]
    fn page_delay_is_zero_when_due_else_the_remainder() {
        let t0 = Instant::now();
        assert_eq!(page_check_delay(None, t0), Duration::ZERO);
        assert_eq!(
            page_check_delay(Some(t0), t0 + Duration::from_secs(30)),
            Duration::ZERO
        );
        assert_eq!(
            page_check_delay(Some(t0), t0 + Duration::from_secs(90)),
            Duration::ZERO,
            "back after a long absence: check at once"
        );
        assert_eq!(
            page_check_delay(Some(t0), t0 + Duration::from_secs(12)),
            Duration::from_secs(18)
        );
        assert_eq!(page_check_delay(Some(t0), t0), PAGE_INTERVAL);
    }

    #[test]
    fn page_arms_only_when_every_condition_holds() {
        assert!(page_should_arm(true, true, true, false, true, 0));
        assert!(
            !page_should_arm(false, true, true, false, true, 0),
            "hidden / logged out"
        );
        assert!(
            !page_should_arm(true, false, true, false, true, 0),
            "window inactive"
        );
        assert!(
            !page_should_arm(true, true, false, false, true, 0),
            "switched off"
        );
        assert!(
            !page_should_arm(true, true, true, true, true, 0),
            "UP filter"
        );
        assert!(
            !page_should_arm(true, true, true, false, false, 0),
            "no baseline"
        );
        assert!(
            !page_should_arm(true, true, true, false, true, 3),
            "announced"
        );
    }

    #[test]
    fn count_texts() {
        assert_eq!(badge_text(0), None);
        assert_eq!(badge_text(1).as_deref(), Some("1"));
        assert_eq!(badge_text(99).as_deref(), Some("99"));
        assert_eq!(badge_text(120).as_deref(), Some("99+"));
        assert_eq!(banner_text(1), "有 1 条新动态");
        assert_eq!(banner_text(98), "有 98 条新动态");
        assert_eq!(banner_text(99), "有 99+ 条新动态");
        assert_eq!(banner_text(120), "有 99+ 条新动态");
    }
}
