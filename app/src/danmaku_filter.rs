//! VOD danmaku block rules: the local rule file (the list that takes
//! effect; the cloud list is only a backup), de-duplication, merging a
//! cloud list in, and [`BlockEditor`], which applies edits to the page's
//! [`DanmakuLayer`] and mirrors them to the cloud. No widgets are built
//! here.
//!
//! The file is `danmaku_filter.json` in the config directory, written
//! atomically with mode 0600. A missing or corrupt file reads as no rules.
//! Rule contents are never logged. Contract:

use std::cell::{Cell, RefCell};
use std::fs::OpenOptions;
use std::future::Future;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};

use bili_api::{Client, DmFilterKind, DmFilterRule};
use danmaku::{FilterRule, FilterRules, RuleKind};
use gtk4::glib;
use gtk4::prelude::*;
use serde::{Deserialize, Serialize};

use crate::danmaku_layer::DanmakuLayer;
use crate::danmaku_settings::{BLOCK_LEVEL_MAX, DanmakuSettings};
use crate::runtime;

const FILE_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Keyword,
    Regex,
    User,
}

impl From<BlockKind> for RuleKind {
    fn from(kind: BlockKind) -> Self {
        match kind {
            BlockKind::Keyword => RuleKind::Keyword,
            BlockKind::Regex => RuleKind::Regex,
            BlockKind::User => RuleKind::User,
        }
    }
}

impl From<DmFilterKind> for BlockKind {
    fn from(kind: DmFilterKind) -> Self {
        match kind {
            DmFilterKind::Keyword => BlockKind::Keyword,
            DmFilterKind::Regex => BlockKind::Regex,
            DmFilterKind::User => BlockKind::User,
        }
    }
}

impl From<BlockKind> for DmFilterKind {
    fn from(kind: BlockKind) -> Self {
        match kind {
            BlockKind::Keyword => DmFilterKind::Keyword,
            BlockKind::Regex => DmFilterKind::Regex,
            BlockKind::User => DmFilterKind::User,
        }
    }
}

/// One stored rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockRule {
    pub kind: BlockKind,
    /// Keyword, regex source (`/body/flags` or bare), or sender `midHash`.
    pub filter: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    /// Cloud rule id; 0 = not uploaded.
    #[serde(default)]
    pub cloud_id: i64,
    /// User rules: the comment text it was added from (display only).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

const fn default_enabled() -> bool {
    true
}

impl BlockRule {
    pub fn new(kind: BlockKind, filter: impl Into<String>) -> Self {
        Self {
            kind,
            filter: filter.into(),
            enabled: true,
            cloud_id: 0,
            note: String::new(),
        }
    }

    /// Whether this rule has the de-duplication key `kind + filter`
    /// (keywords compared case-insensitively).
    pub fn same_key(&self, kind: BlockKind, filter: &str) -> bool {
        self.kind == kind
            && match kind {
                BlockKind::Keyword => self.filter.to_lowercase() == filter.to_lowercase(),
                BlockKind::Regex | BlockKind::User => self.filter == filter,
            }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct RuleFile {
    #[serde(default = "default_version")]
    version: u32,
    #[serde(default)]
    rules: Vec<BlockRule>,
}

const fn default_version() -> u32 {
    FILE_VERSION
}

pub fn rules_path() -> PathBuf {
    crate::config::config_dir().join("danmaku_filter.json")
}

/// Missing or corrupt file → no rules. Empty filters and duplicate keys
/// (first one kept) are dropped.
pub fn load(path: &Path) -> Vec<BlockRule> {
    let raw = match std::fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(_) => {
            tracing::warn!("danmaku block rules unreadable; using none");
            return Vec::new();
        }
    };
    let file: RuleFile = match serde_json::from_str(&raw) {
        Ok(file) => file,
        Err(_) => {
            tracing::warn!("danmaku block rules invalid; using none");
            return Vec::new();
        }
    };
    let mut rules: Vec<BlockRule> = Vec::with_capacity(file.rules.len());
    for rule in file.rules {
        if rule.filter.is_empty() || rules.iter().any(|r| r.same_key(rule.kind, &rule.filter)) {
            continue;
        }
        rules.push(rule);
    }
    tracing::debug!(n = rules.len(), "danmaku block rules loaded");
    rules
}

pub fn save(path: &Path, rules: &[BlockRule]) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty())
        && !dir.exists()
    {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    let file = RuleFile {
        version: FILE_VERSION,
        rules: rules.to_vec(),
    };
    let tmp = path.with_extension("json.tmp");
    let _ = std::fs::remove_file(&tmp);
    let body = serde_json::to_vec(&file).map_err(std::io::Error::other)?;
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(&body)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddOutcome {
    /// Appended at this index.
    Added(usize),
    /// A rule with the same key exists (toast 「已存在」).
    Exists,
    /// Empty filter; nothing added.
    Empty,
}

/// Appends `rule` unless its key is already present.
pub fn add(rules: &mut Vec<BlockRule>, rule: BlockRule) -> AddOutcome {
    if rule.filter.is_empty() {
        return AddOutcome::Empty;
    }
    if rules.iter().any(|r| r.same_key(rule.kind, &rule.filter)) {
        return AddOutcome::Exists;
    }
    rules.push(rule);
    AddOutcome::Added(rules.len() - 1)
}

/// Removes the rule with this key and returns it (its `cloud_id` tells the
/// caller whether to delete it in the cloud too).
pub fn remove(rules: &mut Vec<BlockRule>, kind: BlockKind, filter: &str) -> Option<BlockRule> {
    let i = rules.iter().position(|r| r.same_key(kind, filter))?;
    Some(rules.remove(i))
}

/// A late cloud `add` reply: records `id` on the rule if it still exists
/// and has no other cloud id yet. `false` when the rule was removed
/// meanwhile, or already carries a different id (removed and added again
/// while both uploads were in flight, or merged by a sync): the caller
/// deletes `id` in the cloud so no orphan copy stays there.
pub fn set_cloud_id(rules: &mut [BlockRule], kind: BlockKind, filter: &str, id: i64) -> bool {
    match rules.iter_mut().find(|r| r.same_key(kind, filter)) {
        Some(rule) if rule.cloud_id == 0 || rule.cloud_id == id => {
            rule.cloud_id = id;
            true
        }
        _ => false,
    }
}

/// Merges a cloud list (「从云端同步」): a rule with an existing key only
/// updates that rule's `cloud_id`; others are appended enabled. Returns
/// the number appended.
pub fn merge_cloud(rules: &mut Vec<BlockRule>, cloud: &[DmFilterRule]) -> usize {
    let mut added = 0;
    for c in cloud {
        let kind = BlockKind::from(c.kind);
        if c.filter.is_empty() {
            continue;
        }
        if let Some(local) = rules.iter_mut().find(|r| r.same_key(kind, &c.filter)) {
            local.cloud_id = c.id;
            continue;
        }
        rules.push(BlockRule {
            cloud_id: c.id,
            ..BlockRule::new(kind, c.filter.clone())
        });
        added += 1;
    }
    added
}

/// Rules plus the settings' type switches and level, for
/// [`danmaku::CompiledFilter::new`].
pub fn filter_rules(rules: &[BlockRule], settings: &DanmakuSettings) -> FilterRules {
    FilterRules {
        rules: rules
            .iter()
            .map(|r| FilterRule {
                kind: r.kind.into(),
                filter: r.filter.clone(),
                enabled: r.enabled,
            })
            .collect(),
        types: settings.block_types(),
        level: settings.block_level.min(BLOCK_LEVEL_MAX),
    }
}

/// A cloud write or read failed: the shared login / csrf / rate-limit
/// texts, else `fallback`.
fn cloud_error_text(e: &bili_api::Error, fallback: &'static str) -> &'static str {
    crate::interact::common_error_text(e).unwrap_or(fallback)
}

fn sync_error_reason(error: Option<&bili_api::Error>) -> &'static str {
    match error {
        Some(
            e @ (bili_api::Error::NotLoggedIn
            | bili_api::Error::CsrfInvalid { .. }
            | bili_api::Error::RateLimited { .. }),
        ) => cloud_error_text(e, "网络错误"),
        _ => "网络错误",
    }
}

/// Text after a successful 「从云端同步」.
pub fn synced_text(added: usize) -> String {
    format!("已同步 {added} 条")
}

/// Change listener registered with [`BlockEditor::subscribe`].
pub type Listener = dyn Fn();

/// Edits the page's block rules: every change is saved to the rule file
/// and handed to the [`DanmakuLayer`] at once (it re-lays out when what
/// matches changed); when logged in, adds and deletes are mirrored to the
/// cloud afterwards. A cloud failure toasts once and leaves the local
/// change in place. Main thread only.
pub struct BlockEditor {
    layer: Weak<DanmakuLayer>,
    client: Option<Client>,
    /// Any widget of the page: toasts go to the window's overlay above it.
    anchor: glib::WeakRef<gtk4::Widget>,
    syncing: Cell<bool>,
    sync_error: RefCell<Option<String>>,
    /// Cleared by [`Self::teardown`]: late cloud replies are dropped.
    alive: Cell<bool>,
    listeners: RefCell<Vec<Weak<Listener>>>,
}

impl BlockEditor {
    pub fn new(layer: &Rc<DanmakuLayer>, anchor: &gtk4::Widget) -> Rc<Self> {
        let weak_anchor = glib::WeakRef::new();
        weak_anchor.set(Some(anchor));
        Rc::new(Self {
            layer: Rc::downgrade(layer),
            client: layer.client(),
            anchor: weak_anchor,
            syncing: Cell::new(false),
            sync_error: RefCell::new(None),
            alive: Cell::new(true),
            listeners: RefCell::new(Vec::new()),
        })
    }

    /// The rules in effect (empty once the page is gone).
    pub fn rules(&self) -> Vec<BlockRule> {
        self.layer
            .upgrade()
            .map(|l| l.block_rules())
            .unwrap_or_default()
    }

    /// Cloud writes and 「从云端同步」 are possible (a session with `bili_jct`).
    pub fn logged_in(&self) -> bool {
        self.client
            .as_ref()
            .is_some_and(|c| c.has_cookie("bili_jct") && c.has_cookie("SESSDATA"))
    }

    pub fn syncing(&self) -> bool {
        self.syncing.get()
    }

    pub fn sync_error(&self) -> Option<String> {
        self.sync_error.borrow().clone()
    }

    #[cfg(test)]
    pub(crate) fn set_sync_state_for_test(&self, syncing: bool, error: Option<&str>) {
        self.syncing.set(syncing);
        *self.sync_error.borrow_mut() = error.map(str::to_owned);
        self.notify();
    }

    /// `f` runs after every change of the rules or the sync state while
    /// the caller keeps it (only a weak reference is held).
    pub fn subscribe(&self, f: &Rc<Listener>) {
        let mut l = self.listeners.borrow_mut();
        l.retain(|w| w.strong_count() > 0);
        l.push(Rc::downgrade(f));
    }

    pub fn teardown(&self) {
        self.alive.set(false);
        self.listeners.borrow_mut().clear();
    }

    /// Adds `rule` locally (saved, applied), then to the cloud when logged
    /// in. The caller toasts [`AddOutcome::Exists`].
    pub fn add(self: &Rc<Self>, rule: BlockRule) -> AddOutcome {
        let kind = rule.kind;
        let filter = rule.filter.clone();
        let Some(outcome) = self.edit(|rules| add(rules, rule)) else {
            return AddOutcome::Empty;
        };
        tracing::debug!(kind = ?kind, outcome = ?outcome, "danmaku block rule add");
        if matches!(outcome, AddOutcome::Added(_)) && self.logged_in() {
            self.cloud_add(kind, filter);
        }
        outcome
    }

    /// Removes the rule locally, then from the cloud when it has a cloud id
    /// and the session is logged in.
    pub fn remove(self: &Rc<Self>, kind: BlockKind, filter: &str) {
        let removed = self.edit(|rules| remove(rules, kind, filter)).flatten();
        tracing::debug!(kind = ?kind, found = removed.is_some(), "danmaku block rule remove");
        if let Some(rule) = removed
            && rule.cloud_id > 0
            && self.logged_in()
        {
            self.cloud_del(rule.cloud_id, true);
        }
    }

    pub fn remove_with_undo(self: &Rc<Self>, kind: BlockKind, filter: &str) {
        let Some(overlay) = self.toast_overlay() else {
            self.remove(kind, filter);
            return;
        };
        let index = self
            .rules()
            .iter()
            .position(|rule| rule.same_key(kind, filter))
            .unwrap_or(0);
        let Some(rule) = self.edit(|rules| remove(rules, kind, filter)).flatten() else {
            return;
        };
        let editor = Rc::downgrade(self);
        let saved = rule.clone();
        let on_undo = move || {
            if let Some(editor) = editor.upgrade() {
                editor.edit(|rules| {
                    if !rules.iter().any(|r| r.same_key(saved.kind, &saved.filter)) {
                        rules.insert(index.min(rules.len()), saved);
                    }
                });
            }
        };
        let client = self.client.clone().filter(|_| self.logged_in());
        let overlay_weak = overlay.downgrade();
        let on_commit = move || {
            if rule.cloud_id <= 0 {
                return;
            }
            let Some(client) = client else {
                return;
            };
            let task = runtime::spawn(async move { client.dm_filter_del(rule.cloud_id).await });
            runtime::spawn_for_identity(async move {
                let message = match task.await {
                    Ok(Ok(())) => return,
                    Ok(Err(e)) => cloud_error_text(&e, "云端屏蔽词未能删除"),
                    Err(_) => "云端屏蔽词未能删除",
                };
                if let Some(overlay) = overlay_weak.upgrade() {
                    crate::toasts::show(&overlay, message);
                }
            });
        };
        crate::toasts::show_with_undo(&overlay, "已删除屏蔽规则", "撤销", on_undo, on_commit);
    }

    /// Turns one rule on or off (local only, like the web player).
    pub fn set_enabled(&self, kind: BlockKind, filter: &str, enabled: bool) {
        self.edit(|rules| {
            if let Some(rule) = rules.iter_mut().find(|r| r.same_key(kind, filter)) {
                rule.enabled = enabled;
            }
        });
    }

    /// 「从云端同步」: reads the cloud list and merges it in (same key → only
    /// the cloud id is updated), then toasts the number added.
    pub fn sync(self: &Rc<Self>) {
        if self.syncing.get() || !self.logged_in() {
            return;
        }
        let Some(client) = self.client.clone() else {
            return;
        };
        self.sync_error.borrow_mut().take();
        self.syncing.set(true);
        self.notify();
        self.request(
            "dm_filter_list",
            async move { client.dm_filter_list().await },
            |this, result| {
                this.syncing.set(false);
                match result {
                    Some(Ok(cloud)) => {
                        this.sync_error.borrow_mut().take();
                        let added = this.edit(|rules| merge_cloud(rules, &cloud));
                        tracing::debug!(
                            cloud = cloud.len(),
                            added = added.unwrap_or(0),
                            "danmaku block rules synced"
                        );
                        this.notify();
                        if let Some(added) = added {
                            this.toast(&synced_text(added));
                        }
                    }
                    Some(Err(e)) => {
                        *this.sync_error.borrow_mut() =
                            Some(sync_error_reason(Some(&e)).to_owned());
                        this.notify();
                    }
                    None => {
                        *this.sync_error.borrow_mut() = Some(sync_error_reason(None).to_owned());
                        this.notify();
                    }
                }
            },
        );
    }

    pub fn toast(&self, message: &str) {
        match self.toast_overlay() {
            Some(overlay) => crate::toasts::show(&overlay, message),
            None => tracing::debug!("danmaku block: no toast overlay"),
        }
    }

    /// [`Self::toast`] with a button (「撤销」).
    pub fn toast_with_button(&self, message: &str, label: &str, on_click: impl Fn() + 'static) {
        match self.toast_overlay() {
            Some(overlay) => {
                crate::toasts::show_countdown_with_button(&overlay, message, label, on_click)
            }
            None => tracing::debug!("danmaku block: no toast overlay"),
        }
    }

    fn toast_overlay(&self) -> Option<libadwaita::ToastOverlay> {
        crate::toasts::overlay_for(&self.anchor.upgrade()?)
    }

    fn cloud_add(self: &Rc<Self>, kind: BlockKind, filter: String) {
        let Some(client) = self.client.clone() else {
            return;
        };
        let sent = filter.clone();
        self.request(
            "dm_filter_add",
            async move { client.dm_filter_add(kind.into(), &sent).await },
            move |this, result| match result {
                Some(Ok(id)) if id > 0 => {
                    let kept = this
                        .edit(|rules| set_cloud_id(rules, kind, &filter, id))
                        .unwrap_or(false);
                    if kept {
                        this.notify();
                    } else {
                        // Removed (e.g. 「撤销」) before the reply, or already
                        // tied to another cloud copy: the local list wins,
                        // so take this copy out of the cloud.
                        tracing::debug!(id, "danmaku block rule gone before cloud add reply");
                        this.cloud_del(id, false);
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => this.toast(cloud_error_text(&e, "屏蔽词未能同步到云端")),
                None => this.toast("屏蔽词未能同步到云端"),
            },
        );
    }

    /// `report`: toast a failure (a user delete); a clean-up after a late
    /// add reply only logs.
    fn cloud_del(self: &Rc<Self>, id: i64, report: bool) {
        let Some(client) = self.client.clone() else {
            return;
        };
        self.request(
            "dm_filter_del",
            async move { client.dm_filter_del(id).await },
            move |this, result| match result {
                Some(Ok(())) => {}
                Some(Err(e)) if report => {
                    this.toast(cloud_error_text(&e, "云端屏蔽词未能删除"));
                }
                None if report => this.toast("云端屏蔽词未能删除"),
                _ => tracing::debug!(id, "danmaku block cloud clean-up failed"),
            },
        );
    }

    /// Runs `fut` on tokio; `done` runs on the main thread while the
    /// editor is alive, with `None` when the task could not be joined.
    fn request<T, F>(
        self: &Rc<Self>,
        op: &'static str,
        fut: F,
        done: impl FnOnce(&Rc<Self>, Option<bili_api::Result<T>>) + 'static,
    ) where
        T: Send + 'static,
        F: Future<Output = bili_api::Result<T>> + Send + 'static,
    {
        let weak = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let joined = runtime::spawn(fut).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if !this.alive.get() {
                tracing::debug!(op, "danmaku block: late cloud reply dropped");
                return;
            }
            let result = match joined {
                Ok(r) => {
                    if let Err(e) = &r {
                        tracing::debug!(op, error = %e, "danmaku block cloud request failed");
                    }
                    Some(r)
                }
                Err(e) => {
                    tracing::warn!(op, error = %e, "danmaku block: task join failed");
                    None
                }
            };
            done(&this, result);
        });
    }

    /// Applies `f` to the rules; if that changed them, saves the file and
    /// hands the rules to the layer, then tells listeners. `None` once the
    /// page is gone.
    fn edit<R>(&self, f: impl FnOnce(&mut Vec<BlockRule>) -> R) -> Option<R> {
        let layer = self.layer.upgrade()?;
        let before = layer.block_rules();
        let mut rules = before.clone();
        let out = f(&mut rules);
        if rules == before {
            return Some(out);
        }
        if let Err(e) = save(&rules_path(), &rules) {
            tracing::warn!(error = %e, "cannot save danmaku block rules");
        }
        layer.set_block_rules(rules);
        self.notify();
        Some(out)
    }

    fn notify(&self) {
        // Collected first: a listener may rebuild widgets and re-enter.
        let live: Vec<Rc<Listener>> = self
            .listeners
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        for f in live {
            f();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn tmp_path() -> (PathBuf, PathBuf) {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "bilinux-dmfilter-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("cfg").join("danmaku_filter.json");
        (dir, path)
    }

    #[test]
    fn save_load_round_trip_mode_600() {
        let (dir, path) = tmp_path();
        let mut user = BlockRule::new(BlockKind::User, "d2b24dbe");
        user.note = "note".into();
        user.cloud_id = 9;
        let mut off = BlockRule::new(BlockKind::Regex, "/a+/i");
        off.enabled = false;
        let rules = vec![BlockRule::new(BlockKind::Keyword, "kw"), off, user];
        save(&path, &rules).unwrap();
        assert_eq!(load(&path), rules);
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let dir_meta = std::fs::metadata(path.parent().unwrap()).unwrap();
        assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);
        let body = std::fs::read_to_string(&path).unwrap();
        assert!(body.contains("\"version\":1"), "{body}");
        assert!(body.contains("\"kind\":\"user\""), "{body}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn missing_and_corrupt_files_are_empty() {
        let (dir, path) = tmp_path();
        assert!(load(&path).is_empty());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ not json").unwrap();
        assert!(load(&path).is_empty());
        std::fs::write(&path, r#"{"rules":[{"kind":"bogus","filter":"x"}]}"#).unwrap();
        assert!(load(&path).is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn load_defaults_and_drops_duplicates() {
        let (dir, path) = tmp_path();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"rules":[{"kind":"keyword","filter":"Abc"},{"kind":"keyword","filter":"aBC"},{"kind":"keyword","filter":""},{"kind":"user","filter":"h"}]}"#,
        )
        .unwrap();
        let rules = load(&path);
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].filter, "Abc");
        assert!(rules[0].enabled);
        assert_eq!(rules[0].cloud_id, 0);
        assert_eq!(rules[1].kind, BlockKind::User);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn add_rejects_duplicates_by_key() {
        let mut rules = Vec::new();
        assert_eq!(
            add(&mut rules, BlockRule::new(BlockKind::Keyword, "OhH")),
            AddOutcome::Added(0)
        );
        assert_eq!(
            add(&mut rules, BlockRule::new(BlockKind::Keyword, "ohh")),
            AddOutcome::Exists
        );
        // Regex and user keys are case-sensitive, and kinds differ.
        assert_eq!(
            add(&mut rules, BlockRule::new(BlockKind::Regex, "ohh")),
            AddOutcome::Added(1)
        );
        assert_eq!(
            add(&mut rules, BlockRule::new(BlockKind::Regex, "OHH")),
            AddOutcome::Added(2)
        );
        assert_eq!(
            add(&mut rules, BlockRule::new(BlockKind::User, "")),
            AddOutcome::Empty
        );
        assert_eq!(rules.len(), 3);
    }

    #[test]
    fn remove_and_late_cloud_id() {
        let mut rules = vec![
            BlockRule::new(BlockKind::Keyword, "a"),
            BlockRule::new(BlockKind::User, "h"),
        ];
        assert!(set_cloud_id(&mut rules, BlockKind::Keyword, "A", 5));
        assert_eq!(rules[0].cloud_id, 5);
        // Same id again is fine; a second, different upload is a duplicate.
        assert!(set_cloud_id(&mut rules, BlockKind::Keyword, "a", 5));
        assert!(!set_cloud_id(&mut rules, BlockKind::Keyword, "a", 7));
        assert_eq!(rules[0].cloud_id, 5);
        let gone = remove(&mut rules, BlockKind::Keyword, "a").unwrap();
        assert_eq!(gone.cloud_id, 5);
        assert!(!set_cloud_id(&mut rules, BlockKind::Keyword, "a", 6));
        assert!(remove(&mut rules, BlockKind::Keyword, "a").is_none());
        assert_eq!(rules.len(), 1);
    }

    #[test]
    fn merge_cloud_adds_new_and_updates_ids() {
        let mut rules = vec![
            BlockRule::new(BlockKind::Keyword, "Abc"),
            BlockRule::new(BlockKind::User, "h1"),
        ];
        let cloud = [
            DmFilterRule {
                id: 10,
                kind: DmFilterKind::Keyword,
                filter: "abc".into(),
            },
            DmFilterRule {
                id: 11,
                kind: DmFilterKind::Regex,
                filter: "/x/".into(),
            },
            DmFilterRule {
                id: 12,
                kind: DmFilterKind::User,
                filter: "h1".into(),
            },
            DmFilterRule {
                id: 13,
                kind: DmFilterKind::User,
                filter: "h2".into(),
            },
        ];
        assert_eq!(merge_cloud(&mut rules, &cloud), 2);
        assert_eq!(rules.len(), 4);
        assert_eq!((rules[0].filter.as_str(), rules[0].cloud_id), ("Abc", 10));
        assert_eq!(rules[1].cloud_id, 12);
        assert_eq!((rules[2].kind, rules[2].cloud_id), (BlockKind::Regex, 11));
        assert!(rules[3].enabled);
        // A second sync adds nothing.
        assert_eq!(merge_cloud(&mut rules, &cloud), 0);
    }

    #[test]
    fn sync_errors_are_safe_inline_reasons() {
        assert_eq!(sync_error_reason(None), "网络错误");
        for error in [
            bili_api::Error::NotLoggedIn,
            bili_api::Error::CsrfInvalid {
                op: "dm_filter_list",
            },
            bili_api::Error::RateLimited {
                op: "dm_filter_list",
            },
        ] {
            assert_eq!(
                sync_error_reason(Some(&error)),
                crate::interact::common_error_text(&error).unwrap()
            );
        }
        let error = bili_api::Error::Api {
            op: "dm_filter_list",
            code: -1,
            message: "private server detail".into(),
        };
        assert_eq!(sync_error_reason(Some(&error)), "网络错误");
    }

    #[test]
    fn cloud_texts() {
        assert_eq!(synced_text(3), "已同步 3 条");
        assert_eq!(
            cloud_error_text(&bili_api::Error::NotLoggedIn, "x"),
            "请先登录"
        );
        let other = bili_api::Error::Api {
            op: "dm_filter_add",
            code: 36701,
            message: String::new(),
        };
        assert_eq!(
            cloud_error_text(&other, "屏蔽词未能同步到云端"),
            "屏蔽词未能同步到云端"
        );
    }

    #[test]
    fn filter_rules_carry_settings() {
        let mut off = BlockRule::new(BlockKind::Keyword, "b");
        off.enabled = false;
        let rules = [BlockRule::new(BlockKind::Keyword, "a"), off];
        let settings = DanmakuSettings {
            block_bottom: true,
            block_level: 3,
            ..DanmakuSettings::default()
        };
        let fr = filter_rules(&rules, &settings);
        assert_eq!(fr.rules.len(), 2);
        assert!(!fr.rules[1].enabled);
        assert!(fr.types.bottom);
        assert_eq!(fr.level, 3);
        let none = filter_rules(&[], &DanmakuSettings::default());
        assert!(danmaku::CompiledFilter::new(&none).is_noop());
    }
}
