//! Shared window-level PGC season follow state (`season_id -> state`).
//!
//! Kept strictly separate from UGC season/folder subscriptions
//! (`subscribe_button::SubTarget::Season`) and producer UP follow buttons
//! (`follow_button::FollowButton`). Writes are never optimistic and never
//! retried; identity switches bump `identity_gen` so in-flight responses from
//! a previous account or guest state are silently discarded.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use bili_api::{Client, PGC_FOLLOW_PRIVATE_CODE, PgcChannel, PgcFollowItem, PgcSeason};
use libadwaita as adw;

use crate::interact::common_error_text;
use crate::runtime;

/// Follow status of one PGC season for the current account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PgcFollowStatus {
    Unknown,
    Off,
    On,
}

/// Pure per-season follow state machine (no optimistic updates).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgcFollowState {
    status: PgcFollowStatus,
    busy: bool,
}

impl Default for PgcFollowState {
    fn default() -> Self {
        Self::new()
    }
}

impl PgcFollowState {
    pub fn new() -> Self {
        Self {
            status: PgcFollowStatus::Unknown,
            busy: false,
        }
    }

    pub fn status(&self) -> PgcFollowStatus {
        self.status
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn known(&self) -> bool {
        self.status != PgcFollowStatus::Unknown
    }

    pub fn followed(&self) -> bool {
        self.status == PgcFollowStatus::On
    }

    pub fn set(&mut self, followed: bool) {
        self.status = if followed {
            PgcFollowStatus::On
        } else {
            PgcFollowStatus::Off
        };
    }

    /// Begin a toggle write when state is known and idle; returns the target
    /// `followed` value.
    pub fn begin(&mut self) -> Option<bool> {
        if self.busy {
            return None;
        }
        let target = match self.status {
            PgcFollowStatus::Unknown => return None,
            PgcFollowStatus::Off => true,
            PgcFollowStatus::On => false,
        };
        self.busy = true;
        Some(target)
    }

    /// Complete an in-flight write: `ok = true` flips the state; `ok = false`
    /// preserves the prior state.
    pub fn finish(&mut self, ok: bool) {
        if !self.busy {
            return;
        }
        self.busy = false;
        if ok {
            self.status = match self.status {
                PgcFollowStatus::Off => PgcFollowStatus::On,
                PgcFollowStatus::On => PgcFollowStatus::Off,
                PgcFollowStatus::Unknown => PgcFollowStatus::Unknown,
            };
        }
    }
}

/// Broadcast event from [`PgcFollowStore`].
#[derive(Clone)]
pub enum PgcFollowEvent {
    Seeded {
        season_id: u64,
    },
    Changed {
        season_id: u64,
        channel: PgcChannel,
        followed: bool,
        summary: Option<Box<PgcFollowItem>>,
    },
    BusyChanged {
        season_id: u64,
    },
    IdentityReset,
}

pub fn follow_action_label(channel: PgcChannel, followed: bool) -> &'static str {
    match (channel, followed) {
        (PgcChannel::Bangumi, false) => "追番",
        (PgcChannel::Bangumi, true) => "已追番",
        (PgcChannel::Cinema, false) => "追剧",
        (PgcChannel::Cinema, true) => "已追剧",
    }
}

pub fn follow_toast(channel: PgcChannel, followed: bool) -> &'static str {
    match (channel, followed) {
        (PgcChannel::Bangumi, true) => "已追番",
        (PgcChannel::Bangumi, false) => "已取消追番",
        (PgcChannel::Cinema, true) => "已追剧",
        (PgcChannel::Cinema, false) => "已取消追剧",
    }
}

pub fn follow_error_message(e: &bili_api::Error) -> String {
    if let Some(common) = common_error_text(e) {
        return common.to_owned();
    }
    match e {
        bili_api::Error::Api { code, .. } => format!("操作失败（错误码 {code}）"),
        other => other.to_string(),
    }
}

pub fn is_private_error(e: &bili_api::Error) -> bool {
    matches!(
        e,
        bili_api::Error::Api {
            code: PGC_FOLLOW_PRIVATE_CODE,
            ..
        }
    )
}

pub fn season_type_label(season_type: u64) -> &'static str {
    match season_type {
        1 => "番剧",
        2 => "电影",
        3 => "纪录片",
        4 => "国创",
        5 => "电视剧",
        7 => "综艺",
        _ => "",
    }
}

pub fn follow_summary_from_season(season: &PgcSeason) -> PgcFollowItem {
    let ep_count = season.episodes.len();
    let index_show = if ep_count > 0 {
        format!("共{ep_count}话")
    } else {
        String::new()
    };
    PgcFollowItem {
        season_id: season.season_id,
        media_id: season.media_id,
        season_type: u32::try_from(season.season_type).unwrap_or(0),
        season_type_name: season_type_label(season.season_type).to_owned(),
        title: season.title.clone(),
        cover: season.cover.clone(),
        badge: String::new(),
        index_show,
        progress: String::new(),
        areas: String::new(),
        summary: season.evaluate.clone(),
        is_finish: false,
        total_count: u64::try_from(ep_count).unwrap_or(0),
    }
}

type Listener = Box<dyn Fn(&PgcFollowEvent) -> bool>;

/// Window-owned PGC follow state store. Subscribers return `false` once their
/// weak host drops so dead pages are pruned automatically.
pub struct PgcFollowStore {
    identity_gen: Cell<u64>,
    logged_in: Cell<bool>,
    entries: RefCell<HashMap<u64, PgcFollowState>>,
    listeners: RefCell<Vec<Listener>>,
}

impl PgcFollowStore {
    pub fn new() -> Rc<Self> {
        Rc::new(Self {
            identity_gen: Cell::new(0),
            logged_in: Cell::new(false),
            entries: RefCell::new(HashMap::new()),
            listeners: RefCell::new(Vec::new()),
        })
    }

    pub fn logged_in(&self) -> bool {
        self.logged_in.get()
    }

    #[cfg(test)]
    fn identity_gen(&self) -> u64 {
        self.identity_gen.get()
    }

    pub fn state_of(&self, season_id: u64) -> Option<PgcFollowState> {
        if season_id == 0 {
            return None;
        }
        self.entries.borrow().get(&season_id).copied()
    }

    pub fn subscribe_while(&self, f: Listener) {
        self.listeners.borrow_mut().push(f);
    }

    /// Seed follow status for a PGC season (e.g. from `v2/playurl` or
    /// `season/user/status`) unless a write for this season is in flight.
    pub fn seed_status(&self, season_id: u64, followed: Option<bool>) {
        if !self.logged_in.get() || season_id == 0 {
            return;
        }
        let Some(followed) = followed else {
            return;
        };
        let mut updated = false;
        {
            let mut entries = self.entries.borrow_mut();
            let entry = entries.entry(season_id).or_default();
            if !entry.busy() {
                entry.set(followed);
                updated = true;
            }
        }
        if updated {
            self.notify(&PgcFollowEvent::Seeded { season_id });
        }
    }

    /// Seed followed seasons from the logged-in user's own follow list.
    pub fn seed_from_own_list(&self, items: &[PgcFollowItem]) {
        if !self.logged_in.get() {
            return;
        }
        let mut seeded_ids = Vec::new();
        {
            let mut entries = self.entries.borrow_mut();
            for item in items {
                if item.season_id == 0 {
                    continue;
                }
                let entry = entries.entry(item.season_id).or_default();
                if !entry.busy() && entry.status() != PgcFollowStatus::On {
                    entry.set(true);
                    seeded_ids.push(item.season_id);
                }
            }
        }
        for season_id in seeded_ids {
            self.notify(&PgcFollowEvent::Seeded { season_id });
        }
    }

    /// Account login, logout, or guest mode switch: invalidate cached follow
    /// states and increment `identity_gen` so in-flight writes drop on return.
    pub fn reset_identity(&self, logged_in: bool, _own_mid: i64) {
        self.identity_gen
            .set(self.identity_gen.get().wrapping_add(1));
        self.logged_in.set(logged_in);
        self.entries.borrow_mut().clear();
        self.notify(&PgcFollowEvent::IdentityReset);
    }

    pub fn toggle(
        self: &Rc<Self>,
        client: Client,
        toasts: adw::ToastOverlay,
        season_id: u64,
        channel: PgcChannel,
        summary: Option<PgcFollowItem>,
    ) {
        if season_id == 0 {
            return;
        }
        if !self.logged_in.get() {
            crate::toasts::show(&toasts, "请先登录");
            return;
        }
        let target = {
            let mut entries = self.entries.borrow_mut();
            let Some(entry) = entries.get_mut(&season_id) else {
                return;
            };
            entry.begin()
        };
        let Some(target) = target else {
            return;
        };
        self.notify(&PgcFollowEvent::BusyChanged { season_id });
        self.write_follow(client, toasts, season_id, channel, target, summary);
    }

    fn write_follow(
        self: &Rc<Self>,
        client: Client,
        toasts: adw::ToastOverlay,
        season_id: u64,
        channel: PgcChannel,
        target: bool,
        summary: Option<PgcFollowItem>,
    ) {
        let generation = self.identity_gen.get();
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move {
                if target {
                    client.pgc_follow_add(season_id).await
                } else {
                    client.pgc_follow_del(season_id).await
                }
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.finish_write(
                generation, &toasts, season_id, channel, target, summary, result,
            );
        });
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "shared completion path for follow write and toast delivery"
    )]
    fn finish_write(
        &self,
        generation: u64,
        toasts: &adw::ToastOverlay,
        season_id: u64,
        channel: PgcChannel,
        target: bool,
        summary: Option<PgcFollowItem>,
        result: std::result::Result<bili_api::Result<()>, tokio::task::JoinError>,
    ) {
        if let Some(msg) =
            self.commit_write_result(generation, season_id, channel, target, summary, result)
        {
            crate::toasts::show(toasts, &msg);
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "pure state transition + notification helper tested headlessly without GTK"
    )]
    fn commit_write_result(
        &self,
        generation: u64,
        season_id: u64,
        channel: PgcChannel,
        target: bool,
        summary: Option<PgcFollowItem>,
        result: std::result::Result<bili_api::Result<()>, tokio::task::JoinError>,
    ) -> Option<String> {
        if self.identity_gen.get() != generation {
            return None;
        }
        let err_msg = match result {
            Ok(Ok(())) => {
                if let Some(entry) = self.entries.borrow_mut().get_mut(&season_id) {
                    entry.finish(true);
                }
                self.notify(&PgcFollowEvent::Changed {
                    season_id,
                    channel,
                    followed: target,
                    summary: summary.map(Box::new),
                });
                return Some(follow_toast(channel, target).to_owned());
            }
            Ok(Err(e)) => {
                tracing::debug!(season_id, error = %e, "pgc follow write failed");
                follow_error_message(&e)
            }
            Err(e) => {
                tracing::warn!(season_id, error = %e, "pgc follow write join failed");
                "后台任务失败".to_owned()
            }
        };
        if let Some(entry) = self.entries.borrow_mut().get_mut(&season_id) {
            entry.finish(false);
        }
        self.notify(&PgcFollowEvent::BusyChanged { season_id });
        Some(err_msg)
    }

    fn notify(&self, event: &PgcFollowEvent) {
        let listeners = std::mem::take(&mut *self.listeners.borrow_mut());
        let mut kept = Vec::with_capacity(listeners.len());
        for listener in listeners {
            if listener(event) {
                kept.push(listener);
            }
        }
        let mut tail = self.listeners.borrow_mut();
        kept.append(&mut *tail);
        *tail = kept;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscribe_button::{SubscribeModel, SubscribeState};

    #[test]
    fn state_machine_requires_known_idle_and_preserves_state_on_failure() {
        let mut st = PgcFollowState::new();
        assert_eq!(st.status(), PgcFollowStatus::Unknown);
        assert!(!st.known());
        assert_eq!(st.begin(), None);

        st.set(false);
        assert_eq!(st.begin(), Some(true));
        assert!(st.busy());
        assert_eq!(st.begin(), None, "no concurrent write");

        st.finish(false);
        assert_eq!(st.status(), PgcFollowStatus::Off);
        assert!(!st.busy());

        assert_eq!(st.begin(), Some(true));
        st.finish(true);
        assert_eq!(st.status(), PgcFollowStatus::On);
        assert!(!st.busy());

        assert_eq!(st.begin(), Some(false));
        assert_eq!(st.begin(), None);
        st.finish(true);
        assert_eq!(st.status(), PgcFollowStatus::Off);
    }

    #[test]
    fn labels_toasts_and_error_text_cover_channels_and_privacy() {
        assert_eq!(follow_action_label(PgcChannel::Bangumi, false), "追番");
        assert_eq!(follow_action_label(PgcChannel::Bangumi, true), "已追番");
        assert_eq!(follow_action_label(PgcChannel::Cinema, false), "追剧");
        assert_eq!(follow_action_label(PgcChannel::Cinema, true), "已追剧");
        assert_eq!(follow_toast(PgcChannel::Bangumi, true), "已追番");
        assert_eq!(follow_toast(PgcChannel::Bangumi, false), "已取消追番");
        assert_eq!(follow_toast(PgcChannel::Cinema, true), "已追剧");
        assert_eq!(follow_toast(PgcChannel::Cinema, false), "已取消追剧");
        assert_eq!(season_type_label(1), "番剧");
        assert_eq!(season_type_label(4), "国创");
        assert_eq!(season_type_label(2), "电影");
        assert_eq!(season_type_label(3), "纪录片");
        assert_eq!(season_type_label(5), "电视剧");
        assert_eq!(season_type_label(7), "综艺");

        assert!(is_private_error(&bili_api::Error::Api {
            op: "pgc_follow_list",
            code: PGC_FOLLOW_PRIVATE_CODE,
            message: "private".into(),
        }));
        assert!(!is_private_error(&bili_api::Error::Api {
            op: "pgc_follow_list",
            code: -400,
            message: "bad".into(),
        }));
        assert_eq!(
            follow_error_message(&bili_api::Error::NotLoggedIn),
            "请先登录"
        );
        assert_eq!(
            follow_error_message(&bili_api::Error::CsrfInvalid { op: "x" }),
            "登录已过期，请重新登录"
        );
    }

    #[test]
    fn store_isolation_generation_and_reentrant_subscribers() {
        let store = PgcFollowStore::new();
        // Logged-out seed is ignored.
        store.seed_status(42290, Some(true));
        assert_eq!(store.state_of(42290), None);

        store.reset_identity(true, 1001);
        assert!(store.logged_in());
        let events = Rc::new(RefCell::new(Vec::<String>::new()));
        {
            let events = Rc::clone(&events);
            let weak_store = Rc::downgrade(&store);
            store.subscribe_while(Box::new(move |ev| {
                match ev {
                    PgcFollowEvent::Seeded { season_id } => {
                        events.borrow_mut().push(format!("seeded:{season_id}"));
                        // Register another listener during notify to confirm re-entrancy.
                        if let Some(s) = weak_store.upgrade() {
                            let events2 = Rc::clone(&events);
                            s.subscribe_while(Box::new(move |ev2| {
                                if matches!(ev2, PgcFollowEvent::IdentityReset) {
                                    events2.borrow_mut().push("late-reset".to_owned());
                                }
                                false
                            }));
                        }
                    }
                    PgcFollowEvent::IdentityReset => {
                        events.borrow_mut().push("reset".to_owned());
                    }
                    _ => {}
                }
                true
            }));
        }

        store.seed_status(42290, Some(false));
        assert_eq!(
            store.state_of(42290).map(|s| s.followed()),
            Some(false),
            "seeded false"
        );

        // UGC SubscribeModel remains completely independent from PGC season_id 42290.
        let mut ugc = SubscribeModel::new();
        ugc.set(true);
        assert_eq!(ugc.state(), SubscribeState::On);
        assert_eq!(store.state_of(42290).map(|s| s.followed()), Some(false));

        // Reset identity drops cached state and bumps generation.
        let old_gen = store.identity_gen();
        store.reset_identity(false, 0);
        assert_eq!(store.identity_gen(), old_gen.wrapping_add(1));
        assert_eq!(store.state_of(42290), None);
        assert_eq!(&*events.borrow(), &["seeded:42290", "reset", "late-reset"]);
    }

    #[test]
    fn finish_write_drops_stale_generation_and_preserves_state_on_error() {
        let store = PgcFollowStore::new();
        store.reset_identity(true, 1001);
        store.seed_status(42290, Some(false));
        assert_eq!(
            store
                .entries
                .borrow_mut()
                .get_mut(&42290)
                .and_then(|e| e.begin()),
            Some(true)
        );
        let generation = store.identity_gen();

        // Simulate identity reset before in-flight write completes.
        store.reset_identity(true, 2002);
        let stale_toast = store.commit_write_result(
            generation,
            42290,
            PgcChannel::Bangumi,
            true,
            None,
            Ok(Ok(())),
        );
        assert_eq!(
            stale_toast, None,
            "stale write from previous identity must not produce a toast"
        );
        assert_eq!(
            store.state_of(42290),
            None,
            "stale write from previous identity must not populate new account state"
        );

        // Current-generation failure restores prior Off state.
        store.seed_status(42290, Some(false));
        assert_eq!(
            store
                .entries
                .borrow_mut()
                .get_mut(&42290)
                .and_then(|e| e.begin()),
            Some(true)
        );
        let cur_gen = store.identity_gen();
        let err_toast = store.commit_write_result(
            cur_gen,
            42290,
            PgcChannel::Bangumi,
            true,
            None,
            Ok(Err(bili_api::Error::RateLimited {
                op: "pgc_follow_add",
            })),
        );
        assert!(err_toast.is_some());
        let st = store.state_of(42290).expect("state retained");
        assert!(!st.followed());
        assert!(!st.busy());
    }
}
