//! Pure-logic state machine for the standalone `PlayerWindow`'s vertical tab
//! bar: content deduplication, foreground/background/replace semantics,
//! per-tab local VOD/PGC resume snapshots, close/batch-close transitions, and
//! window-level tab shortcut matching.
//!
//! Zero GTK widget dependencies so every invariant runs under headless
//! `cargo test`.

use gtk4::gdk;

use crate::play_queue::PlayQueue;
use crate::playback_mode::Speed;
use crate::vod::{PreparedVod, VodContent};

/// Opaque unique identifier for a tab inside a [`TabStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TabId(u64);

/// Content-level deduplication key.
///
/// - Archive matches by non-empty `bvid` first, else non-zero `aid`.
/// - PGC matches by non-zero `season_id` first, else non-zero `ep_id`.
/// - Live matches by canonical long `room_id`.
#[derive(Debug, Clone)]
pub enum TabKey {
    Archive { bvid: String, aid: u64 },
    Pgc { season_id: u64, ep_id: u64 },
    Live { room_id: u64 },
}

impl TabKey {
    /// Fill in missing archive/PGC fields (e.g. a background tab opened with
    /// only `bvid` or `ep_id` learns its canonical `aid` / `season_id` once
    /// prepared) or canonicalize a live `room_id`.
    pub fn merge_from(&mut self, incoming: &Self) {
        match (self, incoming) {
            (
                Self::Archive { bvid, aid },
                Self::Archive {
                    bvid: in_bvid,
                    aid: in_aid,
                },
            ) => {
                if bvid.is_empty() && !in_bvid.is_empty() {
                    *bvid = in_bvid.clone();
                }
                if *aid == 0 && *in_aid > 0 {
                    *aid = *in_aid;
                }
            }
            (
                Self::Pgc { season_id, ep_id },
                Self::Pgc {
                    season_id: in_season,
                    ep_id: in_ep,
                },
            ) => {
                if *season_id == 0 && *in_season > 0 {
                    *season_id = *in_season;
                }
                if *ep_id == 0 && *in_ep > 0 {
                    *ep_id = *in_ep;
                }
            }
            (Self::Live { room_id }, Self::Live { room_id: in_id }) if *in_id > 0 => {
                *room_id = *in_id;
            }
            _ => {}
        }
    }
}

impl PartialEq for TabKey {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Archive { bvid: a, aid: aa }, Self::Archive { bvid: b, aid: bb }) => {
                if !a.is_empty() && !b.is_empty() {
                    a == b
                } else if *aa > 0 && *bb > 0 {
                    aa == bb
                } else {
                    false
                }
            }
            (
                Self::Pgc {
                    season_id: a,
                    ep_id: ae,
                },
                Self::Pgc {
                    season_id: b,
                    ep_id: be,
                },
            ) => {
                if *a > 0 && *b > 0 {
                    a == b
                } else if *ae > 0 && *be > 0 {
                    ae == be
                } else {
                    false
                }
            }
            (Self::Live { room_id: a }, Self::Live { room_id: b }) => a == b,
            _ => false,
        }
    }
}

impl Eq for TabKey {}

/// Reload target used when activating an unloaded tab or returning to a
/// previously visited tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TabTarget {
    Archive {
        bvid: String,
        aid: u64,
        cid: Option<u64>,
    },
    Pgc {
        season_id: u64,
        ep_id: Option<u64>,
    },
    Live {
        room_id: u64,
    },
}

/// Lightweight display metadata rendered by `VerticalTabBar`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabMeta {
    pub title: String,
    pub subtitle: String,
    pub cover_url: String,
    pub is_live: bool,
}

impl TabMeta {
    /// Merge non-empty display fields from `incoming`.
    pub fn merge_from(&mut self, incoming: &Self) {
        if !incoming.title.is_empty() {
            self.title = incoming.title.clone();
        }
        if !incoming.subtitle.is_empty() {
            self.subtitle = incoming.subtitle.clone();
        }
        if !incoming.cover_url.is_empty() {
            self.cover_url = incoming.cover_url.clone();
        }
        self.is_live = incoming.is_live;
    }
}

/// Local playback snapshot captured immediately before leaving an active
/// VOD/PGC tab so returning restores the exact position, part/episode, pause
/// state, play queue, and playback speed without repeating cloud resume toasts.
#[derive(Debug, Clone, PartialEq)]
pub struct VodSnapshot {
    pub time_pos: Option<f64>,
    pub at_eof: bool,
    pub cid: Option<u64>,
    pub ep_id: Option<u64>,
    pub paused: bool,
    pub queue: Option<PlayQueue>,
    pub speed: Option<Speed>,
}

impl VodSnapshot {
    /// Safe start position for reloading this snapshot (`0.0` at EOF or when
    /// position is absent/invalid).
    pub fn effective_start_pos(&self) -> f64 {
        if self.at_eof {
            return 0.0;
        }
        self.time_pos
            .filter(|p| p.is_finite() && *p >= 0.0)
            .unwrap_or(0.0)
    }
}

/// Input specification to create or match a tab.
#[derive(Debug, Clone)]
pub struct TabSpec {
    pub key: TabKey,
    pub target: TabTarget,
    pub meta: TabMeta,
}

impl TabSpec {
    /// Build a `TabSpec` from a prepared VOD/PGC payload.
    pub fn from_prepared_vod(prepared: &PreparedVod) -> Self {
        Self::from_vod_content(&prepared.content, prepared.session.cid())
    }

    /// Build a `TabSpec` from `VodContent` and the currently playing `cid`.
    pub fn from_vod_content(content: &VodContent, cid: u64) -> Self {
        match content {
            VodContent::Archive(info) => Self {
                key: TabKey::Archive {
                    bvid: info.bvid.clone(),
                    aid: info.aid,
                },
                target: TabTarget::Archive {
                    bvid: info.bvid.clone(),
                    aid: info.aid,
                    cid: (cid > 0).then_some(cid),
                },
                meta: TabMeta {
                    title: info.title.clone(),
                    subtitle: info.owner_name.clone(),
                    cover_url: info.pic.clone(),
                    is_live: false,
                },
            },
            VodContent::Pgc { season, current } => {
                let cover_url = if !current.cover.is_empty() {
                    current.cover.clone()
                } else {
                    season.cover.clone()
                };
                let subtitle = season
                    .up_info
                    .as_ref()
                    .map(|u| u.name.clone())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| crate::vod::episode_title(current));
                Self {
                    key: TabKey::Pgc {
                        season_id: season.season_id,
                        ep_id: current.ep_id,
                    },
                    target: TabTarget::Pgc {
                        season_id: season.season_id,
                        ep_id: (current.ep_id > 0).then_some(current.ep_id),
                    },
                    meta: TabMeta {
                        title: content.title(),
                        subtitle,
                        cover_url,
                        is_live: false,
                    },
                }
            }
        }
    }

    /// Build a `TabSpec` from a `LiveRoom`.
    pub fn from_live_room(room: &bili_api::LiveRoom) -> Self {
        Self {
            key: TabKey::Live {
                room_id: room.room_id,
            },
            target: TabTarget::Live {
                room_id: room.room_id,
            },
            meta: TabMeta {
                title: if room.title.is_empty() {
                    format!("直播间 {}", room.room_id)
                } else {
                    room.title.clone()
                },
                subtitle: room.uname.clone().unwrap_or_default(),
                cover_url: room.cover.clone(),
                is_live: true,
            },
        }
    }
}

/// One tab stored in [`TabStore`]. Background tabs that have never been
/// activated hold only lightweight metadata (`snapshot == None`,
/// `ever_activated == false`).
#[derive(Debug, Clone)]
pub struct TabEntry {
    pub id: TabId,
    pub key: TabKey,
    pub target: TabTarget,
    pub meta: TabMeta,
    pub snapshot: Option<VodSnapshot>,
    pub ever_activated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenOutcome {
    AlreadyActive(TabId),
    ActivatedExisting {
        id: TabId,
        prev_active: Option<TabId>,
    },
    CreatedAndActivated {
        id: TabId,
        prev_active: Option<TabId>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundOutcome {
    AlreadyExists(TabId),
    CreatedBackground(TabId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplaceOutcome {
    CreatedAndActivated { id: TabId },
    ActivatedExisting { id: TabId, prev_active: TabId },
    ReplacedInPlace(TabId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOutcome {
    NotFound,
    ClosedInactive,
    ClosedActiveSwitchedTo { prev_id: TabId, next_id: TabId },
    ClosedLastTab { prev_id: TabId },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloseBatchOutcome {
    pub removed: usize,
    /// `Some((prev_active, next_active))` when the previously active tab was
    /// among the removed tabs and focus moved to the kept anchor tab.
    pub switched_active: Option<(TabId, TabId)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyncOutcome {
    pub updated: bool,
    pub removed_duplicate: Option<TabId>,
}

/// Ordered tab list enforcing unique [`TabKey`]s and consistent active pointer.
#[derive(Debug, Default)]
pub struct TabStore {
    next_id: u64,
    tabs: Vec<TabEntry>,
    active: Option<TabId>,
}

impl TabStore {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            tabs: Vec::new(),
            active: None,
        }
    }

    fn alloc_id(&mut self) -> TabId {
        let id = TabId(self.next_id.max(1));
        self.next_id = id.0.wrapping_add(1).max(1);
        id
    }

    pub fn tabs(&self) -> &[TabEntry] {
        &self.tabs
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    pub fn active_id(&self) -> Option<TabId> {
        self.active
    }

    pub fn get(&self, id: TabId) -> Option<&TabEntry> {
        self.tabs.iter().find(|t| t.id == id)
    }

    fn get_mut(&mut self, id: TabId) -> Option<&mut TabEntry> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    pub fn find_by_key(&self, key: &TabKey) -> Option<TabId> {
        self.tabs.iter().find(|t| &t.key == key).map(|t| t.id)
    }

    /// Foreground open: deduplicate by `spec.key`. Hits activate the existing
    /// tab without creating a duplicate; misses append at the end and activate.
    pub fn open_foreground(&mut self, spec: TabSpec) -> OpenOutcome {
        if let Some(id) = self.find_by_key(&spec.key) {
            if let Some(entry) = self.get_mut(id) {
                entry.key.merge_from(&spec.key);
                entry.meta.merge_from(&spec.meta);
                entry.ever_activated = true;
            }
            if self.active == Some(id) {
                return OpenOutcome::AlreadyActive(id);
            }
            let prev_active = self.active.replace(id);
            return OpenOutcome::ActivatedExisting { id, prev_active };
        }
        let id = self.alloc_id();
        self.tabs.push(TabEntry {
            id,
            key: spec.key,
            target: spec.target,
            meta: spec.meta,
            snapshot: None,
            ever_activated: true,
        });
        let prev_active = self.active.replace(id);
        OpenOutcome::CreatedAndActivated { id, prev_active }
    }

    /// Background append: deduplicate by `spec.key` without ever changing
    /// `active` or creating playback resources.
    pub fn open_background(&mut self, spec: TabSpec) -> BackgroundOutcome {
        if let Some(id) = self.find_by_key(&spec.key) {
            if let Some(entry) = self.get_mut(id) {
                entry.key.merge_from(&spec.key);
                entry.meta.merge_from(&spec.meta);
            }
            return BackgroundOutcome::AlreadyExists(id);
        }
        let id = self.alloc_id();
        self.tabs.push(TabEntry {
            id,
            key: spec.key,
            target: spec.target,
            meta: spec.meta,
            snapshot: None,
            ever_activated: false,
        });
        BackgroundOutcome::CreatedBackground(id)
    }

    /// Replace the active tab in-place, unless `spec.key` already belongs to
    /// another tab — in which case that existing tab is activated to preserve
    /// deduplication.
    pub fn replace_active(&mut self, spec: TabSpec) -> ReplaceOutcome {
        let Some(active_id) = self.active else {
            let id = match self.open_foreground(spec) {
                OpenOutcome::AlreadyActive(id)
                | OpenOutcome::ActivatedExisting { id, .. }
                | OpenOutcome::CreatedAndActivated { id, .. } => id,
            };
            return ReplaceOutcome::CreatedAndActivated { id };
        };
        if let Some(existing_id) = self.find_by_key(&spec.key)
            && existing_id != active_id
        {
            if let Some(entry) = self.get_mut(existing_id) {
                entry.key.merge_from(&spec.key);
                entry.meta.merge_from(&spec.meta);
                entry.ever_activated = true;
            }
            self.active = Some(existing_id);
            return ReplaceOutcome::ActivatedExisting {
                id: existing_id,
                prev_active: active_id,
            };
        }
        if let Some(entry) = self.get_mut(active_id) {
            entry.key = spec.key;
            entry.target = spec.target;
            entry.meta = spec.meta;
            entry.snapshot = None;
            entry.ever_activated = true;
        }
        ReplaceOutcome::ReplacedInPlace(active_id)
    }

    /// Synchronize an already-loaded tab's content after an in-page switch
    /// (related recommendation, part/episode switch, autoplay). If another tab
    /// already holds the new `key`, that duplicate is removed so uniqueness
    /// always holds.
    pub fn sync_content(
        &mut self,
        id: TabId,
        key: TabKey,
        target: TabTarget,
        meta: TabMeta,
    ) -> SyncOutcome {
        let Some(idx) = self.index_of(id) else {
            return SyncOutcome {
                updated: false,
                removed_duplicate: None,
            };
        };
        let dup_id = self
            .tabs
            .iter()
            .find(|t| t.id != id && t.key == key)
            .map(|t| t.id);
        let entry = &mut self.tabs[idx];
        entry.key = key;
        entry.target = target;
        entry.meta = meta;
        entry.snapshot = None;
        entry.ever_activated = true;
        if let Some(dup) = dup_id {
            self.tabs.retain(|t| t.id != dup);
            if self.active == Some(dup) {
                self.active = Some(id);
            }
        }
        SyncOutcome {
            updated: true,
            removed_duplicate: dup_id,
        }
    }

    /// Update only a tab's title (e.g. 30 s live room refresh). Returns `true`
    /// when the title actually changed.
    pub fn update_title(&mut self, id: TabId, title: String) -> bool {
        let Some(entry) = self.get_mut(id) else {
            return false;
        };
        if title.is_empty() || entry.meta.title == title {
            return false;
        }
        entry.meta.title = title;
        true
    }

    pub fn set_snapshot(&mut self, id: TabId, snapshot: Option<VodSnapshot>) {
        if let Some(entry) = self.get_mut(id) {
            entry.snapshot = snapshot;
        }
    }

    pub fn snapshot(&self, id: TabId) -> Option<&VodSnapshot> {
        self.get(id).and_then(|t| t.snapshot.as_ref())
    }

    /// Set active selection to `id` if present (used on sidebar activation and
    /// rollback when an async switch fails while the previous tab stays loaded).
    pub fn force_set_active(&mut self, id: TabId) -> bool {
        if self.index_of(id).is_none() {
            return false;
        }
        self.active = Some(id);
        true
    }

    /// Cycle to the next tab (wrapping around). Returns `Some((prev, next))`
    /// when more than one tab exists.
    pub fn activate_next(&mut self) -> Option<(TabId, TabId)> {
        if self.tabs.len() <= 1 {
            return None;
        }
        let cur = self.active.and_then(|id| self.index_of(id)).unwrap_or(0);
        let prev_id = self.tabs[cur].id;
        let next_idx = (cur + 1) % self.tabs.len();
        let next_id = self.tabs[next_idx].id;
        self.active = Some(next_id);
        Some((prev_id, next_id))
    }

    /// Cycle to the previous tab (wrapping around). Returns `Some((prev, next))`
    /// when more than one tab exists.
    pub fn activate_prev(&mut self) -> Option<(TabId, TabId)> {
        if self.tabs.len() <= 1 {
            return None;
        }
        let cur = self.active.and_then(|id| self.index_of(id)).unwrap_or(0);
        let prev_id = self.tabs[cur].id;
        let next_idx = if cur == 0 {
            self.tabs.len() - 1
        } else {
            cur - 1
        };
        let next_id = self.tabs[next_idx].id;
        self.active = Some(next_id);
        Some((prev_id, next_id))
    }

    /// Close tab `id`. Closing the active tab selects the next tab below it
    /// (same index after removal), or the new last tab if it was at the end.
    pub fn close(&mut self, id: TabId) -> CloseOutcome {
        let Some(idx) = self.index_of(id) else {
            return CloseOutcome::NotFound;
        };
        self.tabs.remove(idx);
        if self.active != Some(id) {
            return CloseOutcome::ClosedInactive;
        }
        if self.tabs.is_empty() {
            self.active = None;
            return CloseOutcome::ClosedLastTab { prev_id: id };
        }
        let next_idx = idx.min(self.tabs.len() - 1);
        let next_id = self.tabs[next_idx].id;
        self.active = Some(next_id);
        CloseOutcome::ClosedActiveSwitchedTo {
            prev_id: id,
            next_id,
        }
    }

    /// Close every tab except `keep_id`. If the active tab was removed,
    /// `keep_id` becomes active.
    pub fn close_others(&mut self, keep_id: TabId) -> CloseBatchOutcome {
        if self.index_of(keep_id).is_none() {
            return CloseBatchOutcome {
                removed: 0,
                switched_active: None,
            };
        }
        let before = self.tabs.len();
        let prev_active = self.active;
        self.tabs.retain(|t| t.id == keep_id);
        let removed = before.saturating_sub(self.tabs.len());
        let switched_active = match prev_active {
            Some(prev) if prev != keep_id => {
                self.active = Some(keep_id);
                Some((prev, keep_id))
            }
            None => {
                self.active = Some(keep_id);
                None
            }
            _ => None,
        };
        CloseBatchOutcome {
            removed,
            switched_active,
        }
    }

    /// Close every tab positioned below `anchor_id`. If the active tab was
    /// below `anchor_id`, `anchor_id` becomes active.
    pub fn close_below(&mut self, anchor_id: TabId) -> CloseBatchOutcome {
        let Some(idx) = self.index_of(anchor_id) else {
            return CloseBatchOutcome {
                removed: 0,
                switched_active: None,
            };
        };
        let keep_len = idx + 1;
        if keep_len >= self.tabs.len() {
            return CloseBatchOutcome {
                removed: 0,
                switched_active: None,
            };
        }
        let prev_active = self.active;
        let removed = self.tabs.len() - keep_len;
        self.tabs.truncate(keep_len);
        let active_removed = prev_active.is_some_and(|a| self.index_of(a).is_none());
        let switched_active = if active_removed {
            self.active = Some(anchor_id);
            prev_active.map(|prev| (prev, anchor_id))
        } else {
            None
        };
        CloseBatchOutcome {
            removed,
            switched_active,
        }
    }
}

/// Window-level tab shortcuts intercepted in the Capture phase of
/// `PlayerWindow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabShortcut {
    ToggleSidebar,
    CloseActive,
    NextTab,
    PrevTab,
}

/// Match the configured player tab shortcuts (defaults: `Ctrl+B`, `Ctrl+W`,
/// `Ctrl+Tab`, `Ctrl+Shift+Tab` including `ISO_Left_Tab`), ignoring lock
/// modifiers (CapsLock / NumLock).
#[cfg(test)]
pub fn match_player_tab_shortcut(key: gdk::Key, mods: gdk::ModifierType) -> Option<TabShortcut> {
    crate::shortcuts::with(|s| match_player_tab_shortcut_with(s, key, mods))
}

pub fn match_player_tab_shortcut_with(
    settings: &crate::shortcuts::ShortcutSettings,
    key: gdk::Key,
    mods: gdk::ModifierType,
) -> Option<TabShortcut> {
    use crate::shortcuts::ShortcutAction;
    match settings.match_action(key, mods)? {
        ShortcutAction::ToggleTabSidebar => Some(TabShortcut::ToggleSidebar),
        ShortcutAction::CloseTab => Some(TabShortcut::CloseActive),
        ShortcutAction::NextTab => Some(TabShortcut::NextTab),
        ShortcutAction::PrevTab => Some(TabShortcut::PrevTab),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn archive_spec(bvid: &str, aid: u64, title: &str) -> TabSpec {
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
                cover_url: format!("https://example.test/{bvid}.jpg"),
                is_live: false,
            },
        }
    }

    fn pgc_spec(season_id: u64, ep_id: Option<u64>, title: &str) -> TabSpec {
        TabSpec {
            key: TabKey::Pgc {
                season_id,
                ep_id: ep_id.unwrap_or(0),
            },
            target: TabTarget::Pgc { season_id, ep_id },
            meta: TabMeta {
                title: title.to_owned(),
                subtitle: "PGC".to_owned(),
                cover_url: String::new(),
                is_live: false,
            },
        }
    }

    fn live_spec(room_id: u64, title: &str) -> TabSpec {
        TabSpec {
            key: TabKey::Live { room_id },
            target: TabTarget::Live { room_id },
            meta: TabMeta {
                title: title.to_owned(),
                subtitle: "Streamer".to_owned(),
                cover_url: String::new(),
                is_live: true,
            },
        }
    }

    #[test]
    fn tab_key_deduplicates_archive_pgc_and_live() {
        let bv_only = TabKey::Archive {
            bvid: "BV1aa".into(),
            aid: 0,
        };
        let bv_and_aid = TabKey::Archive {
            bvid: "BV1aa".into(),
            aid: 42,
        };
        let aid_only = TabKey::Archive {
            bvid: String::new(),
            aid: 42,
        };
        let other = TabKey::Archive {
            bvid: "BV1bb".into(),
            aid: 42,
        };
        assert_eq!(bv_only, bv_and_aid);
        assert_eq!(bv_and_aid, aid_only);
        assert_ne!(bv_and_aid, other, "both non-empty bvid takes precedence");
        assert_ne!(bv_only, aid_only, "no shared identifier");
        let pgc_season = TabKey::Pgc {
            season_id: 7,
            ep_id: 0,
        };
        let pgc_both = TabKey::Pgc {
            season_id: 7,
            ep_id: 7001,
        };
        let pgc_ep_only = TabKey::Pgc {
            season_id: 0,
            ep_id: 7001,
        };
        let pgc_other_season = TabKey::Pgc {
            season_id: 8,
            ep_id: 7001,
        };
        assert_eq!(pgc_season, pgc_both);
        assert_eq!(pgc_both, pgc_ep_only);
        assert_ne!(
            pgc_both, pgc_other_season,
            "both non-zero season_id takes precedence"
        );
        assert_ne!(pgc_season, pgc_ep_only, "no shared PGC identifier");
        assert_ne!(pgc_season, TabKey::Live { room_id: 7 });
        assert_eq!(TabKey::Live { room_id: 99 }, TabKey::Live { room_id: 99 });

        let mut merged_pgc = pgc_ep_only.clone();
        merged_pgc.merge_from(&pgc_both);
        assert_eq!(merged_pgc, pgc_season);
        assert_eq!(merged_pgc, pgc_ep_only);
    }

    #[test]
    fn foreground_open_deduplicates_and_activates_existing() {
        let mut store = TabStore::new();
        let a = match store.open_foreground(archive_spec("BV1a", 1, "A")) {
            OpenOutcome::CreatedAndActivated {
                id,
                prev_active: None,
            } => id,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(
            store.open_foreground(archive_spec("BV1a", 1, "A updated")),
            OpenOutcome::AlreadyActive(a)
        );
        assert_eq!(store.len(), 1);
        assert_eq!(store.get(a).unwrap().meta.title, "A updated");

        let b = match store.open_foreground(live_spec(100, "Live B")) {
            OpenOutcome::CreatedAndActivated {
                id,
                prev_active: Some(prev),
            } => {
                assert_eq!(prev, a);
                id
            }
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(store.active_id(), Some(b));

        // Opening A again via aid-only key deduplicates and activates A.
        assert_eq!(
            store.open_foreground(archive_spec("", 1, "A3")),
            OpenOutcome::ActivatedExisting {
                id: a,
                prev_active: Some(b),
            }
        );
        assert_eq!(store.len(), 2);
        assert_eq!(store.active_id(), Some(a));
    }

    #[test]
    fn background_open_never_changes_active_or_duplicates() {
        let mut store = TabStore::new();
        let OpenOutcome::CreatedAndActivated { id: a, .. } =
            store.open_foreground(archive_spec("BV1a", 1, "A"))
        else {
            panic!("expected created");
        };
        let BackgroundOutcome::CreatedBackground(b) =
            store.open_background(pgc_spec(50, Some(5001), "PGC B"))
        else {
            panic!("expected created background");
        };
        assert_eq!(store.active_id(), Some(a));
        assert!(!store.get(b).unwrap().ever_activated);
        assert!(store.get(b).unwrap().snapshot.is_none());

        // Duplicate background open for another episode of the same PGC season.
        assert_eq!(
            store.open_background(pgc_spec(50, Some(5002), "PGC B Ep2")),
            BackgroundOutcome::AlreadyExists(b)
        );
        assert_eq!(store.len(), 2);
        assert_eq!(store.active_id(), Some(a));
        assert_eq!(store.get(b).unwrap().meta.title, "PGC B Ep2");
    }

    #[test]
    fn replace_active_updates_in_place_or_dedups_to_other_tab() {
        let mut store = TabStore::new();
        let OpenOutcome::CreatedAndActivated { id: a, .. } =
            store.open_foreground(archive_spec("BV1a", 1, "A"))
        else {
            panic!("expected created");
        };
        let BackgroundOutcome::CreatedBackground(b) =
            store.open_background(archive_spec("BV1b", 2, "B"))
        else {
            panic!("expected background");
        };
        store.set_snapshot(
            a,
            Some(VodSnapshot {
                time_pos: Some(42.0),
                at_eof: false,
                cid: Some(11),
                ep_id: None,
                paused: true,
                queue: None,
                speed: Some(Speed::from_index(3)),
            }),
        );
        // Replace active with brand-new archive C.
        assert_eq!(
            store.replace_active(archive_spec("BV1c", 3, "C")),
            ReplaceOutcome::ReplacedInPlace(a)
        );
        assert_eq!(store.len(), 2);
        assert_eq!(store.get(a).unwrap().meta.title, "C");
        assert!(store.snapshot(a).is_none(), "snapshot cleared on replace");

        // Replace active with already-open tab B -> activates B instead of duplicating.
        assert_eq!(
            store.replace_active(archive_spec("BV1b", 2, "B2")),
            ReplaceOutcome::ActivatedExisting {
                id: b,
                prev_active: a,
            }
        );
        assert_eq!(store.len(), 2);
        assert_eq!(store.active_id(), Some(b));
    }

    #[test]
    fn sync_content_updates_and_removes_duplicates() {
        let mut store = TabStore::new();
        let OpenOutcome::CreatedAndActivated { id: a, .. } =
            store.open_foreground(archive_spec("BV1a", 1, "A"))
        else {
            panic!("expected created");
        };
        let BackgroundOutcome::CreatedBackground(b) =
            store.open_background(archive_spec("BV1b", 2, "B"))
        else {
            panic!("expected background");
        };
        let out = store.sync_content(
            a,
            TabKey::Archive {
                bvid: "BV1b".into(),
                aid: 2,
            },
            TabTarget::Archive {
                bvid: "BV1b".into(),
                aid: 2,
                cid: Some(200),
            },
            TabMeta {
                title: "B synced".into(),
                subtitle: "UP B".into(),
                cover_url: String::new(),
                is_live: false,
            },
        );
        assert_eq!(
            out,
            SyncOutcome {
                updated: true,
                removed_duplicate: Some(b),
            }
        );
        assert_eq!(store.len(), 1);
        assert_eq!(store.active_id(), Some(a));
        assert_eq!(store.get(a).unwrap().meta.title, "B synced");

        // Canonicalizing a short live room_id to an already-open long room_id
        // updates target/key and deduplicates cleanly.
        let BackgroundOutcome::CreatedBackground(short_live) =
            store.open_background(live_spec(101, "Short"))
        else {
            panic!("expected short live");
        };
        let BackgroundOutcome::CreatedBackground(long_live) =
            store.open_background(live_spec(23929781, "Long"))
        else {
            panic!("expected long live");
        };
        let canonical = store.sync_content(
            short_live,
            TabKey::Live { room_id: 23929781 },
            TabTarget::Live { room_id: 23929781 },
            TabMeta {
                title: "Canonical".into(),
                subtitle: "Streamer".into(),
                cover_url: String::new(),
                is_live: true,
            },
        );
        assert_eq!(
            canonical,
            SyncOutcome {
                updated: true,
                removed_duplicate: Some(long_live),
            }
        );
        assert_eq!(
            store.get(short_live).unwrap().target,
            TabTarget::Live { room_id: 23929781 }
        );

        // Resolving an ep_id-only PGC tab to a canonical season_id updates its
        // target/key and deduplicates against an existing season tab.
        let BackgroundOutcome::CreatedBackground(pgc_season_tab) =
            store.open_background(pgc_spec(77, None, "Season 77"))
        else {
            panic!("expected season tab");
        };
        let BackgroundOutcome::CreatedBackground(pgc_ep_tab) =
            store.open_background(pgc_spec(0, Some(7701), "Ep 7701"))
        else {
            panic!("expected ep-only tab");
        };
        let pgc_sync = store.sync_content(
            pgc_ep_tab,
            TabKey::Pgc {
                season_id: 77,
                ep_id: 7701,
            },
            TabTarget::Pgc {
                season_id: 77,
                ep_id: Some(7701),
            },
            TabMeta {
                title: "Season 77 Ep 1".into(),
                subtitle: "PGC".into(),
                cover_url: String::new(),
                is_live: false,
            },
        );
        assert_eq!(
            pgc_sync,
            SyncOutcome {
                updated: true,
                removed_duplicate: Some(pgc_season_tab),
            }
        );
        assert_eq!(
            store.get(pgc_ep_tab).unwrap().target,
            TabTarget::Pgc {
                season_id: 77,
                ep_id: Some(7701),
            }
        );

        // Resolving an aid-only archive tab populates canonical bvid and
        // deduplicates against an already-open bvid tab.
        let BackgroundOutcome::CreatedBackground(bv_tab) =
            store.open_background(archive_spec("BV1canonical", 0, "BV tab"))
        else {
            panic!("expected bv tab");
        };
        let BackgroundOutcome::CreatedBackground(aid_tab) =
            store.open_background(archive_spec("", 999, "av999"))
        else {
            panic!("expected aid tab");
        };
        assert_eq!(
            store.get(aid_tab).unwrap().target,
            TabTarget::Archive {
                bvid: String::new(),
                aid: 999,
                cid: None,
            }
        );
        let aid_sync = store.sync_content(
            aid_tab,
            TabKey::Archive {
                bvid: "BV1canonical".into(),
                aid: 999,
            },
            TabTarget::Archive {
                bvid: "BV1canonical".into(),
                aid: 999,
                cid: Some(888),
            },
            TabMeta {
                title: "Resolved Title".into(),
                subtitle: "UP".into(),
                cover_url: String::new(),
                is_live: false,
            },
        );
        assert_eq!(
            aid_sync,
            SyncOutcome {
                updated: true,
                removed_duplicate: Some(bv_tab),
            }
        );
        assert_eq!(
            store.get(aid_tab).unwrap().target,
            TabTarget::Archive {
                bvid: "BV1canonical".into(),
                aid: 999,
                cid: Some(888),
            }
        );
    }

    #[test]
    fn activate_cycle_and_close_semantics() {
        let mut store = TabStore::new();
        let OpenOutcome::CreatedAndActivated { id: a, .. } =
            store.open_foreground(archive_spec("BV1a", 1, "A"))
        else {
            panic!("created");
        };
        assert_eq!(store.activate_next(), None);
        assert_eq!(store.activate_prev(), None);

        let BackgroundOutcome::CreatedBackground(b) =
            store.open_background(archive_spec("BV1b", 2, "B"))
        else {
            panic!("bg");
        };
        let BackgroundOutcome::CreatedBackground(c) = store.open_background(live_spec(300, "C"))
        else {
            panic!("bg");
        };

        assert_eq!(store.activate_next(), Some((a, b)));
        assert_eq!(store.activate_next(), Some((b, c)));
        assert_eq!(store.activate_next(), Some((c, a)));
        assert_eq!(store.activate_prev(), Some((a, c)));
        assert_eq!(store.activate_prev(), Some((c, b)));

        // Close inactive tab A -> active B untouched.
        assert_eq!(store.close(a), CloseOutcome::ClosedInactive);
        assert_eq!(store.active_id(), Some(b));

        // Close active tab B (at index 0) -> switches to C (below).
        assert_eq!(
            store.close(b),
            CloseOutcome::ClosedActiveSwitchedTo {
                prev_id: b,
                next_id: c,
            }
        );
        assert_eq!(store.active_id(), Some(c));

        // Close last tab C -> empty store.
        assert_eq!(store.close(c), CloseOutcome::ClosedLastTab { prev_id: c });
        assert!(store.is_empty());
        assert_eq!(store.active_id(), None);
    }

    #[test]
    fn closing_last_item_when_active_selects_new_end() {
        let mut store = TabStore::new();
        let OpenOutcome::CreatedAndActivated { id: a, .. } =
            store.open_foreground(archive_spec("BV1a", 1, "A"))
        else {
            panic!("created");
        };
        let OpenOutcome::CreatedAndActivated { id: b, .. } =
            store.open_foreground(archive_spec("BV1b", 2, "B"))
        else {
            panic!("created");
        };
        assert_eq!(
            store.close(b),
            CloseOutcome::ClosedActiveSwitchedTo {
                prev_id: b,
                next_id: a,
            }
        );
        assert_eq!(store.active_id(), Some(a));
    }

    #[test]
    fn close_others_and_close_below() {
        let mut store = TabStore::new();
        let OpenOutcome::CreatedAndActivated { id: a, .. } =
            store.open_foreground(archive_spec("BV1a", 1, "A"))
        else {
            panic!("a");
        };
        let BackgroundOutcome::CreatedBackground(b) =
            store.open_background(archive_spec("BV1b", 2, "B"))
        else {
            panic!("b");
        };
        let BackgroundOutcome::CreatedBackground(_c) =
            store.open_background(archive_spec("BV1c", 3, "C"))
        else {
            panic!("c");
        };
        let OpenOutcome::CreatedAndActivated { id: d, .. } =
            store.open_foreground(archive_spec("BV1d", 4, "D"))
        else {
            panic!("d");
        };

        // Close below B while D is active -> removes C & D, switches active to B.
        assert_eq!(
            store.close_below(b),
            CloseBatchOutcome {
                removed: 2,
                switched_active: Some((d, b)),
            }
        );
        assert_eq!(store.len(), 2);
        assert_eq!(store.active_id(), Some(b));

        // Close others keeping A while B is active -> removes B, switches active to A.
        assert_eq!(
            store.close_others(a),
            CloseBatchOutcome {
                removed: 1,
                switched_active: Some((b, a)),
            }
        );
        assert_eq!(store.len(), 1);
        assert_eq!(store.active_id(), Some(a));
    }

    #[test]
    fn snapshot_effective_start_pos_handles_eof_and_bounds() {
        let playing = VodSnapshot {
            time_pos: Some(123.5),
            at_eof: false,
            cid: Some(9),
            ep_id: None,
            paused: false,
            queue: None,
            speed: None,
        };
        assert_eq!(playing.effective_start_pos(), 123.5);

        let eof = VodSnapshot {
            at_eof: true,
            ..playing.clone()
        };
        assert_eq!(eof.effective_start_pos(), 0.0);

        let bad = VodSnapshot {
            time_pos: Some(f64::NAN),
            ..playing
        };
        assert_eq!(bad.effective_start_pos(), 0.0);
    }

    #[test]
    fn shortcuts_match_with_locks_and_iso_left_tab() {
        let ctrl = gdk::ModifierType::CONTROL_MASK;
        let shift = gdk::ModifierType::SHIFT_MASK;
        let lock = gdk::ModifierType::LOCK_MASK;
        let alt = gdk::ModifierType::ALT_MASK;

        assert_eq!(
            match_player_tab_shortcut(gdk::Key::b, ctrl),
            Some(TabShortcut::ToggleSidebar)
        );
        assert_eq!(
            match_player_tab_shortcut(gdk::Key::B, ctrl | lock),
            Some(TabShortcut::ToggleSidebar)
        );
        assert_eq!(
            match_player_tab_shortcut(gdk::Key::w, ctrl),
            Some(TabShortcut::CloseActive)
        );
        assert_eq!(
            match_player_tab_shortcut(gdk::Key::W, ctrl | lock),
            Some(TabShortcut::CloseActive)
        );
        assert_eq!(
            match_player_tab_shortcut(gdk::Key::Tab, ctrl),
            Some(TabShortcut::NextTab)
        );
        assert_eq!(
            match_player_tab_shortcut(gdk::Key::Tab, ctrl | shift),
            Some(TabShortcut::PrevTab)
        );
        assert_eq!(
            match_player_tab_shortcut(gdk::Key::ISO_Left_Tab, ctrl | shift),
            Some(TabShortcut::PrevTab)
        );
        assert_eq!(
            match_player_tab_shortcut(gdk::Key::ISO_Left_Tab, ctrl),
            Some(TabShortcut::PrevTab)
        );
        // Reject bare keys or extra modifiers.
        assert_eq!(
            match_player_tab_shortcut(gdk::Key::b, gdk::ModifierType::empty()),
            None
        );
        assert_eq!(match_player_tab_shortcut(gdk::Key::w, ctrl | shift), None);
        assert_eq!(match_player_tab_shortcut(gdk::Key::Tab, ctrl | alt), None);

        // Custom binding via ShortcutSettings.
        let mut custom = crate::shortcuts::ShortcutSettings::default();
        let alt_w = crate::shortcuts::KeyChord::normalize(gdk::Key::w, alt).unwrap();
        custom.set_binding(crate::shortcuts::ShortcutAction::CloseTab, Some(alt_w));
        crate::shortcuts::with_test_settings(custom, || {
            assert_eq!(
                match_player_tab_shortcut(gdk::Key::w, alt),
                Some(TabShortcut::CloseActive)
            );
            assert_eq!(match_player_tab_shortcut(gdk::Key::w, ctrl), None);
        });
    }
}
